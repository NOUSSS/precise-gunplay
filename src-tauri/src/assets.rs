// Données visuelles (agents, skins, cartes, rangs...) depuis valorant-api.com, mises en cache sur disque
// (assets-cache.json, même forme que la version Electron).
use crate::util::*;
use futures_util::future::{FutureExt, LocalBoxFuture, Shared};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

const BASE: &str = "https://valorant-api.com/v1";
const LANG: &str = "fr-FR";
const SCHEMA: i64 = 4; // à incrémenter quand la forme du cache change
// Compétences dans l'ordre des touches du jeu (C, Q, E, X) ; le passif n'a pas d'icône.
const ABILITY_SLOTS: [&str; 4] = ["Grenade", "Ability1", "Ability2", "Ultimate"];
// Icônes d'agent fournies en 1024 × 1024 (400 Ko) et affichées à 110 px au plus, souvent par centaines
// (tableaux des scores) : une copie réduite sur disque pèse 16 fois moins une fois décodée.
const AGENT_ICON_SIZE: u32 = 256;
const MEDIA: &str = "https://media.valorant-api.com/";
/// Adresse des icônes réduites, servies par l'app depuis le disque (voir main.rs).
pub const ICON_ROUTE: &str = "agent-icons";

pub mod item_type {
    pub const SKIN: &str = "e7c63390-eda7-46e0-bb7a-a6abdacd2433";
    pub const BUDDY: &str = "dd3bf334-87f3-40bd-b043-682a57a8dc3a";
    pub const CARD: &str = "3f296c07-64c3-494c-923b-fe692a4fa1bd";
    pub const SPRAY: &str = "d5f120f8-ff8c-4aac-92ea-f2b5acbe9475";
    pub const TITLE: &str = "de7caa6b-adf7-4588-bbd1-143831e786c6";
    pub const AGENT: &str = "01bb38e1-da47-4e6a-9b3d-945fe4655707";
    pub const FLEX: &str = "03a572de-4234-31ed-d344-ababa488f981";
}

pub fn currency(id: &str) -> Option<&'static str> {
    Some(match id {
        "85ad13f7-3d1b-5128-9eb2-7cd8ee0b5741" => "vp",
        "e59aa87c-4cbf-517a-5983-6e81511be9b7" => "rp",
        "85ca954a-41f2-ce94-9b45-8ca3dd39a00d" => "kc",
        _ => return None,
    })
}

pub fn currency_id(key: &str) -> &'static str {
    match key {
        "rp" => "e59aa87c-4cbf-517a-5983-6e81511be9b7",
        "kc" => "85ca954a-41f2-ce94-9b45-8ca3dd39a00d",
        _ => "85ad13f7-3d1b-5128-9eb2-7cd8ee0b5741",
    }
}

async fn api_get(http: &reqwest::Client, endpoint: &str, timeout: Option<Duration>) -> Res<Value> {
    let sep = if endpoint.contains('?') { '&' } else { '?' };
    let mut req = http.get(format!("{BASE}{endpoint}{sep}language={LANG}"));
    if let Some(t) = timeout {
        req = req.timeout(t);
    }
    let res = req.send().await?;
    if !res.status().is_success() {
        return err(format!("valorant-api.com {} ({endpoint})", res.status().as_u16()));
    }
    let body: Value = res.json().await?;
    Ok(body.at("data").clone())
}

type SharedOpt = Shared<LocalBoxFuture<'static, Option<Value>>>;

/// Version du jeu : demandée au démarrage par le cache des données et par la connexion (en-tête
/// X-Riot-ClientVersion), une seule requête pour les deux. Un échec n'est pas gardé.
pub struct VersionCache {
    http: reqwest::Client,
    cur: RefCell<Option<(f64, SharedOpt)>>,
}

impl VersionCache {
    pub fn new(http: reqwest::Client) -> Rc<Self> {
        Rc::new(VersionCache { http, cur: RefCell::new(None) })
    }

    pub async fn get(self: &Rc<Self>) -> Option<Value> {
        let fut = {
            let mut cur = self.cur.borrow_mut();
            let stale = cur.as_ref().map(|(at, _)| now_ms() - at > 60_000.0).unwrap_or(true);
            if stale {
                let http = self.http.clone();
                let f: LocalBoxFuture<'static, Option<Value>> =
                    async move { api_get(&http, "/version", Some(Duration::from_secs(8))).await.ok() }.boxed_local();
                *cur = Some((now_ms(), f.shared()));
            }
            cur.as_ref().unwrap().1.clone()
        };
        let v = fut.await;
        if v.is_none() {
            *self.cur.borrow_mut() = None;
        }
        v
    }
}

