// Accès au Riot Client local (lockfile) et aux API VALORANT (serveurs PD / GLZ de Riot). Aucun mot de passe
// n'est jamais demandé : le Riot Client déjà connecté fournit les jetons d'accès.
use crate::util::*;
use base64::Engine;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

const CLIENT_PLATFORM: &str = "ew0KCSJwbGF0Zm9ybVR5cGUiOiAiUEMiLA0KCSJwbGF0Zm9ybU9TIjogIldpbmRvd3MiLA0KCSJwbGF0Zm9ybU9TVmVyc2lvbiI6ICIxMC4wLjE5MDQyLjEuMjU2LjY0Yml0IiwNCgkicGxhdGZvcm1DaGlwc2V0IjogIlVua25vd24iDQp9";

pub fn shard_of(region: &str) -> Option<&'static str> {
    Some(match region {
        "na" | "latam" | "br" => "na",
        "eu" => "eu",
        "ap" => "ap",
        "kr" => "kr",
        "pbe" => "pbe",
        _ => return None,
    })
}

fn region_of_locale(r: &str) -> Option<&'static str> {
    Some(match r {
        "NA" | "NA1" => "na",
        "PBE" => "pbe",
        "BR" | "BR1" => "br",
        "LA1" | "LA2" | "LAN" | "LAS" => "latam",
        "EUW" | "EUW1" | "EUNE" | "EUN1" | "TR" | "TR1" | "RU" | "RU1" | "ME1" => "eu",
        "KR" | "KR1" => "kr",
        "JP" | "JP1" | "OC1" | "OCE" | "SG2" | "PH2" | "TW2" | "VN2" | "TH2" => "ap",
        _ => return None,
    })
}

pub const ENTITLEMENT_SKIN: &str = "e7c63390-eda7-46e0-bb7a-a6abdacd2433";

// Requêtes de fond (synchronisation des stats) : une à la fois par famille d'endpoint, espacées, jamais
// pendant qu'une page attend la même famille, et pas au-delà de BACKGROUND_PER_MINUTE requêtes de la famille
// (pages comprises) sur la dernière minute.
const BACKGROUND_GAP_MS: f64 = 1200.0;
const BACKGROUND_PER_MINUTE: usize = 40;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

fn local_appdata() -> PathBuf {
    PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_default())
}

pub fn lockfile_path() -> PathBuf {
    local_appdata().join("Riot Games").join("Riot Client").join("Config").join("lockfile")
}

