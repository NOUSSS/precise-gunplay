// Historique : résumés des derniers matchs affichés, gardés sur disque (history-cache.json). Un match terminé
// ne change plus : au lancement suivant, la page s'affiche tout de suite et seules les nouvelles parties sont
// téléchargées.
use crate::util::*;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const VERSION: i64 = 1; // à incrémenter quand la forme d'un résumé change

pub struct HistoryStore {
    file: PathBuf,
    data: Value,
}

impl HistoryStore {
    pub fn new(dir: &Path) -> Self {
        let file = dir.join("history-cache.json");
        let data = read_json(&file).filter(|v| v.at("v").as_i64() == Some(VERSION)).unwrap_or_else(|| json!({ "v": VERSION, "matches": {}, "lists": {} }));
        HistoryStore { file, data }
    }

    pub fn get(&self, puuid: &str, id: &str) -> Option<Value> {
        self.data.at("matches").at(&format!("{puuid}:{id}")).as_object().map(|m| Value::Object(m.clone()))
    }

    /// Dernière liste affichée pour ce mode ('' : tous), None si elle n'a jamais été chargée.
    pub fn list(&self, puuid: &str, queue: Option<&str>) -> Option<Vec<Value>> {
        let ids = self.data.at("lists").at(puuid).at(queue.unwrap_or("")).as_array()?;
        ids.iter().map(|id| self.get(puuid, id.s())).collect()
    }

    /// Retient la liste d'un mode. Seuls les résumés d'une liste du compte restent sur disque.
    pub fn put(&mut self, puuid: &str, queue: Option<&str>, summaries: &[Value]) {
        let q = queue.unwrap_or("").to_string();
        let ids: Vec<Value> = summaries.iter().map(|s| s.at("id").clone()).collect();
        let root = self.data.as_object_mut().unwrap();
        let lists = root.entry("lists").or_insert_with(|| json!({})).as_object_mut().unwrap();
        let mine = lists.entry(puuid.to_string()).or_insert_with(|| json!({}));
        if !mine.is_object() {
            *mine = json!({});
        }
        let mine = mine.as_object_mut().unwrap();
        let mut changed = mine.get(&q).map(|old| old.js_string()) != Some(Value::Array(ids.clone()).js_string());
        mine.insert(q, Value::Array(ids));
        let kept: HashSet<String> = mine.values().flat_map(|l| l.arr().iter().map(|id| format!("{puuid}:{}", id.js_string())).collect::<Vec<_>>()).collect();
        let matches = root.entry("matches").or_insert_with(|| json!({})).as_object_mut().unwrap();
        for s in summaries {
            let k = format!("{puuid}:{}", s.at("id").js_string());
            if matches.get(&k) == Some(s) {
                continue;
            }
            matches.insert(k, s.clone());
            changed = true;
        }
        let prefix = format!("{puuid}:");
        let stale: Vec<String> = matches.keys().filter(|k| k.starts_with(&prefix) && !kept.contains(*k)).cloned().collect();
        for k in stale {
            matches.remove(&k);
            changed = true;
        }
        if changed {
            let _ = write_json_atomic(&self.file, &self.data, false); // cache facultatif
        }
    }
}

#[allow(dead_code)]
fn _unused(_: Map<String, Value>) {}