/// Données indexées. `raw` garde la forme du cache disque ; les index pointent dans ses tableaux.
pub struct Data {
    pub raw: Value,
    agent_by_id: HashMap<String, usize>,
    map_by_url: HashMap<String, usize>,
    tier_by_uuid: HashMap<String, usize>,
    bundle_by_id: HashMap<String, usize>,
    card_by_id: HashMap<String, usize>,
    title_by_id: HashMap<String, usize>,
    flex_by_id: HashMap<String, usize>,
    skin_by_id: HashMap<String, usize>,
    skin_by_level: HashMap<String, usize>,
    spray_by_id: HashMap<String, usize>,
    buddy_by_id: HashMap<String, usize>,
}

fn by_id(list: &Value) -> HashMap<String, usize> {
    list.arr().iter().enumerate().map(|(i, x)| (x.at("uuid").lower(), i)).collect()
}

impl Data {
    fn get<'a>(&'a self, list: &str, index: &HashMap<String, usize>, id: &str) -> Option<&'a Value> {
        index.get(id).map(|i| self.raw.at(list).idx(*i))
    }
    pub fn agent(&self, id: &str) -> Option<&Value> {
        self.get("agents", &self.agent_by_id, &id.to_lowercase())
    }
    pub fn card(&self, id: &str) -> Option<&Value> {
        self.get("cards", &self.card_by_id, &id.to_lowercase())
    }
    pub fn title(&self, id: &str) -> Option<&Value> {
        self.get("titles", &self.title_by_id, &id.to_lowercase())
    }
    pub fn skin(&self, id: &str) -> Option<&Value> {
        self.get("skins", &self.skin_by_id, &id.to_lowercase())
    }
    pub fn skin_by_level(&self, id: &str) -> Option<&Value> {
        self.get("skins", &self.skin_by_level, &id.to_lowercase())
    }
    pub fn tier(&self, id: &str) -> Option<&Value> {
        self.get("contentTiers", &self.tier_by_uuid, &id.to_lowercase())
    }
    pub fn bundle(&self, id: &str) -> Option<&Value> {
        self.get("bundles", &self.bundle_by_id, &id.to_lowercase())
    }
    pub fn skins(&self) -> &[Value] {
        self.raw.at("skins").arr()
    }

    pub fn map(&self, map_url: &Value) -> Option<&Value> {
        if !map_url.truthy() {
            return None;
        }
        self.get("maps", &self.map_by_url, &map_url.lower())
    }
    /// `assets.map(x)` sérialisé : la carte, ou null.
    pub fn map_json(&self, map_url: &Value) -> Value {
        self.map(map_url).cloned().unwrap_or(Value::Null)
    }

    pub fn current_act(&self) -> Value {
        let now = now_ms();
        for s in self.raw.at("seasons").arr() {
            if s.at("parent").truthy() && s.at("type").s() == "EAresSeasonType::Act" {
                let (start, end) = (parse_iso(s.at("start").s()), parse_iso(s.at("end").s()));
                if let (Some(start), Some(end)) = (start, end) {
                    if start <= now && now <= end {
                        return json!({ "uuid": s.at("uuid"), "name": s.at("name"), "start": num(start) });
                    }
                }
            }
        }
        Value::Null
    }

    /// Actes déjà commencés, du plus récent au plus ancien, avec le nom de leur épisode.
    pub fn acts(&self) -> Value {
        let now = now_ms();
        let seasons = self.raw.at("seasons").arr();
        let name_of = |id: &Value| seasons.iter().find(|s| s.at("uuid") == id).map(|s| s.at("name").js_string()).unwrap_or_default();
        let mut list: Vec<(f64, Value)> = seasons
            .iter()
            .filter(|s| s.at("parent").truthy() && s.at("type").s() == "EAresSeasonType::Act")
            .filter_map(|s| {
                let start = parse_iso(s.at("start").s())?;
                if start > now {
                    return None;
                }
                let end = parse_iso(s.at("end").s());
                let full = format!("{} · {}", name_of(s.at("parent")), s.at("name").js_string());
                let name = full.strip_prefix(" · ").map(str::to_string).unwrap_or(full);
                Some((start, json!({ "uuid": s.at("uuid"), "name": name, "start": num(start), "end": end.map(num).unwrap_or(Value::Null) })))
            })
            .collect();
        list.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        Value::Array(list.into_iter().map(|(_, v)| v).collect())
    }

    /// Données légères envoyées à l'interface.
    pub fn summary(&self) -> Value {
        let r = &self.raw;
        json!({
            "agents": r.at("agents"), "maps": r.at("maps"), "tiers": r.at("tiers"), "weapons": r.at("weapons"),
            "currentAct": self.current_act(), "acts": self.acts(),
        })
    }

    /// Transforme une récompense (type + id) en objet affichable.
    pub fn item(&self, type_id: &Value, item_id: &Value) -> Value {
        let id = if item_id.truthy() { item_id.lower() } else { String::new() };
        let t = if type_id.truthy() { type_id.lower() } else { String::new() };
        let named = |list: &str, index: &HashMap<String, usize>, kind: &str, fallback: &str, icon: bool| {
            let x = self.get(list, index, &id);
            let name = x.map(|x| x.at("name")).filter(|n| n.truthy()).cloned().unwrap_or_else(|| json!(fallback));
            let mut o = obj();
            o.insert("kind".into(), json!(kind));
            o.insert("name".into(), name);
            if icon {
                insert_defined(&mut o, "icon", x.map(|x| x.at("icon")));
            } else {
                o.insert("icon".into(), Value::Null);
            }
            Value::Object(o)
        };
        match t.as_str() {
            item_type::SKIN => {
                let s = self.get("skins", &self.skin_by_level, &id).or_else(|| self.get("skins", &self.skin_by_id, &id));
                let tier = s.and_then(|s| self.tier(&s.at("tier").js_string()));
                let mut o = obj();
                o.insert("kind".into(), json!("Skin"));
                o.insert("skinId".into(), s.map(|s| s.at("uuid").clone()).unwrap_or(Value::Null));
                o.insert("name".into(), s.map(|s| s.at("name")).filter(|n| n.truthy()).cloned().unwrap_or_else(|| json!("Skin inconnu")));
                insert_defined(&mut o, "icon", s.map(|s| s.at("icon")));
                insert_defined(&mut o, "color", tier.map(|t| t.at("color")));
                insert_defined(&mut o, "tierIcon", tier.map(|t| t.at("icon")));
                Value::Object(o)
            }
            item_type::BUDDY => named("buddies", &self.buddy_by_id, "Porte-bonheur", "Porte-bonheur", true),
            item_type::CARD => named("cards", &self.card_by_id, "Carte", "Carte", true),
            item_type::SPRAY => named("sprays", &self.spray_by_id, "Tag", "Tag", true),
            item_type::TITLE => named("titles", &self.title_by_id, "Titre", "Titre", false),
            item_type::FLEX => named("flex", &self.flex_by_id, "Accessoire", "Accessoire", true),
            item_type::AGENT => named("agents", &self.agent_by_id, "Agent", "Agent", true),
            _ => json!({ "kind": "Objet", "name": "Objet", "icon": null }),
        }
    }
}

