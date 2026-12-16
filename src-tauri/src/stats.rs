// Statistiques façon tracker. Les matchs sont synchronisés en arrière-plan (au lancement puis toutes les
// 5 minutes) et résumés dans un cache disque : la page Stats lit ce cache et s'affiche instantanément.
use crate::app::{spawn_shared, Ctx, SharedFut};
use crate::assets::Data;
use crate::util::*;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;

// v2 : dégâts reçus (DDΔ), durée, place dans la partie, manches parfaites et clutchs. Les résumés v1 restent
// affichés ; ceux encore présents dans l'historique Riot sont retéléchargés pour être complétés.
const RECORD_VERSION: f64 = 2.0;
const MIN_RECORD_VERSION: f64 = 1.0;
const MAX_MATCHES: usize = 2000;
const TRADE_WINDOW_MS: f64 = 5000.0;
const PAGE: u32 = 20; // l'historique Riot renvoie au plus 20 éléments par requête
const MAX_PAGES: u32 = 15;
const WORKERS: usize = 3;
// Riot en pause : la page reprend les derniers rangs connus plutôt que d'attendre.
const PAGE_WAIT_MS: f64 = 1500.0;

/// Résumé d'un match du point de vue d'un joueur (null pour un observateur).
pub fn record(a: &Data, d: &Value, puuid: &str) -> Value {
    let players = d.at("players").arr();
    let Some(me) = players.iter().find(|p| p.at("subject").s() == puuid) else { return Value::Null };
    if me.at("isObserver").truthy() {
        return Value::Null; // observateur : ni agent ni statistiques
    }
    let rounds = d.at("roundResults").arr();
    let team_of: HashMap<&str, &Value> = players.iter().map(|p| (p.at("subject").s(), p.at("teamId"))).collect();
    let my_team_id = me.at("teamId");
    let teams = d.at("teams").arr();
    let my_team = teams.iter().find(|t| t.at("teamId") == my_team_id);
    let other = teams.iter().find(|t| t.at("teamId") != my_team_id);

    let (mut damage, mut received, mut head, mut body, mut leg) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for r in rounds {
        for ps in r.at("playerStats").arr() {
            for hit in ps.at("damage").arr() {
                let (sub, rec) = (ps.at("subject").s(), hit.at("receiver").s());
                if sub == puuid && rec != puuid {
                    damage += hit.at("damage").n();
                    head += hit.at("headshots").n();
                    body += hit.at("bodyshots").n();
                    leg += hit.at("legshots").n();
                } else if sub != puuid && rec == puuid {
                    received += hit.at("damage").n();
                }
            }
        }
    }
    let round_key = |v: &Value, i: usize| -> String { if v.is_null() { i.to_string() } else { v.js_string() } };
    let winner_of: HashMap<String, &Value> = rounds.iter().enumerate().map(|(i, r)| (round_key(r.at("roundNum"), i), r.at("winningTeam"))).collect();

    // Toutes les éliminations, regroupées par manche (dans l'ordre de première apparition).
    let mut kills_by_round: indexmap::IndexMap<String, Vec<Value>> = indexmap::IndexMap::new();
    let all_kills: Vec<Value> = if !d.at("kills").arr().is_empty() {
        d.at("kills").arr().to_vec()
    } else {
        rounds
            .iter()
            .enumerate()
            .flat_map(|(i, r)| {
                let round = r.at("roundNum").nn(&json!(i)).clone();
                r.at("playerStats").arr().iter().flat_map(move |p| {
                    let round = round.clone();
                    p.at("kills").arr().iter().map(move |k| {
                        let mut k = k.clone();
                        k["round"] = round.clone();
                        k
                    })
                })
            })
            .collect()
    };
    for k in all_kills {
        kills_by_round.entry(k.at("round").js_string()).or_default().push(k);
    }

    let t = |k: &Value| -> f64 { k.at("roundTime").nn(k.at("timeSinceRoundStartMillis")).n() };
    let (mut fb, mut fd, mut kast, mut k3, mut k4, mut k5, mut flawless) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let mut clutches: Vec<Value> = vec![]; // une entrée par clutch gagné : adversaires en vie quand tu es resté seul
    let mut weapons: indexmap::IndexMap<String, f64> = indexmap::IndexMap::new();
    let roster: Vec<&Value> = players.iter().filter(|p| !p.at("isObserver").truthy()).collect();
    let team_mode = teams.len() == 2; // pas de manches parfaites ni de clutchs en combat à mort
    let same_team = |id: &str| team_of.get(id).map(|t| *t == my_team_id).unwrap_or(my_team_id.is_null());
    for (round, list) in kills_by_round.iter_mut() {
        // Tri stable par instant de l'élimination.
        list.sort_by(|a, b| t(a).partial_cmp(&t(b)).unwrap_or(std::cmp::Ordering::Equal));
        if list.first().map(|k| k.at("killer").s() == puuid).unwrap_or(false) {
            fb += 1.0;
        }
        if list.first().map(|k| k.at("victim").s() == puuid).unwrap_or(false) {
            fd += 1.0;
        }
        let mine: Vec<&Value> = list.iter().filter(|k| k.at("killer").s() == puuid).collect();
        match mine.len() {
            3 => k3 += 1.0,
            4 => k4 += 1.0,
            n if n >= 5 => k5 += 1.0,
            _ => {}
        }
        for k in &mine {
            let fd2 = k.at("finishingDamage");
            let ty = fd2.at("damageType").s();
            let key = if ty == "Weapon" && fd2.at("damageItem").truthy() {
                fd2.at("damageItem").lower()
            } else if ty == "Ability" {
                "ability".into()
            } else {
                "other".into()
            };
            *weapons.entry(key).or_insert(0.0) += 1.0;
        }

        // KAST : kill, assist, survie ou mort échangée par un coéquipier dans les 5 s.
        let death = list.iter().find(|k| k.at("victim").s() == puuid);
        let assisted = list.iter().any(|k| k.at("assistants").arr().iter().any(|a| a.s() == puuid));
        let mut traded = false;
        if let Some(death) = death {
            traded = list.iter().any(|k| {
                k.at("victim") == death.at("killer") && same_team(k.at("killer").s()) && t(k) >= t(death) && t(k) - t(death) <= TRADE_WINDOW_MS
            });
        }
        if !mine.is_empty() || assisted || death.is_none() || traded {
            kast += 1.0;
        }

        // Manche parfaite : gagnée sans perdre un seul coéquipier.
        let won = team_mode && winner_of.get(round).map(|w| *w == my_team_id).unwrap_or(my_team_id.is_null());
        if won && !list.iter().any(|k| same_team(k.at("victim").s())) {
            flawless += 1.0;
        }

        // Clutch : dernier en vie de ton équipe face à au moins un adversaire, manche gagnée et toi encore debout.
        if won && death.is_none() {
            let mut alive: HashSet<&str> = roster.iter().map(|p| p.at("subject").s()).collect();
            for k in list.iter() {
                alive.remove(k.at("victim").s());
                let allies: Vec<&&Value> = roster.iter().filter(|p| p.at("teamId") == my_team_id && alive.contains(p.at("subject").s())).collect();
                let enemies = roster.iter().filter(|p| p.at("teamId") != my_team_id && alive.contains(p.at("subject").s())).count();
                if allies.len() == 1 && allies[0].at("subject").s() == puuid && enemies > 0 {
                    clutches.push(json!(enemies));
                    break;
                }
            }
        }
    }
    // Place dans la partie au score de combat, comme le tableau des scores du jeu (tri stable).
    let mut ranking = roster.clone();
    ranking.sort_by(|a, b| b.at("stats").at("score").n().partial_cmp(&a.at("stats").at("score").n()).unwrap_or(std::cmp::Ordering::Equal));
    let place = ranking.iter().position(|p| p.at("subject").s() == puuid).map(|i| i + 1).unwrap_or(0);
    let team_best = ranking.iter().find(|p| p.at("teamId") == my_team_id);
    let mvp = if place == 1 {
        json!("match")
    } else if team_mode && team_best.map(|p| p.at("subject").s() == puuid).unwrap_or(false) {
        json!("team")
    } else {
        Value::Null
    };
    // Manches sans aucune élimination (rare) : comptées comme survie.
    let st = me.at("stats");
    let rounds_played = if st.at("roundsPlayed").truthy() {
        st.at("roundsPlayed").n()
    } else if !rounds.is_empty() {
        rounds.len() as f64
    } else {
        1.0
    };
    kast += (rounds_played - kills_by_round.len() as f64).max(0.0);

    let mut result = "loss";
    if my_team.map(|t| t.at("won").truthy()).unwrap_or(false) {
        result = "win";
    } else if let (Some(m), Some(o)) = (my_team, other) {
        if !o.at("won").truthy() && m.at("roundsWon") == o.at("roundsWon") {
            result = "draw";
        }
    }
    let mi = d.at("matchInfo");
    let or0 = |v: &Value| if v.truthy() { v.clone() } else { json!(0) };
    json!({
        "v": num(RECORD_VERSION),
        "id": mi.at("matchId"),
        "queue": mi.at("queueID").or(mi.at("queueId")).or(&json!("")),
        "seasonId": mi.at("seasonId").or(&NULL),
        "mapId": a.map(mi.at("mapId")).map(|m| m.at("uuid").clone()).filter(|v| v.truthy()).unwrap_or(Value::Null),
        "agentId": if me.at("characterId").truthy() { me.at("characterId").lower() } else { String::new() },
        "startedAt": or0(mi.at("gameStartMillis")),
        "result": result,
        "score": match (my_team, other) { (Some(m), Some(o)) => json!([m.at("roundsWon"), o.at("roundsWon")]), _ => Value::Null },
        "rounds": num(rounds_played),
        "kills": or0(st.at("kills")),
        "deaths": or0(st.at("deaths")),
        "assists": or0(st.at("assists")),
        "combat": or0(st.at("score")),
        "lengthMs": or0(mi.at("gameLengthMillis")),
        "damage": num(damage), "received": num(received), "head": num(head), "body": num(body), "leg": num(leg),
        "fb": num(fb), "fd": num(fd), "kast": num(kast), "k3": num(k3), "k4": num(k4), "k5": num(k5), "flawless": num(flawless), "clutches": clutches,
        "place": place, "players": roster.len(), "mvp": mvp,
        "weapons": weapons.into_iter().map(|(k, v)| (k, num(v))).collect::<serde_json::Map<_, _>>(),
        "tier": or0(me.at("competitiveTier")),
    })
}