pub fn shooter_log_path() -> PathBuf {
    local_appdata().join("VALORANT").join("Saved").join("Logs").join("ShooterGame.log")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Lock {
    pub port: u16,
    pub password: String,
}

pub fn read_lockfile() -> Option<Lock> {
    let raw = std::fs::read_to_string(lockfile_path()).ok()?;
    let parts: Vec<&str> = raw.trim().split(':').collect();
    let port: u16 = parts.get(2)?.parse().ok()?;
    let password = parts.get(3)?.to_string();
    if password.is_empty() || port == 0 {
        return None;
    }
    Some(Lock { port, password })
}

pub fn read_shooter_log() -> String {
    std::fs::read(shooter_log_path()).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
}

/// Famille d'endpoint utilisée pour les limites de requêtes : '/match-details/v1/matches/x' → '/match-details'.
fn rate_bucket(path: &str) -> String {
    format!("/{}", path.split('/').nth(1).unwrap_or(""))
}

#[derive(Clone)]
pub struct Tokens {
    pub access: String,
    pub entitlement: String,
}

#[derive(Default)]
struct Conn {
    lock: Option<Lock>,
    tokens: Option<Tokens>,
    tokens_at: f64,
    puuid: Option<String>,
    region: Option<String>,
    shard: Option<String>,
    version: Option<String>,
}

type Busy = Rc<RefCell<HashMap<String, i32>>>;

/// Requête de page en cours : comptée jusqu'à sa fin, même abandonnée.
struct BusyGuard {
    busy: Busy,
    bucket: String,
}
impl Drop for BusyGuard {
    fn drop(&mut self) {
        *self.busy.borrow_mut().entry(self.bucket.clone()).or_insert(1) -= 1;
    }
}
type Lanes = Rc<RefCell<HashMap<String, Rc<tokio::sync::Mutex<f64>>>>>;

pub struct RiotClient {
    http: reqwest::Client,
    local_http: reqwest::Client,
    conn: RefCell<Conn>,
    busy: RefCell<Busy>,   // requêtes des pages en cours, par famille
    lanes: RefCell<Lanes>, // requêtes de fond : prochain départ possible, par famille
    // Gardés d'une connexion à l'autre : une coupure de l'app ne lève pas la pause que Riot a demandée.
    rate_limits: RefCell<HashMap<String, f64>>,
    sent: RefCell<HashMap<String, VecDeque<f64>>>,
    pub on_rate_limit: RefCell<Option<Box<dyn Fn(&str, f64)>>>,
    pub game_version: Rc<crate::assets::VersionCache>,
}

impl RiotClient {
    pub fn new(game_version: Rc<crate::assets::VersionCache>) -> Self {
        let http = reqwest::Client::builder().build().expect("client HTTP");
        // Le Riot Client utilise un certificat auto-signé sur 127.0.0.1. Connexions gardées ouvertes : sans
        // elles, chaque requête (plusieurs par minute) refait une poignée de main TLS complète.
        let local_http = reqwest::Client::builder()
            .danger_accept_invalid_certs(true)
            .timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .expect("client HTTP local");
        RiotClient {
            http,
            local_http,
            conn: RefCell::new(Conn::default()),
            busy: RefCell::new(Rc::default()),
            lanes: RefCell::new(Rc::default()),
            rate_limits: RefCell::new(HashMap::new()),
            sent: RefCell::new(HashMap::new()),
            on_rate_limit: RefCell::new(None),
            game_version,
        }
    }

    pub fn reset(&self) {
        *self.conn.borrow_mut() = Conn::default();
        *self.busy.borrow_mut() = Rc::default();
        *self.lanes.borrow_mut() = Rc::default();
    }

    pub fn connected(&self) -> bool {
        self.conn.borrow().tokens.is_some()
    }
    pub fn puuid(&self) -> Option<String> {
        self.conn.borrow().puuid.clone()
    }
    pub fn puuid_s(&self) -> String {
        self.conn.borrow().puuid.clone().unwrap_or_default()
    }
    pub fn region(&self) -> Option<String> {
        self.conn.borrow().region.clone()
    }
    pub fn lock(&self) -> Option<Lock> {
        self.conn.borrow().lock.clone()
    }
    pub fn tokens(&self) -> Option<Tokens> {
        self.conn.borrow().tokens.clone()
    }
    pub fn set_tokens(&self, t: Option<Tokens>) {
        self.conn.borrow_mut().tokens = t;
    }
    pub fn clear_tokens(&self) {
        self.conn.borrow_mut().tokens = None;
    }

    pub async fn connect(&self, region_override: &str) -> Res<()> {
        let Some(lock) = read_lockfile() else {
            self.reset();
            return Err(Error::code("RIOT_CLIENT_CLOSED", "Riot Client introuvable. Lancez VALORANT puis réessayez."));
        };
        self.conn.borrow_mut().lock = Some(lock);
        self.refresh_tokens().await?;
        // La région devient un morceau de nom d'hôte qui reçoit les jetons de session : jamais une valeur libre.
        if !region_override.is_empty() && shard_of(region_override).is_none() {
            return Err(Error::code("NO_REGION", "Région inconnue. Choisissez-la de nouveau dans les paramètres."));
        }
        let region = if !region_override.is_empty() { Some(region_override.to_string()) } else { self.detect_region().await };
        let region = region.filter(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
        let Some(region) = region else {
            self.conn.borrow_mut().region = None;
            return Err(Error::code("NO_REGION", "Région introuvable. Lancez VALORANT une fois ou choisissez votre région dans les paramètres."));
        };
        let shard = shard_of(&region).map(str::to_string).unwrap_or_else(|| region.clone());
        {
            let mut c = self.conn.borrow_mut();
            c.region = Some(region);
            c.shard = Some(shard);
        }
        let version = self.detect_version().await;
        self.conn.borrow_mut().version = Some(version);
        Ok(())
    }

    pub async fn refresh_tokens(&self) -> Res<()> {
        let t = match self.local("GET", "/entitlements/v1/token", None).await {
            Ok(t) => t,
            Err(e) => {
                self.clear_tokens();
                // Pas de réponse HTTP = le Riot Client ne tourne pas (lockfile resté d'une ancienne session).
                if e.status.is_none() {
                    return Err(Error::code("RIOT_CLIENT_CLOSED", "Riot Client fermé. Lancez VALORANT puis réessayez."));
                }
                return Err(Error::code("NOT_LOGGED_IN", "Connectez-vous à votre compte dans le Riot Client."));
            }
        };
        let (access, entitlement) = (t.at("accessToken").s(), t.at("token").s());
        if access.is_empty() || entitlement.is_empty() {
            self.clear_tokens();
            return Err(Error::code("NOT_LOGGED_IN", "Connectez-vous à votre compte dans le Riot Client."));
        }
        let mut c = self.conn.borrow_mut();
        c.tokens = Some(Tokens { access: access.to_string(), entitlement: entitlement.to_string() });
        c.puuid = t.at("subject").as_str().map(str::to_string);
        c.tokens_at = now_ms();
        Ok(())
    }

    async fn detect_region(&self) -> Option<String> {
        // 1) Arguments de lancement de VALORANT (fiable quand le jeu tourne)
        if let Ok(sessions) = self.local("GET", "/product-session/v1/external-sessions", None).await {
            if let Some(m) = sessions.as_object() {
                for s in m.values() {
                    for arg in s.at("launchConfiguration").at("arguments").arr() {
                        if let Some(r) = arg.s().strip_prefix("-ares-deployment=") {
                            if !r.is_empty() {
                                return Some(r.to_lowercase());
                            }
                        }
                    }
                }
            }
        }
        // 2) Logs du jeu
        let log = read_shooter_log();
        let re = regex_lite::Regex::new(r"https://glz-(.+?)-1\.(.+?)\.a\.pvp\.net").unwrap();
        if let Some(c) = re.captures(&log) {
            return Some(c[1].to_string());
        }
        // 3) Région du compte Riot
        if let Ok(rl) = self.local("GET", "/riotclient/region-locale", None).await {
            if let Some(r) = region_of_locale(&rl.at("region").js_string().to_uppercase()) {
                return Some(r.to_string());
            }
        }
        None
    }

    async fn detect_version(&self) -> String {
        if let Some(v) = self.game_version.get().await {
            if let Some(rv) = v.at("riotClientVersion").as_str().filter(|s| !s.is_empty()) {
                return rv.to_string();
            }
        }
        let re = regex_lite::Regex::new(r"CI server version: (.+)").unwrap();
        if let Some(c) = re.captures(&read_shooter_log()) {
            return c[1].trim().to_string();
        }
        "release-09.00-shipping-0-0".to_string()
    }

    // ------------------------------------------------------------ API locale
    pub async fn local(&self, method: &str, path: &str, body: Option<&Value>) -> Res<Value> {
        let lock = self.lock().ok_or_else(|| Error::new("Riot Client introuvable."))?;
        local_request(&self.local_http, &lock, method, path, body).await
    }

    // ------------------------------------------------------------ Serveurs Riot
    pub fn rate_limited_until(&self, bucket: &str) -> Option<f64> {
        let until = *self.rate_limits.borrow().get(bucket).unwrap_or(&0.0);
        (until > now_ms()).then_some(until)
    }

    /// Heures d'envoi des requêtes de la famille sur la dernière minute (pages et fond).
    fn sent_last_minute(&self, bucket: &str) -> Vec<f64> {
        let mut sent = self.sent.borrow_mut();
        let list = sent.entry(bucket.to_string()).or_default();
        let limit = now_ms() - 60000.0;
        while list.front().map(|t| *t <= limit).unwrap_or(false) {
            list.pop_front();
        }
        list.iter().copied().collect()
    }

    /// Tour d'une requête de fond : après la précédente de sa famille, espacée d'elle, quand aucune page n'attend.
    async fn background_turn(&self, bucket: &str) {
        let busy = self.busy.borrow().clone();
        let lane = {
            let lanes = self.lanes.borrow().clone();
            let mut l = lanes.borrow_mut();
            l.entry(bucket.to_string()).or_insert_with(|| Rc::new(tokio::sync::Mutex::new(0.0))).clone()
        };
        let mut next = lane.lock().await;
        loop {
            let sent = self.sent_last_minute(bucket);
            let full = if sent.len() >= BACKGROUND_PER_MINUTE { sent[sent.len() - BACKGROUND_PER_MINUTE] + 60000.0 } else { 0.0 };
            let limit = *self.rate_limits.borrow().get(bucket).unwrap_or(&0.0);
            let wait = limit.max(*next).max(full) - now_ms();
            if wait > 0.0 {
                sleep(wait).await;
            } else if *busy.borrow().get(bucket).unwrap_or(&0) > 0 {
                sleep(200.0).await;
            } else {
                break;
            }
        }
        *next = now_ms() + BACKGROUND_GAP_MS;
    }

    /// `background` : requête de fond, servie après celles des pages.
    pub async fn request(&self, base: String, method: &str, path: &str, body: Option<Value>, background: bool) -> Res<Value> {
        let bucket = rate_bucket(path);
        let _guard = if background {
            self.background_turn(&bucket).await;
            None
        } else {
            let busy = self.busy.borrow().clone();
            *busy.borrow_mut().entry(bucket.clone()).or_insert(0) += 1;
            Some(BusyGuard { busy, bucket: bucket.clone() })
        };
        self.send(&base, method, path, body.as_ref(), &bucket).await
    }

    async fn send(&self, base: &str, method: &str, path: &str, body: Option<&Value>, bucket: &str) -> Res<Value> {
        let mut retry = true;
        let mut attempt = 0;
        loop {
            if !self.connected() {
                return Err(Error::code("NOT_CONNECTED", "Compte non connecté."));
            }
            // Si Riot a demandé d'attendre pour cette famille d'endpoint, toutes ses requêtes patientent ensemble.
            let wait = *self.rate_limits.borrow().get(bucket).unwrap_or(&0.0) - now_ms();
            sleep(wait).await;
            if now_ms() - self.conn.borrow().tokens_at > 4.0 * 60.0 * 1000.0 {
                let _ = self.refresh_tokens().await;
            }
            let (tokens, version) = {
                let c = self.conn.borrow();
                (c.tokens.clone(), c.version.clone().unwrap_or_default())
            };
            let Some(tokens) = tokens else {
                return Err(Error::code("NOT_CONNECTED", "Compte non connecté."));
            };
            self.sent.borrow_mut().entry(bucket.to_string()).or_default().push_back(now_ms());
            let mut req = self
                .http
                .request(reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET), format!("{base}{path}"))
                .timeout(REQUEST_TIMEOUT)
                .header("Authorization", format!("Bearer {}", tokens.access))
                .header("X-Riot-Entitlements-JWT", &tokens.entitlement)
                .header("X-Riot-ClientPlatform", CLIENT_PLATFORM)
                .header("X-Riot-ClientVersion", version);
            if let Some(b) = body {
                req = req.header("Content-Type", "application/json").body(serde_json::to_string(b)?);
            }
            // Sans délai, une connexion bloquée laisserait la page sur son chargement.
            let (status, retry_after, text) = match req.send().await {
                Ok(res) => {
                    let status = res.status().as_u16();
                    let retry_after = res.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<f64>().ok());
                    match res.text().await {
                        Ok(t) => (status, retry_after, t),
                        Err(e) if e.is_timeout() => return Err(Error::code("TIMEOUT", "Riot ne répond pas : réessayez dans un instant.")),
                        Err(e) => return Err(e.into()),
                    }
                }
                Err(e) if e.is_timeout() => return Err(Error::code("TIMEOUT", "Riot ne répond pas : réessayez dans un instant.")),
                Err(e) => return Err(e.into()),
            };
            let data: Value = if text.is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap_or(Value::String(text)) };
            let auth_error = status == 401 || (status == 400 && {
                let code = data.at("errorCode").s().to_uppercase();
                code.contains("BAD_CLAIMS") || code.contains("TOKEN") || code.contains("AUTH")
            });
            if auth_error && retry {
                self.refresh_tokens().await?;
                retry = false;
                continue;
            }
            if status == 429 && attempt < 5 {
                // Limite de requêtes Riot : on respecte le délai demandé (souvent jusqu'à 60 s) puis on réessaie.
                let asked = retry_after.map(|s| s * 1000.0).filter(|d| *d > 0.0);
                let delay = asked.unwrap_or(5000.0 * (attempt as f64 + 1.0)).min(120000.0);
                let until = {
                    let mut rl = self.rate_limits.borrow_mut();
                    let until = rl.get(bucket).copied().unwrap_or(0.0).max(now_ms() + delay + 500.0);
                    rl.insert(bucket.to_string(), until);
                    until
                };
                if let Some(cb) = self.on_rate_limit.borrow().as_ref() {
                    cb(bucket, until);
                }
                attempt += 1;
                continue;
            }
            if status == 404 {
                return Ok(Value::Null);
            }
            if !(200..300).contains(&status) {
                let msg = data.at("message").as_str().filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| format!("Erreur Riot {status} ({path})"));
                return Err(Error::code(&format!("HTTP_{status}"), msg));
            }
            return Ok(data);
        }
    }

    fn pd_base(&self) -> String {
        format!("https://pd.{}.a.pvp.net", self.conn.borrow().shard.clone().unwrap_or_default())
    }
    fn glz_base(&self) -> String {
        let c = self.conn.borrow();
        format!("https://glz-{}-1.{}.a.pvp.net", c.region.clone().unwrap_or_default(), c.shard.clone().unwrap_or_default())
    }

    pub async fn pd(&self, method: &str, path: &str, body: Option<Value>, background: bool) -> Res<Value> {
        self.request(self.pd_base(), method, path, body, background).await
    }
    pub async fn glz(&self, method: &str, path: &str, body: Option<Value>) -> Res<Value> {
        self.request(self.glz_base(), method, path, body, false).await
    }

    // ---- Joueur ----
    pub async fn get_names(&self, puuids: &[String]) -> Res<Value> {
        self.pd("PUT", "/name-service/v2/players", Some(json!(puuids)), false).await
    }
    pub async fn get_account_xp(&self) -> Res<Value> {
        self.pd("GET", &format!("/account-xp/v1/players/{}", self.puuid_s()), None, false).await
    }
    pub async fn get_loadout(&self) -> Res<Value> {
        // Riot a retiré la v2 (404) ; on la garde en secours au cas où.
        let v3 = self.pd("GET", &format!("/personalization/v3/players/{}/playerloadout", self.puuid_s()), None, false).await?;
        if v3.truthy() {
            return Ok(v3);
        }
        self.pd("GET", &format!("/personalization/v2/players/{}/playerloadout", self.puuid_s()), None, false).await
    }
    pub async fn get_mmr(&self, puuid: &str) -> Res<Value> {
        self.pd("GET", &format!("/mmr/v1/players/{puuid}"), None, false).await
    }

    // ---- Boutique ----
    pub async fn get_wallet(&self) -> Res<Value> {
        self.pd("GET", &format!("/store/v1/wallet/{}", self.puuid_s()), None, false).await
    }
    pub async fn get_storefront(&self) -> Res<Value> {
        if let Ok(v3) = self.pd("POST", &format!("/store/v3/storefront/{}", self.puuid_s()), Some(json!({})), false).await {
            if v3.truthy() {
                return Ok(v3);
            }
        }
        self.pd("GET", &format!("/store/v2/storefront/{}", self.puuid_s()), None, false).await
    }
    pub async fn get_entitlements(&self, type_id: &str) -> Res<Value> {
        self.pd("GET", &format!("/store/v1/entitlements/{}/{}", self.puuid_s(), type_id), None, false).await
    }

    // ---- Historique ----
    pub async fn get_match_history(&self, start: u32, end: u32, queue: Option<&str>, puuid: Option<&str>, background: bool) -> Res<Value> {
        let q = match queue {
            Some(q) if !q.is_empty() => format!("&queue={}", encode_uri_component(q)),
            _ => String::new(),
        };
        let puuid = puuid.map(str::to_string).unwrap_or_else(|| self.puuid_s());
        self.pd("GET", &format!("/match-history/v1/history/{puuid}?startIndex={start}&endIndex={end}{q}"), None, background).await
    }
    pub async fn get_competitive_updates(&self, start: u32, end: u32, puuid: Option<&str>, background: bool) -> Res<Value> {
        let puuid = puuid.map(str::to_string).unwrap_or_else(|| self.puuid_s());
        self.pd("GET", &format!("/mmr/v1/players/{puuid}/competitiveupdates?startIndex={start}&endIndex={end}&queue=competitive"), None, background).await
    }
    pub async fn get_match_details(&self, match_id: &str, background: bool) -> Res<Value> {
        self.pd("GET", &format!("/match-details/v1/matches/{match_id}"), None, background).await
    }

    // ---- Sélection d'agent ----
    pub async fn get_pregame_player(&self) -> Res<Value> {
        self.glz("GET", &format!("/pregame/v1/players/{}", self.puuid_s()), None).await
    }
    pub async fn get_pregame_match(&self, match_id: &str) -> Res<Value> {
        self.glz("GET", &format!("/pregame/v1/matches/{match_id}"), None).await
    }

    // ---- Partie en cours ----
    pub async fn get_coregame_player(&self) -> Res<Value> {
        self.glz("GET", &format!("/core-game/v1/players/{}", self.puuid_s()), None).await
    }
    pub async fn get_coregame_match(&self, match_id: &str) -> Res<Value> {
        self.glz("GET", &format!("/core-game/v1/matches/{match_id}"), None).await
    }

    // ---- Groupe ----
    pub async fn get_party_player(&self) -> Res<Value> {
        self.glz("GET", &format!("/parties/v1/players/{}", self.puuid_s()), None).await
    }
    pub async fn get_party(&self, party_id: &str) -> Res<Value> {
        self.glz("GET", &format!("/parties/v1/parties/{party_id}"), None).await
    }

    // ---- Amis et messagerie (API locale) ----
    pub async fn get_friends(&self) -> Res<Value> {
        self.local("GET", "/chat/v4/friends", None).await
    }
    pub async fn get_presences(&self) -> Res<Value> {
        self.local("GET", "/chat/v4/presences", None).await
    }
    pub async fn get_conversations(&self) -> Res<Value> {
        self.local("GET", "/chat/v6/conversations", None).await
    }
    pub async fn get_messages(&self, cid: &str) -> Res<Value> {
        self.local("GET", &format!("/chat/v6/messages?cid={}", encode_uri_component(cid)), None).await
    }
}

