// Logique métier : transforme les réponses brutes de Riot en données prêtes à afficher.
use crate::app::{spawn_shared, Ctx, SharedFut};
use crate::assets::{currency, currency_id, insert_defined, item_type};
use crate::history::HistoryStore;
use crate::util::*;
use base64::Engine;
use indexmap::IndexMap;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

// Une page n'attend pas plus longtemps une donnée déjà connue (rang) : au-delà, elle prend la dernière lue.
const PAGE_WAIT_MS: f64 = 1500.0;

// Rounds par mi-temps des modes avec attaque / défense, par dossier du mode de jeu
// (« /Game/GameModes/Bomb/BombGameMode.BombGameMode_C ») : vaut aussi pour les parties personnalisées.
fn half_rounds(mode_id: &str) -> Option<f64> {
    let re = regex_lite::Regex::new(r"/GameModes/(?:_Development/)?([^/]+)/").unwrap();
    let dir = re.captures(mode_id)?.get(1)?.as_str().to_string();
    Some(match dir.as_str() {
        "Bomb" => 12.0,
        "QuickBomb" => 3.0,
        "Swiftplay_EndOfRoundCredits" => 4.0,
        "OneForAll" => 4.0,
        _ => return None,
    })
}

fn cid_ok(cid: &str) -> bool {
    // /^[\w-]+@[\w.-]+$/
    let Some((a, b)) = cid.split_once('@') else { return false };
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    !a.is_empty() && !b.is_empty() && a.chars().all(word) && b.chars().all(|c| word(c) || c == '.')
}

/// Groupes de 2 joueurs ou plus : `party` = n° du groupe dans son équipe (Groupe 1, 2…), `partyIdx` = n°
/// unique dans la partie, qui donne sa couleur. Ton groupe d'abord, puis les autres dans l'ordre d'affichage.
pub fn label_parties(players: &mut [Value], party_of: &dyn Fn(&Value) -> Option<String>, team_of: &dyn Fn(&Value) -> String) {
    let mut sizes: HashMap<String, usize> = HashMap::new();
    for p in players.iter() {
        if let Some(id) = party_of(p) {
            *sizes.entry(id).or_insert(0) += 1;
        }
    }
    let mut labels: HashMap<String, (i64, i64)> = HashMap::new();
    let mut per_team: HashMap<String, i64> = HashMap::new();
    let mut order: Vec<usize> = (0..players.len()).collect();
    // Tri stable : les « isMe » d'abord.
    order.sort_by_key(|i| if players[*i].at("isMe").truthy() { 0 } else { 1 });
    for i in order {
        let id = party_of(&players[i]);
        players[i]["party"] = Value::Null;
        let Some(id) = id.filter(|id| sizes.get(id).copied().unwrap_or(0) >= 2) else { continue };
        if !labels.contains_key(&id) {
            let team = team_of(&players[i]);
            let n = per_team.get(&team).copied().unwrap_or(0) + 1;
            per_team.insert(team, n);
            let idx = labels.len() as i64;
            labels.insert(id.clone(), (n, idx));
        }
        let (n, idx) = labels[&id];
        players[i]["party"] = json!(n);
        players[i]["partyIdx"] = json!(idx);
    }
}

fn price(cost: &Value) -> Value {
    let Some(m) = cost.as_object() else { return Value::Null };
    let Some((cur, amount)) = m.iter().next() else { return Value::Null };
    json!({ "currency": currency(cur).unwrap_or("vp"), "amount": amount })
}

pub fn decode_presence(p: &Value) -> Value {
    base64::engine::general_purpose::STANDARD
        .decode(p.at("private").s())
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .unwrap_or(Value::Null)
}

/// Notre propre présence VALORANT, décodée (null si absente).
pub fn my_presence(pr: &Value, puuid: &str) -> Value {
    pr.at("presences")
        .arr()
        .iter()
        .find(|x| x.at("puuid").s() == puuid && x.at("product").s() == "valorant")
        .map(decode_presence)
        .filter(|d| d.truthy())
        .unwrap_or(Value::Null)
}