pub struct Stats {
    file: PathBuf,
    cache: RefCell<Value>,
    syncing: RefCell<Option<SharedFut<()>>>,
    // Matchs téléchargés mais sans résumé possible pour ce compte (suivis en observateur), le temps de
    // cette session : sans cela ils seraient redemandés à chaque synchronisation.
    skipped: RefCell<HashSet<String>>,
    pub state: RefCell<Value>,
    ranks_cache: RefCell<Option<(String, f64, Value)>>,
    ranks_load: RefCell<Option<SharedFut<Value>>>,
}

impl Stats {
    pub fn new(dir: &Path) -> Self {
        let file = dir.join("match-stats-cache.json");
        let mut cache = json!({ "matches": {}, "rr": {}, "complete": {} });
        if let Some(saved) = read_json_or_set_aside(&file).filter(|v| v.is_object()) {
            // Ancien format (v1.1.0) : un objet plat { "puuid:matchId": record }.
            if saved.at("matches").truthy() {
                cache = merge(&json!({ "rr": {}, "complete": {} }), &saved);
            } else {
                cache["matches"] = saved;
            }
        }
        Stats {
            file,
            cache: RefCell::new(cache),
            syncing: RefCell::new(None),
            skipped: RefCell::new(HashSet::new()),
            state: RefCell::new(json!({ "running": false, "done": 0, "total": 0, "waitUntil": null, "lastSync": null })),
            ranks_cache: RefCell::new(None),
            ranks_load: RefCell::new(None),
        }
    }