/// `{ ..., key: x?.y }` : une clé dont la valeur est `undefined` disparaît du JSON envoyé à l'interface.
pub fn insert_defined(o: &mut serde_json::Map<String, Value>, key: &str, v: Option<&Value>) {
    if let Some(v) = v {
        o.insert(key.into(), v.clone());
    }
}

type SharedLoad = Shared<LocalBoxFuture<'static, Result<(), Error>>>;

pub struct Assets {
    http: reqwest::Client,
    cache_file: PathBuf,
    pub icon_dir: PathBuf,
    ready: RefCell<Option<SharedLoad>>,
    data: RefCell<Option<Rc<Data>>>,
    version: Rc<VersionCache>,
    pub on_updated: RefCell<Option<Box<dyn Fn()>>>,
}

impl Assets {
    pub fn new(http: reqwest::Client, cache_dir: &std::path::Path, version: Rc<VersionCache>) -> Rc<Self> {
        Rc::new(Assets {
            http,
            cache_file: cache_dir.join("assets-cache.json"),
            icon_dir: cache_dir.join("agent-icons"),
            ready: RefCell::new(None),
            data: RefCell::new(None),
            version,
            on_updated: RefCell::new(None),
        })
    }

    /// Données chargées (panique si `load` n'a pas abouti : les appels passent tous après lui).
    pub fn data(&self) -> Rc<Data> {
        self.data.borrow().clone().expect("données du jeu chargées")
    }
    pub fn try_data(&self) -> Option<Rc<Data>> {
        self.data.borrow().clone()
    }