/// Détail d'un match réduit à ce que lisent les résumés (stats::record, summarize_match).
pub fn compact_match(d: &Value) -> Value {
    let rounds = d.at("roundResults").arr();
    let kill = |k: &Value, round: Value| {
        let fd = k.at("finishingDamage");
        json!({
            "round": round,
            "roundTime": k.at("roundTime"),
            "timeSinceRoundStartMillis": k.at("timeSinceRoundStartMillis"),
            "killer": k.at("killer"),
            "victim": k.at("victim"),
            "assistants": k.at("assistants"),
            "finishingDamage": if fd.truthy() { json!({ "damageType": fd.at("damageType"), "damageItem": fd.at("damageItem") }) } else { fd.clone() },
        })
    };
    // Anciens matchs sans liste globale : les éliminations sont relevées manche par manche.
    let kills: Vec<Value> = if !d.at("kills").arr().is_empty() {
        d.at("kills").arr().iter().map(|k| kill(k, k.at("round").clone())).collect()
    } else {
        rounds
            .iter()
            .enumerate()
            .flat_map(|(i, r)| {
                let round = r.at("roundNum").nn(&json!(i)).clone();
                r.at("playerStats").arr().iter().flat_map(move |p| {
                    let round = round.clone();
                    p.at("kills").arr().iter().map(move |k| kill(k, round.clone()))
                })
            })
            .collect()
    };
    let mi = d.at("matchInfo");
    json!({
        "matchInfo": {
            "matchId": mi.at("matchId"), "mapId": mi.at("mapId"), "queueID": mi.at("queueID"), "queueId": mi.at("queueId"), "seasonId": mi.at("seasonId"),
            "gameStartMillis": mi.at("gameStartMillis"), "gameLengthMillis": mi.at("gameLengthMillis"),
        },
        "players": d.at("players").arr().iter().map(|p| {
            let st = p.at("stats");
            json!({
                "subject": p.at("subject"), "teamId": p.at("teamId"), "characterId": p.at("characterId"), "isObserver": p.at("isObserver"),
                "competitiveTier": p.at("competitiveTier"), "partyId": p.at("partyId"), "accountLevel": p.at("accountLevel"), "gameName": p.at("gameName"), "tagLine": p.at("tagLine"),
                "stats": if st.truthy() { json!({ "score": st.at("score"), "roundsPlayed": st.at("roundsPlayed"), "kills": st.at("kills"), "deaths": st.at("deaths"), "assists": st.at("assists") }) } else { st.clone() },
            })
        }).collect::<Vec<_>>(),
        "teams": d.at("teams").arr().iter().map(|t| json!({ "teamId": t.at("teamId"), "won": t.at("won"), "roundsWon": t.at("roundsWon") })).collect::<Vec<_>>(),
        "kills": kills,
        "roundResults": rounds.iter().map(|r| json!({
            "roundNum": r.at("roundNum"),
            "winningTeam": r.at("winningTeam"),
            "playerStats": r.at("playerStats").arr().iter().map(|ps| json!({
                "subject": ps.at("subject"),
                "damage": ps.at("damage").arr().iter().map(|h| json!({ "receiver": h.at("receiver"), "damage": h.at("damage"), "headshots": h.at("headshots"), "bodyshots": h.at("bodyshots"), "legshots": h.at("legshots") })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

#[derive(Clone)]
struct RankHit {
    at: f64,
    value: Value,
    failed: bool,
    real: bool,
    match_id: Option<String>,
}

/// Stats récentes d'un joueur croisé en partie (une par joueur et par mode).
pub struct Entry {
    match_id: Option<String>,
    puuid: String,
    queue: Option<String>,
    value: Value,
    ready: bool,
    form: Vec<String>,
    rr: HashMap<String, &'static str>,
    act_ids: Vec<String>,
    listed: bool,
    capped: bool,
    no_act: bool,
    failed: HashSet<String>,
    ids: Option<Vec<String>>,
    failed_at: Option<f64>,
}

type EntryRef = Rc<RefCell<Entry>>;

#[derive(Clone)]
enum Run {
    Detail,
    LookupParties { id: String, tries: i64 },
    RecentAct { queue: Option<String>, since: f64, more: bool },
}

#[derive(Clone)]
struct Task {
    prio: i64,
    order: i64,
    seq: i64,
    entry: Option<EntryRef>,
    id: Option<String>,
    match_id: Option<String>,
    run: Run,
    retried: bool,
}

#[derive(Clone)]
struct LiveMatch {
    state: &'static str,
    id: String,
    data: Option<Value>,
}

#[derive(Default)]
pub struct Services {
    pub history_store: RefCell<Option<HistoryStore>>,
    rank_cache: RefCell<HashMap<String, RankHit>>,
    rank_pending: RefCell<HashMap<String, SharedFut<Value>>>,
    match_cache: RefCell<IndexMap<String, Value>>,
    match_pending: RefCell<HashMap<String, SharedFut<Result<Value, Error>>>>,
    recent: RefCell<IndexMap<String, EntryRef>>, // stats récentes des joueurs croisés en partie
    records: RefCell<IndexMap<String, Value>>,    // résumé de chaque joueur d'un match téléchargé (« puuid:matchId »)
    parties_by_match: RefCell<IndexMap<String, HashMap<String, String>>>,
    party_lookups: RefCell<HashMap<String, i64>>, // matchs demandés pour repérer les groupes : -1 en cours, sinon essais
    detail_tasks: RefCell<Vec<Task>>,
    detail_running: Cell<usize>,
    detail_seq: Cell<i64>,
    live_match_id: RefCell<Option<String>>, // partie affichée : seuls ses joueurs sont servis par la file
    live_viewing: Cell<bool>,               // page Partie en direct affichée
    overlay_active: Cell<bool>,             // overlay en jeu pendant une partie (prépare aussi les stats)
    live_match: RefCell<Option<LiveMatch>>,
    live_party: RefCell<Option<(String, HashSet<String>)>>,
    live_score: RefCell<Option<(String, (f64, f64))>>,
    name_cache: RefCell<HashMap<String, (String, String)>>,
}

impl Services {
    fn next_seq(&self) -> i64 {
        let s = self.detail_seq.get();
        self.detail_seq.set(s + 1);
        s
    }
}

fn task_order(a: &Task, b: &Task) -> std::cmp::Ordering {
    a.prio.cmp(&b.prio).then(a.order.cmp(&b.order)).then(a.seq.cmp(&b.seq))
}

impl Ctx {
    // ---------- Rangs ----------
    fn rank_from_mmr(&self, mmr: &Value) -> Value {
        let act = self.assets.try_data().map(|d| d.current_act()).unwrap_or(Value::Null);
        let act = act.at("uuid").as_str().map(str::to_string);
        let seasons = mmr.at("QueueSkills").at("competitive").at("SeasonalInfoBySeasonID");
        let cur = act.as_deref().map(|a| seasons.at(a)).unwrap_or(&NULL);
        let mut tier = cur.at("CompetitiveTier").n();
        let mut rr = cur.at("RankedRating").n();
        let latest = mmr.at("LatestCompetitiveUpdate");
        if !cur.truthy() && latest.truthy() && latest.at("SeasonID").as_str() == act.as_deref() {
            tier = latest.at("TierAfterUpdate").n();
            rr = latest.at("RankedRatingAfterUpdate").n();
        }
        let mut peak: f64 = 0.0;
        if let Some(m) = seasons.as_object() {
            for s in m.values() {
                peak = peak.max(s.at("CompetitiveTier").n());
                if let Some(w) = s.at("WinsByTier").as_object() {
                    for t in w.keys() {
                        if let Ok(x) = t.parse::<f64>() {
                            peak = peak.max(x);
                        }
                    }
                }
            }
        }
        let wins = cur.at("NumberOfWinsWithPlacements").nn(cur.at("NumberOfWins")).nn(&json!(0)).clone();
        json!({ "tier": num(tier), "rr": num(rr), "peak": num(peak), "wins": wins, "games": num(cur.at("NumberOfGames").n()) })
    }

    fn rank_fut(self: &Rc<Self>, puuid: &str) -> futures_util::future::LocalBoxFuture<'static, Value> {
        use futures_util::FutureExt;
        if let Some(hit) = self.sv.rank_cache.borrow().get(puuid) {
            let ttl = if hit.failed { 30_000.0 } else { 300_000.0 };
            if now_ms() - hit.at < ttl {
                let v = hit.value.clone();
                return async move { v }.boxed_local();
            }
        }
        let existing = self.sv.rank_pending.borrow().get(puuid).cloned();
        let fut = match existing {
            Some(f) => f,
            None => {
                // Refus de Riot (erreur) : réessayé, le dernier rang lu reste affiché ; pas de MMR (404, null) :
                // « Non classé ». « real » : la valeur vient d'une vraie réponse de Riot, pas d'un échec.
                let me = self.clone();
                let id = puuid.to_string();
                let f = spawn_shared(async move {
                    let (mmr, failed) = match me.client.get_mmr(&id).await {
                        Ok(m) => (m, false),
                        Err(_) => (Value::Null, true),
                    };
                    let previous = me.sv.rank_cache.borrow().get(&id).cloned();
                    let keep = failed && previous.as_ref().map(|p| p.real).unwrap_or(false);
                    let value = if keep { previous.as_ref().unwrap().value.clone() } else { me.rank_from_mmr(&mmr) };
                    let match_id = previous.and_then(|p| p.match_id);
                    me.sv.rank_cache.borrow_mut().insert(id.clone(), RankHit { at: now_ms(), value: value.clone(), failed, real: keep || !failed, match_id });
                    me.sv.rank_pending.borrow_mut().remove(&id);
                    value
                });
                self.sv.rank_pending.borrow_mut().insert(puuid.to_string(), f.clone());
                f
            }
        };
        async move { fut.await }.boxed_local()
    }

    /// Rang pour une page : celui de Riot s'il arrive vite, sinon le dernier connu.
    pub async fn rank_soon(self: &Rc<Self>, puuid: &str) -> Value {
        let load = self.rank_fut(puuid);
        let known = self.sv.rank_cache.borrow().get(puuid).cloned();
        match known {
            Some(k) if k.real => {
                tokio::select! {
                    v = load => v,
                    _ = sleep(PAGE_WAIT_MS) => k.value,
                }
            }
            _ => load.await,
        }
    }

    /// Rang en cache (même périmé), sinon null : chargé en arrière-plan. Lu une fois par match.
    fn rank_now(self: &Rc<Self>, puuid: &str, match_id: &str) -> Value {
        let hit = self.sv.rank_cache.borrow().get(puuid).cloned();
        let age = hit.as_ref().map(|h| now_ms() - h.at).unwrap_or(f64::INFINITY);
        if let Some(h) = &hit {
            if h.failed {
                if age >= 30_000.0 {
                    drop(self.rank_fut(puuid)); // refusé par Riot : nouvel essai
                }
                return if h.real { h.value.clone() } else { Value::Null };
            }
        }
        if hit.as_ref().map(|h| h.match_id.as_deref() == Some(match_id) || age < 300_000.0).unwrap_or(false) {
            if let Some(h) = self.sv.rank_cache.borrow_mut().get_mut(puuid) {
                h.match_id = Some(match_id.to_string());
            }
        } else {
            let fut = self.rank_fut(puuid);
            let me = self.clone();
            let (id, m) = (puuid.to_string(), match_id.to_string());
            tokio::task::spawn_local(async move {
                fut.await;
                if let Some(h) = me.sv.rank_cache.borrow_mut().get_mut(&id) {
                    h.match_id = Some(m);
                }
            });
        }
        hit.map(|h| h.value).unwrap_or(Value::Null)
    }

    pub async fn names(self: &Rc<Self>, puuids: &[String]) -> HashMap<String, (String, String)> {
        let mut unique: Vec<String> = Vec::new();
        for p in puuids {
            if !p.is_empty() && !unique.contains(p) {
                unique.push(p.clone());
            }
        }
        if unique.is_empty() {
            return HashMap::new();
        }
        let res = self.client.get_names(&unique).await.unwrap_or(Value::Null);
        res.arr().iter().map(|n| (n.at("Subject").js_string(), (n.at("GameName").s().to_string(), n.at("TagLine").s().to_string()))).collect()
    }

    // ---------- Profil ----------
    fn wallet(w: &Value) -> Value {
        let b = w.at("Balances");
        let get = |k: &str| num(b.at(currency_id(k)).n());
        json!({ "vp": get("vp"), "rp": get("rp"), "kc": get("kc") })
    }

    pub async fn profile(self: &Rc<Self>) -> Res<Value> {
        let c = &self.client;
        let puuid = c.puuid_s();
        let (names, xp, loadout, wallet, rank) = tokio::join!(
            self.names(std::slice::from_ref(&puuid)),
            c.get_account_xp(),
            c.get_loadout(),
            c.get_wallet(),
            self.rank_soon(&puuid),
        );
        let (xp, loadout, wallet) = (xp.unwrap_or(Value::Null), loadout.unwrap_or(Value::Null), wallet.unwrap_or(Value::Null));
        let a = self.assets.data();
        let id = loadout.at("Identity");
        let card = id.at("PlayerCardID").as_str().filter(|s| !s.is_empty()).and_then(|x| a.card(x));
        let title = id.at("PlayerTitleID").as_str().filter(|s| !s.is_empty()).and_then(|x| a.title(x));
        let me = names.get(&puuid).cloned();
        // Skin équipé sur chaque arme (armes favorites de l'accueil).
        let mut skins = obj();
        for g in loadout.at("Guns").arr() {
            if !g.at("SkinID").truthy() {
                continue;
            }
            if let Some(s) = a.skin(&g.at("SkinID").js_string()) {
                if s.at("icon").truthy() {
                    skins.insert(g.at("ID").lower(), s.at("icon").clone());
                }
            }
        }
        let level = xp.at("Progress").at("Level").nn(id.at("AccountLevel")).clone();
        Ok(json!({
            "puuid": puuid,
            "name": me.as_ref().map(|m| m.0.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| "Joueur".into()),
            "tag": me.as_ref().map(|m| m.1.clone()).unwrap_or_default(),
            "region": opt(c.region()),
            "level": level,
            "card": card.map(|c| json!({ "wide": c.at("wide"), "small": c.at("small"), "name": c.at("name") })).unwrap_or(Value::Null),
            "title": title.map(|t| t.at("name").clone()).filter(|n| n.truthy()).unwrap_or(Value::Null),
            "rank": rank,
            "wallet": Self::wallet(&wallet),
            "skins": skins,
        }))
    }

    // ---------- Boutique ----------
    pub async fn store(self: &Rc<Self>) -> Res<Value> {
        let (front, wallet) = tokio::join!(self.client.get_storefront(), self.client.get_wallet());
        let front = front?;
        let wallet = wallet.unwrap_or(Value::Null);
        if !front.truthy() {
            return err("Boutique indisponible pour le moment.");
        }
        let now = now_ms();
        let a = self.assets.data();
        let reward = |offer: &Value| {
            let r = offer.at("Rewards").idx(0);
            if r.truthy() {
                a.item(r.at("ItemTypeID"), r.at("ItemID"))
            } else {
                json!({ "kind": "Objet", "name": "Objet" })
            }
        };
        let with = |base: Value, extra: Value| merge(&base, &extra);

        let sp = front.at("SkinsPanelLayout");
        let by_offer: HashMap<String, &Value> = sp.at("SingleItemStoreOffers").arr().iter().map(|o| (o.at("OfferID").js_string(), o)).collect();
        let daily: Vec<Value> = sp
            .at("SingleItemOffers")
            .arr()
            .iter()
            .map(|id| {
                let offer = by_offer.get(&id.js_string()).copied();
                let base = match offer {
                    Some(o) => reward(o),
                    None => a.item(&json!(item_type::SKIN), id),
                };
                with(base, json!({ "price": price(offer.map(|o| o.at("Cost")).unwrap_or(&NULL)) }))
            })
            .collect();

        let fb = front.at("FeaturedBundle");
        let raw_bundles: Vec<&Value> = if !fb.at("Bundles").arr().is_empty() {
            fb.at("Bundles").arr().iter().collect()
        } else {
            [fb.at("Bundle")].into_iter().filter(|b| b.truthy()).collect()
        };
        let bundles: Vec<Value> = raw_bundles
            .iter()
            .map(|b| {
                let info = a.bundle(&b.at("DataAssetID").js_string());
                let items: Vec<Value> = b
                    .at("Items")
                    .arr()
                    .iter()
                    .map(|i| {
                        let it = i.at("Item");
                        let mut o = a.item(it.at("ItemTypeID"), it.at("ItemID"));
                        if !it.at("Amount").is_null() {
                            o["amount"] = it.at("Amount").clone();
                        }
                        o["price"] = json!({ "currency": currency(i.at("CurrencyID").s()).unwrap_or("vp"), "amount": i.at("DiscountedPrice") });
                        o
                    })
                    .collect();
                let mut total = price(b.at("TotalDiscountedCost"));
                if total.is_null() {
                    total = json!({ "currency": "vp", "amount": num(items.iter().map(|i| i.at("price").at("amount").n()).sum()) });
                }
                let mut o = obj();
                o.insert("name".into(), info.map(|i| i.at("name")).filter(|n| n.truthy()).cloned().unwrap_or_else(|| json!("Pack")));
                insert_defined(&mut o, "icon", info.map(|i| i.at("icon")));
                o.insert("price".into(), total);
                o.insert("basePrice".into(), price(b.at("TotalBaseCost")));
                o.insert("endsAt".into(), num(now + b.at("DurationRemainingInSeconds").n() * 1000.0));
                o.insert("items".into(), Value::Array(items));
                Value::Object(o)
            })
            .collect();

        let bs = front.at("BonusStore");
        let night = if bs.truthy() {
            json!({
                "endsAt": num(now + bs.at("BonusStoreRemainingDurationInSeconds").n() * 1000.0),
                "offers": bs.at("BonusStoreOffers").arr().iter().map(|o| with(reward(o.at("Offer")), json!({
                    "price": price(o.at("Offer").at("Cost")),
                    "discounted": price(o.at("DiscountCosts")),
                    "percent": o.at("DiscountPercent"),
                    "seen": o.at("IsSeen"),
                }))).collect::<Vec<_>>(),
            })
        } else {
            Value::Null
        };

        let acc = front.at("AccessoryStore");
        let accessories = if acc.truthy() {
            json!({
                "endsAt": num(now + acc.at("AccessoryStoreRemainingDurationInSeconds").n() * 1000.0),
                "offers": acc.at("AccessoryStoreOffers").arr().iter().map(|o| with(reward(o.at("Offer")), json!({ "price": price(o.at("Offer").at("Cost")) }))).collect::<Vec<_>>(),
            })
        } else {
            Value::Null
        };

        Ok(json!({
            "wallet": Self::wallet(&wallet),
            "daily": daily,
            "dailyEndsAt": num(now + sp.at("SingleItemOffersRemainingDurationInSeconds").n() * 1000.0),
            "bundles": bundles,
            "night": night,
            "accessories": accessories,
        }))
    }

    // ---------- Collection ----------
    pub async fn collection(self: &Rc<Self>) -> Res<Value> {
        let res = self.client.get_entitlements(crate::riot::ENTITLEMENT_SKIN).await?;
        let a = self.assets.data();
        let mut seen: IndexMap<String, (f64, String, Value)> = IndexMap::new();
        for e in res.at("Entitlements").arr() {
            let Some(skin) = a.skin_by_level(&e.at("ItemID").js_string()) else { continue };
            let uuid = skin.at("uuid").js_string();
            if seen.contains_key(&uuid) {
                continue;
            }
            let tier = a.tier(&skin.at("tier").js_string());
            let mut o = obj();
            o.insert("name".into(), skin.at("name").clone());
            o.insert("icon".into(), skin.at("icon").clone());
            insert_defined(&mut o, "color", tier.map(|t| t.at("color")));
            insert_defined(&mut o, "tierIcon", tier.map(|t| t.at("icon")));
            let rank = tier.map(|t| t.at("rank").nn(&json!(-1)).n()).unwrap_or(-1.0);
            o.insert("tierRank".into(), num(rank));
            seen.insert(uuid, (rank, skin.at("name").js_string(), Value::Object(o)));
        }
        let mut list: Vec<(f64, String, Value)> = seen.into_values().collect();
        list.sort_by(|x, y| y.0.partial_cmp(&x.0).unwrap_or(std::cmp::Ordering::Equal).then_with(|| fr_cmp(&x.1, &y.1)));
        Ok(Value::Array(list.into_iter().map(|x| x.2).collect()))
    }

    // Skins que la boutique peut proposer (ceux qui ont une rareté), avec ceux que le compte possède déjà.
    pub async fn wishlist_catalog(self: &Rc<Self>) -> Res<Value> {
        let res = self.client.get_entitlements(crate::riot::ENTITLEMENT_SKIN).await.unwrap_or(Value::Null);
        let a = self.assets.data();
        let mut owned = HashSet::new();
        for e in res.at("Entitlements").arr() {
            if let Some(skin) = a.skin_by_level(&e.at("ItemID").js_string()) {
                owned.insert(skin.at("uuid").js_string());
            }
        }
        let mut list: Vec<Value> = a
            .skins()
            .iter()
            .filter(|s| s.at("tier").truthy())
            .map(|s| {
                let tier = a.tier(&s.at("tier").js_string());
                let mut o = obj();
                o.insert("uuid".into(), s.at("uuid").clone());
                o.insert("name".into(), s.at("name").clone());
                o.insert("icon".into(), s.at("icon").clone());
                o.insert("weapon".into(), s.at("weapon").clone());
                insert_defined(&mut o, "color", tier.map(|t| t.at("color")));
                insert_defined(&mut o, "tierIcon", tier.map(|t| t.at("icon")));
                o.insert("owned".into(), json!(owned.contains(&s.at("uuid").js_string())));
                Value::Object(o)
            })
            .collect();
        // Par nom : les skins d'une même arme se suivent (« Vandal (…) »).
        list.sort_by(|x, y| fr_cmp(x.at("name").s(), y.at("name").s()));
        Ok(Value::Array(list))
    }

    // ---------- Partie en direct ----------
    /// Joueurs prêts à afficher. `players` : { puuid, agent, state, identity, team }.
    async fn decorate(self: &Rc<Self>, players: &[Value], party_members: &HashSet<String>, queue: &Value, match_id: &str) -> Vec<Value> {
        // Nouvelle partie : les recherches de groupes de la précédente sont oubliées.
        if self.sv.live_match_id.borrow().as_deref() != Some(match_id) {
            self.sv.party_lookups.borrow_mut().clear();
        }
        *self.sv.live_match_id.borrow_mut() = Some(match_id.to_string());
        let queue_s = if queue.truthy() { Some(queue.js_string()) } else { None };
        // Stats lancées avant les rangs, qui partagent une limite de Riot plus basse avec l'historique RR.
        for p in players {
            self.recent_stats(p.at("puuid").s(), queue_s.as_deref(), match_id);
        }
        let ids: Vec<String> = players.iter().map(|p| p.at("puuid").js_string()).collect();
        let names = self.names_cached(&ids).await;
        let ranks: Vec<Value> = players.iter().map(|p| self.rank_now(p.at("puuid").s(), match_id)).collect();
        let me = self.client.puuid_s();
        let a = self.assets.data();
        players
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let puuid = p.at("puuid").js_string();
                let n = names.get(&puuid).cloned().unwrap_or_default();
                let is_me = puuid == me;
                let identity = p.at("identity");
                let hidden = !is_me && !party_members.contains(&puuid) && identity.at("Incognito").truthy();
                let agent = if p.at("agent").truthy() { a.agent(&p.at("agent").js_string()) } else { None };
                let agent_name = agent.map(|x| x.at("name").js_string()).filter(|s| !s.is_empty());
                let level = if identity.at("HideAccountLevel").truthy() && !is_me { Value::Null } else { identity.at("AccountLevel").clone() };
                json!({
                    "puuid": puuid,
                    "isMe": is_me,
                    "name": if hidden { agent_name.unwrap_or_else(|| "Joueur masqué".into()) } else if n.0.is_empty() { "???".into() } else { n.0.clone() },
                    "tag": if hidden { String::new() } else { n.1.clone() },
                    "hidden": hidden,
                    "level": level,
                    "agentId": agent.map(|x| x.at("uuid").clone()).unwrap_or(Value::Null),
                    "state": p.at("state").or(&NULL),
                    "rank": ranks[i],
                    "recent": self.recent_stats(&puuid, queue_s.as_deref(), match_id),
                })
            })
            .collect()
    }

    /// Membres de ton groupe, lus une fois par partie (None si Riot n'a pas répondu : redemandés ensuite).
    async fn party_member_set(self: &Rc<Self>, match_id: &str) -> Option<HashSet<String>> {
        if let Some((m, members)) = self.sv.live_party.borrow().as_ref() {
            if m == match_id {
                return Some(members.clone());
            }
        }
        let pp = self.client.get_party_player().await.ok()?;
        let party = if pp.at("CurrentPartyID").truthy() { self.client.get_party(&pp.at("CurrentPartyID").js_string()).await.ok()? } else { Value::Null };
        let members: HashSet<String> = party.at("Members").arr().iter().map(|m| m.at("Subject").js_string()).collect();
        *self.sv.live_party.borrow_mut() = Some((match_id.to_string(), members.clone()));
        Some(members)
    }

    /// Côté joué (attaque / défense) pour le score [nous, eux] donné. Red attaque en première mi-temps.
    fn side_at(team_id: &Value, mode_id: &Value, score: (f64, f64)) -> Value {
        let Some(half) = half_rounds(mode_id.s()) else { return Value::Null };
        let team = team_id.s();
        if team != "Red" && team != "Blue" {
            return Value::Null;
        }
        let round = score.0 + score.1;
        if score.0.max(score.1) > half || round >= 2.0 * half {
            return Value::Null;
        }
        json!(if (team == "Red") == (round < half) { "attack" } else { "defense" })
    }

    /// Groupe connu de chaque joueur (puuid → id de groupe) : présences et ton groupe.
    fn match_parties(&self, pr: &Value, my_party: &HashSet<String>) -> HashMap<String, String> {
        let mut parties = HashMap::new();
        for p in pr.at("presences").arr() {
            if p.at("product").s() != "valorant" {
                continue;
            }
            let d = decode_presence(p);
            let id = d.at("partyId").or(d.at("partyPresenceData").at("partyId"));
            if id.truthy() {
                parties.insert(p.at("puuid").js_string(), id.js_string());
            }
        }
        let mine = parties.get(&self.client.puuid_s()).cloned().unwrap_or_else(|| "mine".into());
        for id in my_party {
            parties.insert(id.clone(), mine.clone());
        }
        parties
    }

    /// Groupes de la partie : présences et ton groupe sûrs ; pour les autres, l'historique (`partyGuess`).
    fn mark_parties(self: &Rc<Self>, players: &mut [Value], pr: &Value, my_party: &HashSet<String>, team_of: &dyn Fn(&Value) -> String, queue: &Value, match_id: &str) {
        let known = self.match_parties(pr, my_party);
        let ids: Vec<String> = players.iter().map(|p| p.at("puuid").js_string()).collect();
        let mut root: HashMap<String, String> = ids.iter().map(|p| (p.clone(), p.clone())).collect();
        fn find(root: &HashMap<String, String>, x: &str) -> String {
            let mut x = x.to_string();
            while let Some(r) = root.get(&x) {
                if *r == x {
                    break;
                }
                x = r.clone();
            }
            x
        }
        let join = |root: &mut HashMap<String, String>, a: &str, b: &str| {
            let (ra, rb) = (find(root, a), find(root, b));
            root.insert(ra, rb);
        };
        let mut first: HashMap<String, String> = HashMap::new();
        let mut count: HashMap<String, usize> = HashMap::new();
        for puuid in &ids {
            let Some(k) = known.get(puuid) else { continue };
            *count.entry(k.clone()).or_insert(0) += 1;
            if let Some(f) = first.get(k).cloned() {
                join(&mut root, puuid, &f);
            } else {
                first.insert(k.clone(), puuid.clone());
            }
        }
        // Ton groupe est connu en entier, et deux groupes connus le sont déjà : l'historique ne sert qu'aux autres.
        let open = |p: &str| !my_party.contains(p);
        let guessable = |a: &str, b: &str| open(a) && open(b) && !(known.contains_key(a) && known.contains_key(b));
        for (a, b) in self.history_links(players, team_of, queue, match_id, &guessable) {
            join(&mut root, &a, &b);
        }
        let root_c = root.clone();
        label_parties(players, &|p| Some(find(&root_c, p.at("puuid").s())), team_of);
        for p in players.iter_mut() {
            let guess = p.at("party").truthy() && !(known.get(p.at("puuid").s()).and_then(|k| count.get(k)).copied().unwrap_or(0) > 1);
            p["partyGuess"] = json!(guess);
        }
    }

    /// Paires de coéquipiers dans le même groupe lors de leur dernière partie commune (matchs manquants demandés).
    fn history_links(self: &Rc<Self>, players: &[Value], team_of: &dyn Fn(&Value) -> String, queue: &Value, match_id: &str, guessable: &dyn Fn(&str, &str) -> bool) -> Vec<(String, String)> {
        let q = if queue.truthy() { queue.js_string() } else { String::new() };
        let ids: Vec<Option<Vec<String>>> = players
            .iter()
            .map(|p| self.sv.recent.borrow().get(&format!("{}:{}", p.at("puuid").s(), q)).and_then(|e| e.borrow().ids.clone()))
            .collect();
        let mut links = Vec::new();
        for i in 0..players.len() {
            for j in i + 1..players.len() {
                let (Some(ii), Some(jj)) = (&ids[i], &ids[j]) else { continue };
                let (pi, pj) = (players[i].at("puuid").s(), players[j].at("puuid").s());
                if team_of(&players[i]) != team_of(&players[j]) || !guessable(pi, pj) {
                    continue;
                }
                let Some(shared) = ii.iter().find(|id| id.as_str() != match_id && jj.contains(id)) else { continue };
                let parties = self.sv.parties_by_match.borrow().get(shared).cloned();
                let Some(parties) = parties else {
                    self.lookup_parties(shared);
                    continue;
                };
                if let (Some(a), Some(b)) = (parties.get(pi), parties.get(pj)) {
                    if !a.is_empty() && a == b {
                        links.push((pi.to_string(), pj.to_string()));
                    }
                }
            }
        }
        links
    }

    /// Télécharge une partie commune pour y lire les groupes, avant les stats (deux essais).
    fn lookup_parties(self: &Rc<Self>, id: &str) {
        let tries = self.sv.party_lookups.borrow().get(id).copied().unwrap_or(0);
        if tries == -1 || tries >= 2 {
            return;
        }
        self.sv.party_lookups.borrow_mut().insert(id.to_string(), -1);
        let match_id = self.sv.live_match_id.borrow().clone();
        self.queue_detail(Task { prio: -2, order: 0, seq: 0, entry: None, id: None, match_id, run: Run::LookupParties { id: id.to_string(), tries }, retried: false });
    }

    /// Score de la partie en cours [nous, eux], lu dans notre propre présence (mise à jour à chaque round).
    fn my_match_score(&self, pr: &Value) -> Option<(f64, f64)> {
        let d = my_presence(pr, &self.client.puuid_s());
        if !d.truthy() {
            return None;
        }
        let party = d.at("partyPresenceData");
        let ally = d.at("partyOwnerMatchScoreAllyTeam").nn(party.at("partyOwnerMatchScoreAllyTeam"));
        let enemy = d.at("partyOwnerMatchScoreEnemyTeam").nn(party.at("partyOwnerMatchScoreEnemyTeam"));
        if ally.is_null() || enemy.is_null() {
            return None;
        }
        Some((ally.n(), enemy.n()))
    }

    /// Partie affichée. En jeu, un rafraîchissement ne relit que la partie en cours et les présences (score).
    pub async fn live(self: &Rc<Self>) -> Res<Value> {
        self.sv.live_viewing.set(true);
        let r = self.read_live().await;
        self.pump_details(); // file restée en attente pendant que la page était quittée
        r
    }

    async fn read_live(self: &Rc<Self>) -> Res<Value> {
        // En jeu, la sélection d'agent est finie : la partie est relue d'abord, seule la plupart du temps.
        let ingame_first = self.sv.live_match.borrow().as_ref().map(|m| m.state == "ingame").unwrap_or(false);
        let phases = if ingame_first { ["ingame", "pregame"] } else { ["pregame", "ingame"] };
        let mut over = true; // Riot confirme qu'il n'y a plus de partie (une erreur ne conclut rien)
        for phase in phases {
            let player = if phase == "ingame" { self.client.get_coregame_player().await } else { self.client.get_pregame_player().await };
            let player = match player {
                Ok(p) => p,
                Err(_) => {
                    over = false;
                    continue;
                }
            };
            if !player.at("MatchID").truthy() {
                continue;
            }
            let id = player.at("MatchID").js_string();
            let live = if phase == "ingame" { self.live_ingame(&id).await? } else { self.live_pregame(&id).await? };
            if let Some(live) = live {
                return Ok(live);
            }
            over = false;
        }
        // Partie terminée : la file des stats de ses joueurs s'arrête.
        if over {
            *self.sv.live_match_id.borrow_mut() = None;
            *self.sv.live_match.borrow_mut() = None;
        }
        Ok(json!({ "state": "idle" }))
    }

    async fn live_pregame(self: &Rc<Self>, match_id: &str) -> Res<Option<Value>> {
        let c = &self.client;
        let (m, party, pr) = tokio::join!(c.get_pregame_match(match_id), self.party_member_set(match_id), c.get_presences());
        let m = m?;
        let pr = pr.unwrap_or(Value::Null);
        if !m.truthy() {
            return Ok(None);
        }
        let mid = m.at("ID").js_string();
        *self.sv.live_match.borrow_mut() = Some(LiveMatch { state: "pregame", id: mid.clone(), data: None });
        let party = party.unwrap_or_default();
        let players: Vec<Value> = m
            .at("AllyTeam")
            .at("Players")
            .arr()
            .iter()
            .map(|p| json!({ "puuid": p.at("Subject"), "agent": p.at("CharacterID"), "state": p.at("CharacterSelectionState"), "identity": p.at("PlayerIdentity") }))
            .collect();
        let mut allies = self.decorate(&players, &party, m.at("QueueID"), &mid).await;
        self.mark_parties(&mut allies, &pr, &party, &|_| "ally".to_string(), m.at("QueueID"), &mid);
        let a = self.assets.data();
        Ok(Some(json!({
            "state": "pregame",
            "matchId": m.at("ID"),
            "map": a.map_json(m.at("MapID")),
            "queue": m.at("QueueID"),
            "endsAt": num(now_ms() + m.at("PhaseTimeRemainingNS").n() / 1e6),
            "side": Self::side_at(m.at("AllyTeam").at("TeamID"), m.at("Mode"), (0.0, 0.0)),
            "allies": allies,
            "enemies": [],
        })))
    }

    async fn live_ingame(self: &Rc<Self>, match_id: &str) -> Res<Option<Value>> {
        let c = &self.client;
        let known = self.sv.live_match.borrow().as_ref().filter(|m| m.state == "ingame" && m.id == match_id).and_then(|m| m.data.clone());
        let (m, party, pr) = tokio::join!(
            async {
                match known {
                    Some(k) => Ok(k),
                    None => c.get_coregame_match(match_id).await,
                }
            },
            self.party_member_set(match_id),
            c.get_presences()
        );
        let m = m?;
        let pr = pr.unwrap_or(Value::Null);
        if !m.truthy() {
            return Ok(None);
        }
        *self.sv.live_match.borrow_mut() = Some(LiveMatch { state: "ingame", id: match_id.to_string(), data: Some(m.clone()) });
        let me = c.puuid_s();
        let my_team = m.at("Players").arr().iter().find(|p| p.at("Subject").s() == me).map(|p| p.at("TeamID").clone()).unwrap_or(Value::Null);
        // Ton équipe d'abord : ses stats sont chargées en premier.
        let mut sorted: Vec<&Value> = m.at("Players").arr().iter().collect();
        sorted.sort_by_key(|p| if *p.at("TeamID") == my_team { 0 } else { 1 });
        let players: Vec<Value> = sorted.iter().map(|p| json!({ "puuid": p.at("Subject"), "agent": p.at("CharacterID"), "identity": p.at("PlayerIdentity"), "team": p.at("TeamID") })).collect();
        let party = party.unwrap_or_default();
        let mid = m.at("MatchID").js_string();
        let all = self.decorate(&players, &party, m.at("MatchmakingData").at("QueueID"), &mid).await;
        let team_of: HashMap<String, Value> = m.at("Players").arr().iter().map(|p| (p.at("Subject").js_string(), p.at("TeamID").clone())).collect();
        let prev = self.sv.live_score.borrow().clone();
        let mut score = self.my_match_score(&pr);
        // Présence encore figée sur le score du match précédent : on l'ignore jusqu'à sa mise à jour.
        if let (Some(s), Some((pm, ps))) = (score, prev.as_ref()) {
            if *pm != mid && s.0 == ps.0 && s.1 == ps.1 && s.0 + s.1 > 0.0 {
                score = None;
            }
        }
        if score.is_none() {
            if let Some((pm, ps)) = prev.as_ref() {
                if *pm == mid {
                    score = Some(*ps); // présence illisible : dernier score connu
                }
            }
        }
        if let Some(s) = score {
            *self.sv.live_score.borrow_mut() = Some((mid.clone(), s));
        }
        let team = |p: &Value| team_of.get(p.at("puuid").s()).cloned().unwrap_or(Value::Null);
        let (allies, enemies): (Vec<Value>, Vec<Value>) = all.into_iter().partition(|p| team(p) == my_team);
        let n_allies = allies.len();
        let mut both: Vec<Value> = allies.into_iter().chain(enemies).collect();
        let team_s = |p: &Value| team(p).js_string();
        self.mark_parties(&mut both, &pr, &party, &team_s, m.at("MatchmakingData").at("QueueID"), &mid);
        let enemies = both.split_off(n_allies);
        let a = self.assets.data();
        let queue = m.at("MatchmakingData").at("QueueID").or(&NULL).clone();
        Ok(Some(json!({
            "state": "ingame",
            "matchId": m.at("MatchID"),
            "map": a.map_json(m.at("MapID")),
            "queue": queue,
            "score": score.map(|s| json!([num(s.0), num(s.1)])).unwrap_or(Value::Null),
            "side": Self::side_at(&my_team, m.at("ModeID"), score.unwrap_or((0.0, 0.0))), // sans score : début de match
            "allies": both,
            "enemies": enemies,
        })))
    }

    /// Overlay en jeu : même lecture que la page, qui fait aussi avancer la file des stats des joueurs.
    pub async fn live_overlay(self: &Rc<Self>) -> Res<Value> {
        self.sv.overlay_active.set(true);
        let r = self.read_live().await;
        self.pump_details();
        r
    }

    /// Partie finie ou overlay coupé : la file n'avance plus que pour la page.
    pub fn overlay_left(&self) {
        self.sv.overlay_active.set(false);
    }

    /// Page Partie en direct quittée : sa file attend son retour.
    pub fn live_left(&self) {
        self.sv.live_viewing.set(false);
    }

    // ---------- Historique ----------
    /// keep = false : ne garde pas le match complet en mémoire. `background` : requête de fond.
    pub async fn match_details(self: &Rc<Self>, id: &str, keep: bool, background: bool) -> Res<Value> {
        if let Some(d) = self.sv.match_cache.borrow().get(id) {
            return Ok(d.clone());
        }
        // Deux demandes simultanées du même match ne font qu'une requête ; une page n'attend jamais celle
        // d'une synchronisation de fond. Seule la version réduite est gardée.
        let key = if background && !self.sv.match_pending.borrow().contains_key(id) { format!("bg:{id}") } else { id.to_string() };
        let existing = self.sv.match_pending.borrow().get(&key).cloned();
        let fut = match existing {
            Some(f) => f,
            None => {
                let me = self.clone();
                let (mid, k) = (id.to_string(), key.clone());
                let f = spawn_shared(async move {
                    let r = me.client.get_match_details(&mid, background).await.map(|d| if d.truthy() { compact_match(&d) } else { d });
                    me.sv.match_pending.borrow_mut().remove(&k);
                    r
                });
                self.sv.match_pending.borrow_mut().insert(key, f.clone());
                f
            }
        };
        let d = fut.await?;
        if d.truthy() && keep {
            let mut cache = self.sv.match_cache.borrow_mut();
            cache.insert(id.to_string(), d.clone());
            // Garde seulement les 60 derniers matchs complets en mémoire.
            if cache.len() > 60 {
                cache.shift_remove_index(0);
            }
        }
        Ok(d)
    }

    // ---------- Stats des joueurs (partie en direct) ----------
    /// Stats en cache ou calcul lancé en arrière-plan (null en attendant).
    fn recent_stats(self: &Rc<Self>, puuid: &str, queue: Option<&str>, match_id: &str) -> Value {
        let key = format!("{}:{}", puuid, queue.unwrap_or(""));
        let hit = self.sv.recent.borrow().get(&key).cloned();
        if let Some(h) = &hit {
            let h = h.borrow();
            let retry = h.failed_at.map(|t| now_ms() - t >= 30_000.0).unwrap_or(false);
            if h.match_id.as_deref() == Some(match_id) && !retry {
                return h.value.clone();
            }
        }
        // Les anciennes stats restent affichées pendant leur mise à jour.
        let entry = Rc::new(RefCell::new(Entry {
            match_id: Some(match_id.to_string()),
            puuid: puuid.to_string(),
            queue: queue.filter(|q| !q.is_empty()).map(str::to_string),
            value: hit.as_ref().map(|h| h.borrow().value.clone()).unwrap_or(Value::Null),
            ready: false,
            form: vec![],
            rr: HashMap::new(),
            act_ids: vec![],
            listed: false,
            capped: false,
            no_act: false,
            failed: HashSet::new(),
            ids: None,
            failed_at: None,
        }));
        // Joueurs des parties passées oubliés au-delà de 200 : la partie en cours est toujours la plus récente.
        {
            let mut recent = self.sv.recent.borrow_mut();
            recent.shift_remove(&key);
            recent.insert(key, entry.clone());
            if recent.len() > 200 {
                recent.shift_remove_index(0);
            }
        }
        // Riot en panne ou limite dépassée : nouvel essai au bout de 30 s, pas à chaque rafraîchissement.
        let me = self.clone();
        let e = entry.clone();
        tokio::task::spawn_local(async move {
            if me.prepare_recent(e.clone()).await.is_err() {
                e.borrow_mut().failed_at = Some(now_ms());
            }
        });
        let v = entry.borrow().value.clone();
        v
    }

    async fn prepare_recent(self: &Rc<Self>, entry: EntryRef) -> Res<()> {
        let (puuid, queue) = {
            let e = entry.borrow();
            (e.puuid.clone(), e.queue.clone())
        };
        // En parallèle de l'historique, sauf pour toi (tes matchs sont déjà dans le cache de l'onglet Stats).
        if queue.as_deref() == Some("competitive") && puuid != self.client.puuid_s() {
            let me = self.clone();
            let (e, p) = (entry.clone(), puuid.clone());
            tokio::task::spawn_local(async move {
                let Ok(res) = me.client.get_competitive_updates(0, 10, Some(&p), false).await else { return };
                let list = res.at("Matches").arr();
                for (i, m) in list.iter().enumerate() {
                    // Une égalité rapporte peu de RR, une victoire en Immortel aussi : de 0 à ±5, le détail du match
                    // tranche, téléchargé avant tout le reste.
                    let rr = m.at("RankedRatingEarned").n();
                    let mid = m.at("MatchID").js_string();
                    if rr.abs() > 5.0 {
                        e.borrow_mut().rr.insert(mid, if rr > 0.0 { "win" } else { "loss" });
                    } else {
                        me.queue_detail(Task { prio: -1, order: i as i64, seq: 0, entry: Some(e.clone()), id: Some(mid), match_id: None, run: Run::Detail, retried: false });
                    }
                }
                {
                    let mut eb = e.borrow_mut();
                    if !eb.ready && !list.is_empty() {
                        eb.form = list.iter().map(|m| m.at("MatchID").js_string()).collect();
                        eb.ready = true;
                    }
                }
                me.publish_recent(&e);
            });
        }
        let act = self.assets.data().current_act();
        let mut queue = queue;
        let mut list = self.history_page(&puuid, queue.as_deref(), 0).await?;
        if list.is_empty() && queue.is_some() {
            queue = None;
            list = self.history_page(&puuid, None, 0).await?; // rien dans ce mode : toutes files
        }
        let act_start = act.at("start").f();
        let form;
        {
            let mut e = entry.borrow_mut();
            let ids: Vec<String> = list.iter().map(|m| m.at("MatchID").js_string()).collect();
            e.form = ids.iter().take(10).cloned().collect();
            e.ids = Some(ids); // parties communes : groupes probables (mark_parties)
            e.ready = true;
            // Acte en cours inconnu (données du jeu en retard sur un nouvel acte) : pas de moyennes plutôt que fausses.
            match act_start {
                None => e.no_act = true,
                Some(start) => e.act_ids = list.iter().filter(|m| m.at("GameStartTime").n() >= start).map(|m| m.at("MatchID").js_string()).collect(),
            }
            form = e.form.clone();
        }
        self.publish_recent(&entry);
        for (i, id) in form.into_iter().enumerate() {
            self.queue_detail(Task { prio: 0, order: i as i64, seq: 0, entry: Some(entry.clone()), id: Some(id), match_id: None, run: Run::Detail, retried: false });
        }
        // Reste de l'acte : pages suivantes de l'historique, puis détails, une fois tous les carrés servis.
        if let Some(start) = act_start {
            let more = list.len() == 20 && list[19].at("GameStartTime").n() >= start;
            let order = self.sv.next_seq();
            self.queue_detail(Task { prio: 1, order, seq: 0, entry: Some(entry.clone()), id: None, match_id: None, run: Run::RecentAct { queue, since: start, more }, retried: false });
        }
        Ok(())
    }

    async fn load_recent_act(self: &Rc<Self>, entry: &EntryRef, queue: Option<String>, since: f64, mut more: bool) {
        let puuid = entry.borrow().puuid.clone();
        // Riot ne garde qu'une centaine de parties : 5 pages au plus.
        let mut page = 1;
        while more && page < 5 {
            let list = self.history_page(&puuid, queue.as_deref(), page).await.unwrap_or_default();
            entry.borrow_mut().act_ids.extend(list.iter().filter(|m| m.at("GameStartTime").n() >= since).map(|m| m.at("MatchID").js_string()));
            more = list.len() == 20 && list[19].at("GameStartTime").n() >= since;
            page += 1;
        }
        let todo: Vec<String> = {
            let mut e = entry.borrow_mut();
            e.capped = more;
            e.listed = true;
            e.act_ids.iter().filter(|id| !e.form.contains(id)).cloned().collect()
        };
        for id in todo {
            let order = self.sv.next_seq();
            self.queue_detail(Task { prio: 1, order, seq: 0, entry: Some(entry.clone()), id: Some(id), match_id: None, run: Run::Detail, retried: false });
        }
        self.publish_recent(entry);
    }

    /// File commune des téléchargements : groupes (prio -2), résultats douteux du RR (-1), carrés (0), acte (1).
    fn queue_detail(self: &Rc<Self>, mut task: Task) {
        task.seq = self.sv.next_seq();
        self.sv.detail_tasks.borrow_mut().push(task);
        self.pump_details();
    }

    pub fn pump_details(self: &Rc<Self>) {
        // Page quittée : la file attend son retour (voir live_left) plutôt que d'user la limite de Riot.
        while (self.sv.live_viewing.get() || self.sv.overlay_active.get()) && self.sv.detail_running.get() < 4 {
            let task = {
                let mut tasks = self.sv.detail_tasks.borrow_mut();
                if tasks.is_empty() {
                    break;
                }
                let best = (0..tasks.len()).min_by(|a, b| task_order(&tasks[*a], &tasks[*b])).unwrap();
                tasks.remove(best)
            };
            let live = self.sv.live_match_id.borrow().clone();
            // Partie terminée ou autre partie, ou stats du joueur relancées entre-temps : abandonné.
            let stale = match &task.entry {
                Some(e) => {
                    let eb = e.borrow();
                    let key = format!("{}:{}", eb.puuid, eb.queue.as_deref().unwrap_or(""));
                    eb.match_id != live || !self.sv.recent.borrow().get(&key).map(|x| Rc::ptr_eq(x, e)).unwrap_or(false)
                }
                None => task.match_id != live,
            };
            if stale {
                if let Run::LookupParties { id, .. } = &task.run {
                    self.sv.party_lookups.borrow_mut().remove(id);
                }
                continue;
            }
            // Carré déjà donné par le RR : le détail ne sert plus qu'aux moyennes, s'il est de l'acte.
            if task.prio == 0 {
                if let (Some(e), Some(id)) = (&task.entry, &task.id) {
                    let (has_rr, in_act) = {
                        let eb = e.borrow();
                        (eb.rr.contains_key(id), eb.act_ids.contains(id))
                    };
                    if has_rr {
                        if in_act {
                            let order = self.sv.next_seq();
                            self.queue_detail(Task { prio: 1, order, ..task });
                        }
                        continue;
                    }
                }
            }
            self.sv.detail_running.set(self.sv.detail_running.get() + 1);
            let me = self.clone();
            tokio::task::spawn_local(async move {
                match &task.run {
                    Run::Detail => me.run_detail(&task).await,
                    Run::LookupParties { id, tries } => {
                        let d = me.match_details(id, false, false).await.unwrap_or(Value::Null);
                        if d.truthy() {
                            me.absorb(id, &d);
                        }
                        me.sv.party_lookups.borrow_mut().insert(id.clone(), if d.truthy() { 2 } else { tries + 1 });
                    }
                    Run::RecentAct { queue, since, more } => {
                        if let Some(e) = &task.entry {
                            me.load_recent_act(e, queue.clone(), *since, *more).await;
                        }
                    }
                }
                me.sv.detail_running.set(me.sv.detail_running.get() - 1);
                me.pump_details();
            });
        }
    }

    async fn run_detail(self: &Rc<Self>, task: &Task) {
        let (Some(entry), Some(id)) = (&task.entry, &task.id) else { return };
        let puuid = entry.borrow().puuid.clone();
        if self.match_record(id, &puuid).await.is_none() {
            // Détail indisponible : un second essai après les autres joueurs, puis abandon (compté comme chargé).
            if !task.retried {
                let order = if task.prio == 1 { self.sv.next_seq() } else { task.order + 10 };
                self.queue_detail(Task { order, retried: true, ..task.clone() });
            } else {
                entry.borrow_mut().failed.insert(id.clone());
            }
        }
        self.publish_recent(entry);
    }

    /// Résumé d'un joueur dans un match : cache de l'onglet Stats pour toi, sinon téléchargé.
    async fn match_record(self: &Rc<Self>, id: &str, puuid: &str) -> Option<Value> {
        if let Some(hit) = self.cached_record(id, puuid) {
            return Some(hit);
        }
        let d = self.match_details(id, false, false).await.ok().filter(|d| d.truthy())?;
        self.absorb(id, &d);
        self.cached_record(id, puuid)
    }

    /// Ce qu'un match téléchargé apprend : groupes de ses joueurs, et résumé de chaque joueur suivi.
    fn absorb(self: &Rc<Self>, id: &str, d: &Value) {
        {
            let mut pbm = self.sv.parties_by_match.borrow_mut();
            pbm.insert(id.to_string(), d.at("players").arr().iter().map(|p| (p.at("subject").js_string(), if p.at("partyId").is_null() { String::new() } else { p.at("partyId").js_string() })).collect());
            if pbm.len() > 2000 {
                pbm.shift_remove_index(0);
            }
        }
        // Tous les joueurs suivis d'un coup : les membres d'un même groupe ont les mêmes parties.
        let tracked: HashSet<String> = self.sv.recent.borrow().values().map(|e| e.borrow().puuid.clone()).collect();
        let a = self.assets.data();
        let mut records = self.sv.records.borrow_mut();
        for p in d.at("players").arr() {
            let s = p.at("subject").js_string();
            if !p.at("isObserver").truthy() && tracked.contains(&s) {
                let r = crate::stats::record(&a, d, &s);
                records.insert(format!("{s}:{id}"), r);
            }
        }
        while records.len() > 5000 {
            records.shift_remove_index(0);
        }
    }

    fn cached_record(&self, id: &str, puuid: &str) -> Option<Value> {
        let k = format!("{puuid}:{id}");
        if let Some(r) = self.sv.records.borrow().get(&k).filter(|r| r.truthy()) {
            return Some(r.clone());
        }
        self.st.cached_match(&k)
    }

    /// Une page de 20 parties de l'historique d'un joueur, de la plus récente à la plus ancienne.
    async fn history_page(&self, puuid: &str, queue: Option<&str>, page: u32) -> Res<Vec<Value>> {
        let h = self.client.get_match_history(page * 20, (page + 1) * 20, queue, Some(puuid), false).await?;
        Ok(h.at("History").arr().to_vec())
    }

    fn publish_recent(&self, entry: &EntryRef) {
        let mut e = entry.borrow_mut();
        if !e.ready {
            return;
        }
        let recs: Vec<Value> = e.act_ids.iter().filter_map(|id| self.cached_record(id, &e.puuid)).collect();
        let sum = |k: &str| recs.iter().map(|r| r.at(k).n()).sum::<f64>();
        let shots = sum("head") + sum("body") + sum("leg");
        // Acte complet : liste connue et chaque partie résumée ou abandonnée.
        let done = e.no_act || (e.listed && e.act_ids.iter().all(|id| e.failed.contains(id) || self.cached_record(id, &e.puuid).is_some()));
        let form: Vec<Value> = e
            .form
            .iter()
            .map(|id| {
                let r = self.cached_record(id, &e.puuid).map(|r| r.at("result").clone()).filter(|r| r.truthy());
                r.unwrap_or_else(|| json!(e.rr.get(id).copied().unwrap_or("pending")))
            })
            .collect();
        let mut v = json!({
            "form": form,
            "n": recs.len(),
            "total": e.act_ids.len(),
            "loading": !done,
            "capped": e.capped,
            "noAct": e.no_act,
        });
        if !recs.is_empty() {
            v["kd"] = num(sum("kills") / sum("deaths").max(1.0));
            v["hs"] = if shots > 0.0 { num(sum("head") / shots * 100.0) } else { Value::Null };
        }
        e.value = v;
    }

    /// Pseudos via le service de noms de Riot (le détail des matchs ne les fournit plus), mis en cache.
    pub async fn names_cached(self: &Rc<Self>, puuids: &[String]) -> HashMap<String, (String, String)> {
        let missing: Vec<String> = {
            let cache = self.sv.name_cache.borrow();
            let mut seen = HashSet::new();
            puuids.iter().filter(|id| !id.is_empty() && !cache.contains_key(*id) && seen.insert((*id).clone())).cloned().collect()
        };
        let batches: Vec<Vec<String>> = missing.chunks(50).map(|c| c.to_vec()).collect();
        let found = futures_util::future::join_all(batches.iter().map(|b| self.client.get_names(b))).await;
        {
            let mut cache = self.sv.name_cache.borrow_mut();
            for res in found.into_iter().flatten() {
                for n in res.arr() {
                    if n.truthy() {
                        cache.insert(n.at("Subject").js_string(), (n.at("GameName").or(&json!("")).js_string(), n.at("TagLine").or(&json!("")).js_string()));
                    }
                }
            }
        }
        let cache = self.sv.name_cache.borrow();
        puuids.iter().filter_map(|id| cache.get(id).map(|n| (id.clone(), n.clone()))).collect()
    }

    /// Résumé gardé sur disque (voir HistoryStore) : pseudo vide s'il est inconnu, carte par son identifiant.
    fn summarize_match(&self, d: &Value, names: &HashMap<String, (String, String)>) -> Option<Value> {
        let my_id = self.client.puuid_s();
        let me = d.at("players").arr().iter().find(|p| p.at("subject").s() == my_id)?;
        if me.at("isObserver").truthy() {
            return None; // partie suivie en observateur : rien à résumer
        }
        let teams = d.at("teams").arr();
        let my_team = teams.iter().find(|t| t.at("teamId") == me.at("teamId"));
        let other = teams.iter().find(|t| t.at("teamId") != me.at("teamId"));
        let mut result = "loss";
        if my_team.map(|t| t.at("won").truthy()).unwrap_or(false) {
            result = "win";
        } else if let (Some(m), Some(o)) = (my_team, other) {
            if !o.at("won").truthy() && m.at("roundsWon") == o.at("roundsWon") {
                result = "draw";
            }
        }
        let a = self.assets.data();
        // Résumé détaillé de chaque joueur (même calcul que l'onglet Stats).
        let mut players: Vec<Value> = d
            .at("players")
            .arr()
            .iter()
            .filter(|p| !p.at("isObserver").truthy())
            .map(|p| {
                let subject = p.at("subject").js_string();
                let r = crate::stats::record(&a, d, &subject);
                let st = p.at("stats");
                let rounds = r.at("rounds").n().max(0.0);
                let rounds = if rounds > 0.0 { rounds } else if st.at("roundsPlayed").n() > 0.0 { st.at("roundsPlayed").n() } else { 1.0 };
                let rounds = rounds.max(1.0);
                let shots = r.at("head").n() + r.at("body").n() + r.at("leg").n();
                let n = names.get(&subject);
                let name = n.map(|n| n.0.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| p.at("gameName").or(&json!("")).js_string());
                let tag = n.map(|n| n.1.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| p.at("tagLine").or(&json!("")).js_string());
                json!({
                    "puuid": subject,
                    "name": name,
                    "tag": tag,
                    "agentId": if p.at("characterId").truthy() { p.at("characterId").lower() } else { String::new() },
                    "teamId": p.at("teamId"),
                    "team": if p.at("teamId") == me.at("teamId") { "ally" } else { "enemy" },
                    "level": p.at("accountLevel").clone(),
                    "tier": num(p.at("competitiveTier").n()),
                    "party": p.at("partyId").or(&NULL),
                    "kills": num(st.at("kills").n()),
                    "deaths": num(st.at("deaths").n()),
                    "assists": num(st.at("assists").n()),
                    "acs": num((st.at("score").n() / rounds).round()),
                    "adr": num((r.at("damage").n() / rounds).round()),
                    "hs": if shots > 0.0 { num((r.at("head").n() / shots * 100.0).round()) } else { Value::Null },
                    "fb": num(r.at("fb").n()),
                    "kast": if r.at("kast").is_null() { Value::Null } else { num((r.at("kast").n() / rounds * 100.0).round()) },
                    "isMe": subject == my_id,
                })
            })
            .collect();
        // Tri stable par ACS décroissant.
        players.sort_by(|x, y| y.at("acs").n().partial_cmp(&x.at("acs").n()).unwrap_or(std::cmp::Ordering::Equal));
        label_parties(&mut players, &|p| p.at("party").as_str().filter(|s| !s.is_empty()).map(str::to_string), &|p| p.at("teamId").js_string());

        // MVP de la partie (meilleur ACS) et MVP de l'autre équipe.
        if !players.is_empty() {
            players[0]["mvp"] = json!("match");
            let first_team = players[0].at("teamId").clone();
            if let Some(i) = players.iter().position(|p| *p.at("teamId") != first_team) {
                if teams.len() == 2 {
                    players[i]["mvp"] = json!("team");
                }
            }
        }
        let mine_i = players.iter().position(|p| p.at("isMe").truthy())?;
        let mine = players[mine_i].clone();
        let mi = d.at("matchInfo");
        let teams_out = if teams.len() == 2 {
            let (m, o) = (my_team?, other?);
            Value::Array(
                [m, o]
                    .iter()
                    .map(|t| {
                        json!({
                            "teamId": t.at("teamId"),
                            "side": if t.at("teamId") == me.at("teamId") { "ally" } else { "enemy" },
                            "won": t.at("won").truthy(),
                            "rounds": t.at("roundsWon"),
                            "players": players.iter().filter(|p| p.at("teamId") == t.at("teamId")).cloned().collect::<Vec<_>>(),
                        })
                    })
                    .collect(),
            )
        } else {
            // Combat à mort : classement unique.
            json!([{ "teamId": "all", "side": "all", "won": result == "win", "rounds": null, "players": players }])
        };
        Some(json!({
            "id": mi.at("matchId"),
            "mapId": mi.at("mapId").or(&NULL),
            "queue": mi.at("queueID").or(mi.at("queueId")).or(&json!("")),
            "startedAt": mi.at("gameStartMillis"),
            "lengthMs": mi.at("gameLengthMillis"),
            "agentId": mine.at("agentId"),
            "kills": mine.at("kills"),
            "deaths": mine.at("deaths"),
            "assists": mine.at("assists"),
            "acs": mine.at("acs"),
            "adr": mine.at("adr"),
            "hs": mine.at("hs"),
            "tier": mine.at("tier"),
            "mvp": mine.at("mvp").or(&NULL),
            "placement": mine_i + 1,
            "playerCount": players.len(),
            "result": result,
            "score": match (my_team, other) { (Some(m), Some(o)) => json!([m.at("roundsWon"), o.at("roundsWon")]), _ => Value::Null },
            "teams": teams_out,
        }))
    }

    /// Résumé prêt à afficher : carte, et nom de l'agent pour un pseudo inconnu.
    fn present(&self, s: &Value) -> Value {
        let a = self.assets.data();
        let mut out = s.clone();
        out["map"] = a.map_json(s.at("mapId"));
        let teams: Vec<Value> = s
            .at("teams")
            .arr()
            .iter()
            .map(|t| {
                let mut t = t.clone();
                let players: Vec<Value> = t
                    .at("players")
                    .arr()
                    .iter()
                    .map(|p| {
                        if p.at("name").truthy() {
                            p.clone()
                        } else {
                            let mut p = p.clone();
                            p["name"] = a.agent(p.at("agentId").s()).map(|x| x.at("name").clone()).filter(|n| n.truthy()).unwrap_or_else(|| json!("Joueur"));
                            p
                        }
                    })
                    .collect();
                t["players"] = Value::Array(players);
                t
            })
            .collect();
        out["teams"] = Value::Array(teams);
        out
    }

    /// 15 derniers matchs du mode. Les résumés déjà faits viennent du disque : seules les nouvelles parties
    /// sont téléchargées.
    pub async fn history(self: &Rc<Self>, queue: Option<String>) -> Res<Value> {
        let puuid = self.client.puuid_s();
        let h = self.client.get_match_history(0, 15, queue.as_deref(), None, false).await?;
        let ids: Vec<String> = h.at("History").arr().iter().map(|m| m.at("MatchID").js_string()).collect();
        let saved: HashMap<String, Value> = {
            let store = self.sv.history_store.borrow();
            let store = store.as_ref().unwrap();
            ids.iter().filter_map(|id| store.get(&puuid, id).map(|s| (id.clone(), s))).collect()
        };
        let todo: Vec<&String> = ids.iter().filter(|id| !saved.contains_key(*id)).collect();
        let details: Vec<Value> = futures_util::future::join_all(todo.iter().map(|id| self.match_details(id, true, false)))
            .await
            .into_iter()
            .filter_map(|r| r.ok())
            .filter(|d| d.truthy())
            .collect();
        // Pseudos des nouvelles parties, et de ceux restés inconnus (service des noms en panne la dernière fois).
        let mut wanted: Vec<String> = details.iter().flat_map(|d| d.at("players").arr().iter().map(|p| p.at("subject").js_string())).collect();
        for s in saved.values() {
            for t in s.at("teams").arr() {
                for p in t.at("players").arr() {
                    if !p.at("name").truthy() {
                        wanted.push(p.at("puuid").js_string());
                    }
                }
            }
        }
        let names = self.names_cached(&wanted).await;
        let named = |s: &Value| -> Value {
            let all_named = s.at("teams").arr().iter().all(|t| t.at("players").arr().iter().all(|p| p.at("name").truthy() || names.get(p.at("puuid").s()).map(|n| n.0.is_empty()).unwrap_or(true)));
            if all_named {
                return s.clone();
            }
            let mut s = s.clone();
            let teams: Vec<Value> = s
                .at("teams")
                .arr()
                .iter()
                .map(|t| {
                    let mut t = t.clone();
                    let players: Vec<Value> = t
                        .at("players")
                        .arr()
                        .iter()
                        .map(|p| {
                            if p.at("name").truthy() {
                                return p.clone();
                            }
                            let mut p = p.clone();
                            if let Some(n) = names.get(p.at("puuid").s()) {
                                p["name"] = json!(n.0);
                                p["tag"] = json!(n.1);
                            }
                            p
                        })
                        .collect();
                    t["players"] = Value::Array(players);
                    t
                })
                .collect();
            s["teams"] = Value::Array(teams);
            s
        };
        let fresh: HashMap<String, Value> = details.iter().filter_map(|d| self.summarize_match(d, &names)).map(|s| (s.at("id").js_string(), s)).collect();
        let list: Vec<Value> = ids.iter().filter_map(|id| if let Some(s) = saved.get(id) { Some(named(s)) } else { fresh.get(id).cloned() }).collect();
        if self.client.puuid_s() == puuid {
            if let Some(store) = self.sv.history_store.borrow_mut().as_mut() {
                store.put(&puuid, queue.as_deref(), &list);
            }
        }
        Ok(Value::Array(list.iter().map(|s| self.present(s)).collect()))
    }

    /// Dernière liste affichée pour ce mode, lue sur disque sans attendre Riot (null si jamais chargée).
    pub fn history_cached(&self, queue: Option<String>) -> Value {
        let list = self.sv.history_store.borrow().as_ref().and_then(|s| s.list(&self.client.puuid_s(), queue.as_deref()));
        match list {
            Some(l) => Value::Array(l.iter().map(|s| self.present(s)).collect()),
            None => Value::Null,
        }
    }

    // ---------- Groupe ----------
    pub async fn party(self: &Rc<Self>) -> Res<Value> {
        let pp = self.client.get_party_player().await?;
        if !pp.at("CurrentPartyID").truthy() {
            return Ok(Value::Null);
        }
        let p = self.client.get_party(&pp.at("CurrentPartyID").js_string()).await?;
        if !p.truthy() {
            return Ok(Value::Null);
        }
        let members = p.at("Members").arr();
        let ids: Vec<String> = members.iter().map(|m| m.at("Subject").js_string()).collect();
        let (names, ranks) = tokio::join!(self.names_cached(&ids), futures_util::future::join_all(ids.iter().map(|id| self.rank_soon(id))));
        let me = self.client.puuid_s();
        let a = self.assets.data();
        let is_owner = members.iter().find(|m| m.at("Subject").s() == me).map(|m| m.at("IsOwner").truthy()).unwrap_or(false);
        Ok(json!({
            "id": p.at("ID"),
            "state": p.at("State"),
            "open": p.at("Accessibility").s() == "OPEN",
            "queue": p.at("MatchmakingData").at("QueueID").or(&json!("")),
            "eligibleQueues": p.at("EligibleQueues").or(&json!([])),
            "isOwner": is_owner,
            "queueEntryTime": p.at("QueueEntryTime"),
            "members": members.iter().enumerate().map(|(i, m)| {
                let ident = m.at("PlayerIdentity");
                let card = if ident.at("PlayerCardID").truthy() { a.card(&ident.at("PlayerCardID").js_string()) } else { None };
                let n = names.get(m.at("Subject").s());
                json!({
                    "puuid": m.at("Subject"),
                    "name": n.map(|n| n.0.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| "???".into()),
                    "tag": n.map(|n| n.1.clone()).unwrap_or_default(),
                    "owner": m.at("IsOwner").truthy(),
                    "ready": m.at("IsReady").truthy(),
                    "level": ident.at("AccountLevel").clone(),
                    "card": card.map(|c| c.at("small").clone()).filter(|v| v.truthy()).unwrap_or(Value::Null),
                    "rank": ranks[i],
                    "isMe": m.at("Subject").s() == me,
                })
            }).collect::<Vec<_>>(),
        }))
    }

    // ---------- Amis ----------
    pub async fn friends(self: &Rc<Self>) -> Res<Value> {
        let (fr, pr) = tokio::join!(self.client.get_friends(), self.client.get_presences());
        let fr = fr?;
        let pr = pr.unwrap_or(Value::Null);
        let me = self.client.puuid_s();
        let mut presences: HashMap<String, Value> = HashMap::new();
        let mut my_party: Option<String> = None; // pour repérer les amis qui sont dans ton groupe
        for p in pr.at("presences").arr() {
            if p.at("puuid").s() == me {
                if p.at("product").s() == "valorant" {
                    let d = decode_presence(p);
                    let id = d.at("partyId").or(d.at("partyPresenceData").at("partyId"));
                    my_party = if id.truthy() { Some(id.js_string()) } else { None };
                }
                continue;
            }
            let key = p.at("puuid").js_string();
            if !presences.contains_key(&key) || p.at("product").s() == "valorant" {
                presences.insert(key, p.clone());
            }
        }
        let a = self.assets.data();
        let mut list: Vec<Value> = fr
            .at("friends")
            .arr()
            .iter()
            .map(|f| {
                let p = presences.get(f.at("puuid").s());
                let d = match p {
                    Some(p) if p.at("product").s() == "valorant" => decode_presence(p),
                    _ => Value::Null,
                };
                let m = d.at("matchPresenceData");
                let party = d.at("partyPresenceData");
                let player = d.at("playerPresenceData");
                let loop_state = d.at("sessionLoopState").or(m.at("sessionLoopState")).or(&NULL).clone();
                let card_id = d.at("playerCardId").or(player.at("playerCardId"));
                let title_id = d.at("playerTitleId").or(player.at("playerTitleId"));
                let card = if card_id.truthy() { a.card(&card_id.js_string()) } else { None };
                let title = if title_id.truthy() { a.title(&title_id.js_string()) } else { None };
                let map = if d.truthy() { a.map(d.at("matchMap").or(m.at("matchMap")).or(d.at("partyOwnerMatchMap")).or(party.at("partyOwnerMatchMap"))) } else { None };
                let party_id = d.at("partyId").or(party.at("partyId"));
                let party_id = if party_id.truthy() { Some(party_id.js_string()) } else { None };
                let seen = f.at("last_online_ts").js_string().parse::<f64>().ok().filter(|x| *x != 0.0 && !x.is_nan()); // en ms, parfois en secondes
                let ally = d.at("partyOwnerMatchScoreAllyTeam").nn(party.at("partyOwnerMatchScoreAllyTeam"));
                let enemy = d.at("partyOwnerMatchScoreEnemyTeam").nn(party.at("partyOwnerMatchScoreEnemyTeam"));
                let num_or = |v: &Value, d: f64| v.js_string().parse::<f64>().ok().filter(|x| *x != 0.0 && !x.is_nan()).unwrap_or(d);
                json!({
                    "puuid": f.at("puuid"),
                    "pid": f.at("pid"),
                    "name": f.at("game_name").or(p.map(|p| p.at("game_name")).unwrap_or(&NULL)).or(&json!("???")),
                    "tag": f.at("game_tag").or(p.map(|p| p.at("game_tag")).unwrap_or(&NULL)).or(&json!("")),
                    "note": f.at("note").or(&json!("")),
                    "online": p.map(|p| p.at("state").s() != "offline").unwrap_or(false),
                    "status": p.map(|p| p.at("state").clone()).filter(|s| s.truthy()).unwrap_or_else(|| json!("offline")),
                    "product": p.map(|p| p.at("product").clone()).filter(|s| s.truthy()).unwrap_or(Value::Null),
                    "lastOnline": seen.map(|s| num(if s < 1e12 { s * 1000.0 } else { s })).unwrap_or(Value::Null),
                    "card": card.map(|c| json!({ "small": c.at("small"), "wide": c.at("wide") })).unwrap_or(Value::Null),
                    "title": title.map(|t| t.at("name").clone()).filter(|n| n.truthy()).unwrap_or(Value::Null),
                    "valorant": if d.truthy() {
                        json!({
                            "loop": loop_state,
                            "queue": d.at("queueId").or(m.at("queueId")).or(&json!("")),
                            "map": map.map(|x| json!({ "name": x.at("name"), "icon": x.at("listIcon"), "splash": x.at("splash") })).unwrap_or(Value::Null),
                            "partySize": num(num_or(d.at("partySize").or(party.at("partySize")), 1.0)),
                            "partyMax": num(num_or(d.at("maxPartySize").or(party.at("maxPartySize")), 5.0)),
                            "partyState": d.at("partyState").or(party.at("partyState")).or(&json!("")),
                            "withMe": my_party.is_some() && party_id == my_party,
                            "level": d.at("accountLevel").or(player.at("accountLevel")).or(&NULL),
                            "tier": d.at("competitiveTier").nn(player.at("competitiveTier")).nn(&json!(0)),
                            "score": if !ally.is_null() { json!([ally, enemy]) } else { Value::Null },
                            "idle": d.at("isIdle").nn(player.at("isIdle")).truthy(),
                        })
                    } else { Value::Null },
                })
            })
            .collect();
        let weight = |f: &Value| -> i32 {
            if !f.at("online").truthy() {
                3
            } else {
                let lp = f.at("valorant").at("loop").s();
                if lp == "INGAME" || lp == "PREGAME" {
                    0
                } else if f.at("valorant").truthy() {
                    1
                } else {
                    2
                }
            }
        };
        list.sort_by(|a, b| weight(a).cmp(&weight(b)).then_with(|| fr_cmp(&a.at("name").js_string(), &b.at("name").js_string())));
        Ok(Value::Array(list))
    }

    // ---------- Messagerie ----------
    /// Messages non lus par conversation privée : { pid: { count, last } }.
    pub async fn chat_unread(self: &Rc<Self>) -> Res<Value> {
        let res = self.client.get_conversations().await?;
        let mut unread = obj();
        for c in res.at("conversations").arr() {
            if c.at("type").s() == "chat" && c.at("unread_count").n() > 0.0 && !c.at("muted").truthy() {
                let mut entry = json!({ "count": c.at("unread_count") });
                if let Some(mid) = c.get("mid") {
                    entry["last"] = mid.clone();
                }
                unread.insert(c.at("cid").js_string(), entry);
            }
        }
        Ok(Value::Object(unread))
    }

    pub async fn chat_messages(self: &Rc<Self>, cid: &str) -> Res<Value> {
        if !cid_ok(cid) {
            return err("Conversation invalide.");
        }
        // 404 = aucune conversation avec cet ami pour l'instant.
        let res = match self.client.get_messages(cid).await {
            Ok(r) => r,
            Err(e) if e.status == Some(404) => Value::Null,
            Err(e) => return Err(e),
        };
        let me = self.client.puuid_s();
        let mut list: Vec<Value> = res
            .at("messages")
            .arr()
            .iter()
            .filter(|m| m.at("cid").s() == cid && m.at("type").s() == "chat" && !m.at("uicEvent").truthy())
            .map(|m| {
                json!({
                    "id": m.at("id"),
                    "mine": m.at("puuid").s() == me,
                    "body": m.at("body").or(&json!("")),
                    "time": num(m.at("time").js_string().parse::<f64>().ok().filter(|x| !x.is_nan()).unwrap_or(0.0)),
                    "name": m.at("game_name").or(m.at("name")).or(&json!("")),
                })
            })
            .collect();
        list.sort_by(|a, b| a.at("time").n().partial_cmp(&b.at("time").n()).unwrap_or(std::cmp::Ordering::Equal));
        Ok(Value::Array(list))
    }
}