    /// Résumé gardé sur disque pour « puuid:matchId ».
    pub fn cached_match(&self, key: &str) -> Option<Value> {
        self.cache.borrow().at("matches").at(key).as_object().map(|m| Value::Object(m.clone()))
    }

    fn save(&self) {
        let mut cache = self.cache.borrow_mut();
        if let Some(matches) = cache.get_mut("matches").and_then(|m| m.as_object_mut()) {
            if matches.len() > MAX_MATCHES {
                let mut keys: Vec<(String, f64)> = matches.iter().map(|(k, r)| (k.clone(), r.at("startedAt").n())).collect();
                keys.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
                let extra = keys.len() - MAX_MATCHES;
                for (k, _) in keys.into_iter().take(extra) {
                    matches.remove(&k);
                }
            }
        }
        let _ = write_json_atomic(&self.file, &cache, false); // cache facultatif
    }

    fn has_match(&self, puuid: &str, id: &str) -> bool {
        let k = format!("{puuid}:{id}");
        if self.skipped.borrow().contains(&k) {
            return true;
        }
        self.cache.borrow().at("matches").at(&k).at("v").n() == RECORD_VERSION
    }
}

impl Ctx {
    fn stats_state(&self, patch: Value) {
        let s = merge(&self.st.state.borrow(), &patch);
        *self.st.state.borrow_mut() = s.clone();
        self.emit("stats-sync", s);
    }