    pub async fn load(self: &Rc<Self>, force: bool) -> Res<()> {
        let fut = {
            let mut ready = self.ready.borrow_mut();
            if ready.is_none() || force {
                let me = self.clone();
                let f: LocalBoxFuture<'static, Result<(), Error>> = async move {
                    let r = me.do_load(force).await;
                    if r.is_err() {
                        *me.ready.borrow_mut() = None;
                    }
                    r
                }
                .boxed_local();
                *ready = Some(f.shared());
            }
            ready.as_ref().unwrap().clone()
        };
        fut.await
    }

    async fn do_load(self: &Rc<Self>, force: bool) -> Res<()> {
        if !force {
            let cached = tokio::fs::read_to_string(&self.cache_file).await.ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
            if let Some(cached) = cached.filter(|c| c.at("schema").as_i64() == Some(SCHEMA)) {
                // Le cache sert tout de suite, sans attendre le réseau ; s'il date d'une version précédente du
                // jeu, les nouvelles données le remplacent dès qu'elles sont prêtes.
                let version = cached.at("version").clone();
                self.index(cached);
                let me = self.clone();
                tokio::task::spawn_local(async move {
                    sleep(2000.0).await;
                    me.renew(version).await;
                });
                return Ok(());
            }
        }
        let version = self.version.get().await.map(|v| v.at("version").clone()).unwrap_or(Value::Null);
        self.download(version).await
    }

    async fn renew(self: &Rc<Self>, cached_version: Value) {
        // Hors ligne ou valorant-api.com en panne : le cache reste.
        if let Some(v) = self.version.get().await {
            let latest = v.at("version");
            if latest.truthy() && *latest != cached_version && self.download(latest.clone()).await.is_ok() {
                if let Some(cb) = self.on_updated.borrow().as_ref() {
                    cb();
                }
            }
        }
    }

    async fn download(self: &Rc<Self>, version: Value) -> Res<()> {
        let h = &self.http;
        let (agents, skins, content_tiers, maps, comp_tiers, bundles, cards, sprays, buddies, titles, seasons, flex, weapons) = tokio::join!(
            api_get(h, "/agents?isPlayableCharacter=true", None),
            api_get(h, "/weapons/skins", None),
            api_get(h, "/contenttiers", None),
            api_get(h, "/maps", None),
            api_get(h, "/competitivetiers", None),
            api_get(h, "/bundles", None),
            api_get(h, "/playercards", None),
            api_get(h, "/sprays", None),
            api_get(h, "/buddies", None),
            api_get(h, "/playertitles", None),
            api_get(h, "/seasons", None),
            api_get(h, "/flex", None),
            api_get(h, "/weapons", None),
        );
        let (agents, skins, content_tiers, maps, comp_tiers, bundles, cards, sprays, buddies, titles, seasons, weapons) =
            (agents?, skins?, content_tiers?, maps?, comp_tiers?, bundles?, cards?, sprays?, buddies?, titles?, seasons?, weapons?);
        let flex = flex.unwrap_or_else(|_| json!([]));

        // Arme de chaque skin : /weapons/skins ne la donne pas, /weapons range les skins sous leur arme.
        let mut weapon_of_skin: HashMap<String, Value> = HashMap::new();
        for w in weapons.arr() {
            for s in w.at("skins").arr() {
                weapon_of_skin.insert(s.at("uuid").js_string(), w.at("uuid").clone());
            }
        }
        let uuids = |list: &Value| Value::Array(list.arr().iter().map(|l| l.at("uuid").clone()).collect());
        let color = |c: &Value| format!("#{}", c.str_opt().filter(|s| !s.is_empty()).unwrap_or("ffffffff").chars().take(6).collect::<String>());

        let mut agent_list: Vec<Value> = agents
            .arr()
            .iter()
            .map(|a| {
                let mut abilities: Vec<&Value> = a.at("abilities").arr().iter().filter(|x| x.at("displayIcon").truthy() && ABILITY_SLOTS.contains(&x.at("slot").s())).collect();
                abilities.sort_by_key(|x| ABILITY_SLOTS.iter().position(|s| *s == x.at("slot").s()));
                json!({
                    "uuid": a.at("uuid"),
                    "name": a.at("displayName"),
                    "role": a.at("role").at("displayName").or(&json!("")),
                    "roleIcon": a.at("role").at("displayIcon").or(&NULL),
                    "icon": a.at("displayIconSmall").or(a.at("displayIcon")),
                    "portrait": a.at("fullPortrait").or(a.at("bustPortrait")),
                    "colors": a.at("backgroundGradientColors").or(&json!([])),
                    "abilities": abilities.iter().map(|x| json!({ "name": x.at("displayName").or(&json!("")), "icon": x.at("displayIcon") })).collect::<Vec<_>>(),
                })
            })
            .collect();
        agent_list.sort_by(|a, b| fr_cmp(a.at("name").s(), b.at("name").s()));

        let last_tiers = comp_tiers.arr().last().map(|t| t.at("tiers").clone()).unwrap_or(Value::Null);
        let raw = json!({
            "schema": SCHEMA,
            "version": version,
            "agents": agent_list,
            "skins": skins.arr().iter().map(|s| json!({
                "uuid": s.at("uuid"),
                "name": s.at("displayName"),
                "icon": s.at("levels").idx(0).at("displayIcon").or(s.at("displayIcon")).or(s.at("chromas").idx(0).at("fullRender")),
                "tier": s.at("contentTierUuid"),
                "weapon": weapon_of_skin.get(&s.at("uuid").js_string()).cloned().unwrap_or(Value::Null),
                "levels": uuids(s.at("levels")),
            })).collect::<Vec<_>>(),
            "contentTiers": content_tiers.arr().iter().map(|t| json!({ "uuid": t.at("uuid"), "name": t.at("devName"), "color": color(t.at("highlightColor")), "icon": t.at("displayIcon"), "rank": t.at("rank") })).collect::<Vec<_>>(),
            "maps": maps.arr().iter().filter(|m| m.at("mapUrl").truthy()).map(|m| json!({
                "uuid": m.at("uuid"), "name": m.at("displayName"), "mapUrl": m.at("mapUrl"), "splash": m.at("splash"),
                "listIcon": m.at("listViewIcon"), "tactical": m.at("tacticalDescription").truthy(),
            })).collect::<Vec<_>>(),
            "tiers": last_tiers.arr().iter().map(|t| json!({
                "tier": t.at("tier"), "name": t.at("tierName"), "icon": t.at("smallIcon").or(t.at("largeIcon")), "color": color(t.at("color")),
            })).collect::<Vec<_>>(),
            "bundles": bundles.arr().iter().map(|b| json!({ "uuid": b.at("uuid"), "name": b.at("displayName"), "icon": b.at("displayIcon2").or(b.at("displayIcon")), "art": b.at("verticalPromoImage") })).collect::<Vec<_>>(),
            "cards": cards.arr().iter().map(|c| json!({ "uuid": c.at("uuid"), "name": c.at("displayName"), "icon": c.at("displayIcon"), "wide": c.at("wideArt"), "small": c.at("smallArt") })).collect::<Vec<_>>(),
            "sprays": sprays.arr().iter().map(|s| json!({ "uuid": s.at("uuid"), "name": s.at("displayName"), "icon": s.at("fullTransparentIcon").or(s.at("displayIcon")), "levels": uuids(s.at("levels")) })).collect::<Vec<_>>(),
            "buddies": buddies.arr().iter().map(|b| json!({ "uuid": b.at("uuid"), "name": b.at("displayName"), "icon": b.at("displayIcon"), "levels": uuids(b.at("levels")) })).collect::<Vec<_>>(),
            "titles": titles.arr().iter().map(|t| json!({ "uuid": t.at("uuid"), "name": t.at("titleText").or(t.at("displayName")) })).collect::<Vec<_>>(),
            "flex": flex.arr().iter().map(|f| json!({ "uuid": f.at("uuid"), "name": f.at("displayName"), "icon": f.at("displayIcon") })).collect::<Vec<_>>(),
            "weapons": weapons.arr().iter().map(|w| json!({ "uuid": w.at("uuid"), "name": w.at("displayName"), "icon": w.at("killStreamIcon").or(w.at("displayIcon")), "art": w.at("displayIcon"), "category": w.at("category") })).collect::<Vec<_>>(),
            "seasons": seasons.arr().iter().map(|s| json!({ "uuid": s.at("uuid"), "name": s.at("displayName"), "type": s.at("type"), "start": s.at("startTime"), "end": s.at("endTime"), "parent": s.at("parentUuid") })).collect::<Vec<_>>(),
        });
        let _ = write_json_atomic(&self.cache_file, &raw, false); // cache facultatif
        self.index(raw);
        Ok(())
    }

    fn index(self: &Rc<Self>, mut raw: Value) {
        self.local_agent_icons(&mut raw);
        let mut skin_by_level = HashMap::new();
        for (i, s) in raw.at("skins").arr().iter().enumerate() {
            for l in s.at("levels").arr() {
                skin_by_level.insert(l.lower(), i);
            }
        }
        let with_levels = |list: &Value| {
            let mut m = by_id(list);
            for (i, x) in list.arr().iter().enumerate() {
                for l in x.at("levels").arr() {
                    m.insert(l.lower(), i);
                }
            }
            m
        };
        let data = Data {
            agent_by_id: by_id(raw.at("agents")),
            map_by_url: raw.at("maps").arr().iter().enumerate().map(|(i, m)| (m.at("mapUrl").lower(), i)).collect(),
            tier_by_uuid: by_id(raw.at("contentTiers")),
            bundle_by_id: by_id(raw.at("bundles")),
            card_by_id: by_id(raw.at("cards")),
            title_by_id: by_id(raw.at("titles")),
            flex_by_id: by_id(raw.at("flex")),
            skin_by_id: by_id(raw.at("skins")),
            skin_by_level,
            spray_by_id: with_levels(raw.at("sprays")),
            buddy_by_id: with_levels(raw.at("buddies")),
            raw,
        };
        *self.data.borrow_mut() = Some(Rc::new(data));
    }

    // Icônes déjà réduites : utilisées tout de suite. Les autres sont préparées en arrière-plan pour le
    // prochain lancement (l'icône d'origine sert en attendant).
    fn local_agent_icons(self: &Rc<Self>, raw: &mut Value) {
        let mut missing = Vec::new();
        if let Some(agents) = raw.get_mut("agents").and_then(|a| a.as_array_mut()) {
            for a in agents.iter_mut() {
                // L'identifiant devient un nom de fichier, l'adresse est téléchargée par l'app : tous deux
                // viennent d'un service tiers, ils doivent avoir la forme attendue.
                let uuid = a.at("uuid").js_string();
                if !is_uuid(&uuid) {
                    continue;
                }
                let file = self.icon_dir.join(format!("{uuid}.png"));
                if file.exists() {
                    a["icon"] = json!(format!("/{ICON_ROUTE}/{uuid}.png"));
                } else if let Some(url) = a.at("icon").as_str().filter(|u| u.starts_with(MEDIA)) {
                    missing.push((url.to_string(), file));
                }
            }
        }
        if !missing.is_empty() {
            let me = self.clone();
            tokio::task::spawn_local(async move { me.shrink_agent_icons(missing).await });
        }
    }

    async fn shrink_agent_icons(&self, list: Vec<(String, PathBuf)>) {
        let _ = std::fs::create_dir_all(&self.icon_dir);
        for (url, file) in list {
            let Ok(res) = self.http.get(&url).send().await else { continue };
            if !res.status().is_success() {
                continue;
            }
            let Ok(bytes) = res.bytes().await else { continue };
            // Décodage et réduction hors du fil principal.
            let small = tokio::task::spawn_blocking(move || -> Option<Vec<u8>> {
                let img = image::load_from_memory(&bytes).ok()?;
                let img = if img.width() > AGENT_ICON_SIZE {
                    let h = (img.height() as f64 * AGENT_ICON_SIZE as f64 / img.width() as f64).round() as u32;
                    img.resize_exact(AGENT_ICON_SIZE, h.max(1), image::imageops::FilterType::Lanczos3)
                } else {
                    img
                };
                let mut out = std::io::Cursor::new(Vec::new());
                img.write_to(&mut out, image::ImageFormat::Png).ok()?;
                Some(out.into_inner())
            })
            .await
            .ok()
            .flatten();
            let Some(small) = small else { continue };
            // Fichier temporaire puis renommage : un arrêt en cours d'écriture ne laisse pas d'icône tronquée.
            let tmp = file.with_extension("png.tmp");
            if std::fs::write(&tmp, small).is_ok() {
                let _ = std::fs::rename(&tmp, &file);
            }
        }
    }
}