/// Requête à l'API locale du Riot Client. Erreur HTTP : `status` renseigné ; pas de réponse : `status` absent.
pub async fn local_request(http: &reqwest::Client, lock: &Lock, method: &str, path: &str, body: Option<&Value>) -> Res<Value> {
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("riot:{}", lock.password));
    let mut req = http
        .request(reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET), format!("https://127.0.0.1:{}{}", lock.port, path))
        .header("Authorization", format!("Basic {auth}"))
        .header("Content-Type", "application/json");
    if let Some(b) = body {
        req = req.body(serde_json::to_string(b)?);
    }
    let res = req.send().await.map_err(|e| {
        Error::new(if e.is_timeout() {
            "Délai dépassé (API locale)".to_string()
        } else if e.is_connect() {
            format!("connect ECONNREFUSED 127.0.0.1:{}", lock.port) // message de Node dans la version Electron
        } else {
            e.to_string()
        })
    })?;
    let status = res.status().as_u16();
    let raw = res.text().await.map_err(|e| Error::new(e.to_string()))?;
    if status >= 400 {
        return Err(Error { msg: format!("API locale {status} sur {path}"), code: None, status: Some(status) });
    }
    Ok(if raw.is_empty() { Value::Null } else { serde_json::from_str(&raw).unwrap_or(Value::String(raw)) })
}