    /// Lance une synchronisation (une seule à la fois).
    pub fn stats_sync(self: &Rc<Self>) {
        if !self.client.connected() || self.st.syncing.borrow().is_some() {
            return;
        }
        let me = self.clone();
        let f = spawn_shared(async move {
            if let Err(e) = me.do_stats_sync().await {
                me.stats_state(json!({ "error": e.msg }));
            }
            *me.st.syncing.borrow_mut() = None;
            me.stats_state(json!({ "running": false, "waitUntil": null, "lastSync": num(now_ms()) }));
        });
        // La tâche ne démarre qu'au prochain point d'attente : elle est retenue avant de pouvoir se terminer.
        *self.st.syncing.borrow_mut() = Some(f);
    }

    async fn do_stats_sync(self: &Rc<Self>) -> Res<()> {
        let puuid = self.client.puuid_s();
        let complete = self.st.cache.borrow().at("complete").at(&puuid).truthy();
        self.stats_state(json!({ "running": true, "done": 0, "total": 0, "waitUntil": null, "error": null }));

        // 1) Identifiants des matchs. Une fois l'historique complet en cache, on s'arrête à la première page déjà connue.
        let mut todo: Vec<String> = vec![];
        let mut reached_end = false;
        for page in 0..MAX_PAGES {
            let h = self.client.get_match_history(page * PAGE, (page + 1) * PAGE, None, None, true).await?;
            let list: Vec<String> = h.at("History").arr().iter().map(|m| m.at("MatchID").js_string()).collect();
            let fresh: Vec<String> = list.iter().filter(|id| !self.st.has_match(&puuid, id)).cloned().collect();
            let no_fresh = fresh.is_empty();
            todo.extend(fresh);
            if (list.len() as u32) < PAGE {
                reached_end = true;
                break;
            }
            if complete && no_fresh {
                break;
            }
        }

        // 2) Historique RR (léger : quelques requêtes), fusionné avec ce qui est déjà connu.
        self.sync_rr(&puuid).await;

        // 3) Téléchargement des matchs manquants, sauvegardés au fur et à mesure.
        self.stats_state(json!({ "total": todo.len() }));
        let weak = Rc::downgrade(self);
        *self.client.on_rate_limit.borrow_mut() = Some(Box::new(move |bucket: &str, until: f64| {
            if bucket == "/match-details" {
                if let Some(me) = weak.upgrade() {
                    me.stats_state(json!({ "waitUntil": num(until) }));
                }
            }
        }));
        let queue = Rc::new(RefCell::new(todo.iter().cloned().collect::<VecDeque<_>>()));
        let done = Rc::new(RefCell::new(0usize));
        let unsaved = Rc::new(RefCell::new(0usize));
        let workers = (0..WORKERS).map(|_| {
            let (me, queue, done, unsaved, puuid) = (self.clone(), queue.clone(), done.clone(), unsaved.clone(), puuid.clone());
            async move {
                loop {
                    if me.client.puuid_s() != puuid {
                        break;
                    }
                    let Some(id) = queue.borrow_mut().pop_front() else { break };
                    // Match ignoré en cas d'erreur, retenté à la prochaine synchro.
                    if let Ok(d) = me.match_details(&id, true, true).await {
                        let r = if d.truthy() { record(&me.assets.data(), &d, &puuid) } else { Value::Null };
                        if r.truthy() {
                            me.st.cache.borrow_mut()["matches"][format!("{puuid}:{id}")] = r;
                            let n = {
                                let mut u = unsaved.borrow_mut();
                                *u += 1;
                                *u
                            };
                            if n >= 10 {
                                me.st.save();
                                *unsaved.borrow_mut() = 0;
                            }
                        } else if d.truthy() {
                            me.st.skipped.borrow_mut().insert(format!("{puuid}:{id}"));
                        }
                    }
                    let n = {
                        let mut d = done.borrow_mut();
                        *d += 1;
                        *d
                    };
                    me.stats_state(json!({ "done": n, "waitUntil": opt(me.client.rate_limited_until("/match-details").map(num)) }));
                }
            }
        });
        futures_util::future::join_all(workers).await;
        *self.client.on_rate_limit.borrow_mut() = None;
        if self.client.puuid_s() == puuid && (reached_end || complete) && todo.iter().all(|id| self.st.has_match(&puuid, id)) {
            self.st.cache.borrow_mut()["complete"][puuid.as_str()] = json!(true);
        }
        self.st.save();
        Ok(())
    }

    async fn sync_rr(self: &Rc<Self>, puuid: &str) {
        let mut known: indexmap::IndexMap<String, Value> =
            self.st.cache.borrow().at("rr").at(puuid).arr().iter().map(|u| (u.at("id").js_string(), u.clone())).collect();
        let a = self.assets.data();
        for page in 0..MAX_PAGES {
            let res = self.client.get_competitive_updates(page * PAGE, (page + 1) * PAGE, None, true).await.unwrap_or(Value::Null);
            let list = res.at("Matches").arr();
            let mut fresh = 0;
            for m in list {
                let id = m.at("MatchID").js_string();
                if !known.contains_key(&id) {
                    fresh += 1;
                }
                known.insert(
                    id,
                    json!({
                        "id": m.at("MatchID"),
                        "at": m.at("MatchStartTime"),
                        "seasonId": m.at("SeasonID"),
                        "mapId": a.map(m.at("MapID")).map(|x| x.at("uuid").clone()).filter(|v| v.truthy()).unwrap_or(Value::Null),
                        "tierBefore": m.at("TierBeforeUpdate"),
                        "tier": m.at("TierAfterUpdate"),
                        "rr": m.at("RankedRatingAfterUpdate"),
                        "earned": m.at("RankedRatingEarned"),
                    }),
                );
            }
            if (list.len() as u32) < PAGE || fresh == 0 {
                break;
            }
        }
        let mut list: Vec<Value> = known.into_values().collect();
        list.sort_by(|a, b| a.at("at").n().partial_cmp(&b.at("at").n()).unwrap_or(std::cmp::Ordering::Equal));
        self.st.cache.borrow_mut()["rr"][puuid] = Value::Array(list);
    }

    /// Rang par acte, à partir du MMR (un seul appel).
    async fn act_ranks(self: &Rc<Self>, puuid: &str) -> Value {
        let known = self.st.ranks_cache.borrow().clone().filter(|k| k.0 == puuid);
        if let Some(k) = &known {
            if now_ms() - k.1 < 60000.0 {
                return k.2.clone();
            }
        }
        let existing = self.st.ranks_load.borrow().clone();
        let load = match existing {
            Some(l) => l,
            None => {
                let me = self.clone();
                let (id, fallback) = (puuid.to_string(), known.as_ref().map(|k| k.2.clone()));
                let l = spawn_shared(async move {
                    let mmr = me.client.get_mmr(&id).await.ok().filter(|m| m.truthy());
                    let mut out = serde_json::Map::new();
                    if let Some(seasons) = mmr.as_ref().and_then(|m| m.at("QueueSkills").at("competitive").at("SeasonalInfoBySeasonID").as_object()) {
                        for (sid, s) in seasons {
                            let mut peak = s.at("CompetitiveTier").n();
                            if let Some(w) = s.at("WinsByTier").as_object() {
                                for t in w.keys() {
                                    if let Ok(x) = t.parse::<f64>() {
                                        peak = peak.max(x);
                                    }
                                }
                            }
                            out.insert(
                                sid.clone(),
                                json!({ "tier": num(s.at("CompetitiveTier").n()), "rr": num(s.at("RankedRating").n()), "wins": num(s.at("NumberOfWins").n()), "games": num(s.at("NumberOfGames").n()), "peak": num(peak) }),
                            );
                        }
                    }
                    let out = Value::Object(out);
                    *me.st.ranks_load.borrow_mut() = None;
                    if mmr.is_some() {
                        *me.st.ranks_cache.borrow_mut() = Some((id, now_ms(), out.clone()));
                        out
                    } else {
                        fallback.unwrap_or(out)
                    }
                });
                *self.st.ranks_load.borrow_mut() = Some(l.clone());
                l
            }
        };
        match known {
            Some(k) => {
                tokio::select! {
                    v = load => v,
                    _ = sleep(PAGE_WAIT_MS) => k.2,
                }
            }
            None => load.await,
        }
    }

    /// Tout ce que la page Stats affiche, lu depuis le cache (instantané).
    pub async fn stats_data(self: &Rc<Self>) -> Res<Value> {
        let puuid = self.client.puuid_s();
        let prefix = format!("{puuid}:");
        let mut records: Vec<Value> = self
            .st
            .cache
            .borrow()
            .at("matches")
            .as_object()
            .map(|m| m.iter().filter(|(k, r)| k.starts_with(&prefix) && r.at("v").n() >= MIN_RECORD_VERSION).map(|(_, r)| r.clone()).collect())
            .unwrap_or_default();
        records.sort_by(|a, b| b.at("startedAt").n().partial_cmp(&a.at("startedAt").n()).unwrap_or(std::cmp::Ordering::Equal));
        let (act_ranks, rank) = tokio::join!(self.act_ranks(&puuid), self.rank_soon(&puuid));
        let rr = self.st.cache.borrow().at("rr").at(&puuid).as_array().cloned().unwrap_or_default();
        Ok(json!({ "records": records, "rr": rr, "actRanks": act_ranks, "rank": rank, "sync": self.st.state.borrow().clone() }))
    }
}
