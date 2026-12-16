// Suite du passage depuis la version Electron (jusqu'à la 1.22). L'installeur a remplacé l'app ; réglages, stats et
// caches sont déjà au même endroit. Restent l'état de l'interface gardé par Chromium (onglets vus, messages lus,
// affichages choisis) et les fichiers qu'Electron laisse derrière lui.
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const ELECTRON_UNINSTALL: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\376abf0b-da84-58ca-85ea-051e8c456408";
const UI_KEYS: [&str; 4] = ["pg-new-pages-seen", "pg-chat-seen", "pg-scoreboard-view", "pg-friends-offline-folded"];

/// Ce que Chromium et electron-updater déposent dans le dossier de l'app. La version Tauri n'en utilise rien :
/// WebView2 a son propre dossier.
const LEFTOVERS: &[&str] = &[
    "Local Storage", "Session Storage", "IndexedDB", "WebStorage", "blob_storage", "Network", "Shared Dictionary",
    "SharedStorage", "SharedStorage-wal", "Cache", "Code Cache", "GPUCache", "GPUPersistentCache", "GrShaderCache",
    "ShaderCache", "DawnCache", "DawnGraphiteCache", "DawnWebGPUCache", "Extension State", "Crashpad", "Dictionaries",
    "Service Worker", "databases", "VideoDecodeStats", "Partitions", "DIPS", "DIPS-wal", "DIPS-journal",
    "declarative_performance_observer.db", "declarative_performance_observer.db-journal", "Local State", "Preferences",
    "DevToolsActivePort", "lockfile", "Cookies", "Cookies-journal", "TransportSecurity", "Trust Tokens",
    "Trust Tokens-journal", ".updaterId", "update-attempt.json", "stretch-display.ps1",
];

fn electron_installed() -> bool {
    crate::win::reg_key_exists(false, ELECTRON_UNINSTALL) || crate::win::reg_key_exists(true, ELECTRON_UNINSTALL)
}

/// Cache des mises à jour d'Electron (%LOCALAPPDATA%\precise-gunplay-updater) : installeurs de 80 Mo et plus.
fn electron_update_cache() -> Option<PathBuf> {
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    base.is_absolute().then(|| base.join("precise-gunplay-updater"))
}

/// Script injecté avant la page : l'état de l'interface d'Electron, repris là où la version Tauri n'en a pas encore.
pub fn ui_state_script(data: &Path) -> Option<String> {
    let dir = data.join("Local Storage").join("leveldb");
    if !dir.is_dir() || electron_installed() {
        return None;
    }
    let mut logs: Vec<PathBuf> = std::fs::read_dir(&dir).ok()?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "log")).collect();
    logs.sort();
    let mut found = BTreeMap::new();
    for p in logs {
        if let Ok(bytes) = std::fs::read(&p) {
            read_log(&bytes, &mut found);
        }
    }
    let values: Map<String, Value> = found.into_iter().filter_map(|(k, v)| v.map(|v| (k, Value::String(v)))).collect();
    if values.is_empty() {
        return None;
    }
    Some(format!(
        "(() => {{ try {{ const d = {}; for (const k in d) if (localStorage.getItem(k) === null) localStorage.setItem(k, d[k]); }} catch {{}} }})();",
        Value::Object(values)
    ))
}

/// Retire les restes d'Electron, une fois l'app lancée depuis un moment : l'installeur qui l'a relancée tourne encore
/// depuis le cache des mises à jour, et la page doit avoir repris l'état de l'interface.
pub fn cleanup_later(data: PathBuf) {
    let cache = electron_update_cache();
    let pending = data.is_absolute() && (LEFTOVERS.iter().any(|n| data.join(n).exists()) || cache.as_ref().is_some_and(|c| c.exists()));
    if !pending || electron_installed() {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(30));
        if electron_installed() {
            return;
        }
        for name in LEFTOVERS {
            let p = data.join(name);
            match std::fs::symlink_metadata(&p) {
                Ok(m) if m.is_dir() => drop(std::fs::remove_dir_all(&p)),
                Ok(_) => drop(std::fs::remove_file(&p)),
                Err(_) => {}
            }
        }
        if let Some(c) = cache {
            let _ = std::fs::remove_dir_all(c);
        }
    });
}

/// Journal LevelDB du stockage local de Chromium : chaque écriture y est ajoutée à la suite (blocs de 32 Kio,
/// enregistrements parfois coupés en morceaux) ; la dernière valeur d'une clé l'emporte, `None` si elle a été effacée.
fn read_log(bytes: &[u8], out: &mut BTreeMap<String, Option<String>>) {
    const BLOCK: usize = 32768;
    let mut record = Vec::new();
    let mut pos = 0;
    while pos + 7 <= bytes.len() {
        let left = BLOCK - pos % BLOCK;
        if left < 7 {
            pos += left;
            continue;
        }
        let len = u16::from_le_bytes([bytes[pos + 4], bytes[pos + 5]]) as usize;
        let kind = bytes[pos + 6];
        let (start, end) = (pos + 7, pos + 7 + len);
        if kind == 0 || end > bytes.len() || len > left - 7 {
            // Fin du journal (zone préallouée) ou enregistrement tronqué : le reste du bloc est ignoré.
            pos += left;
            continue;
        }
        let data = &bytes[start..end];
        match kind {
            1 => read_batch(data, out),
            2 => record = data.to_vec(),
            3 => record.extend_from_slice(data),
            4 => {
                record.extend_from_slice(data);
                read_batch(&record, out);
                record.clear();
            }
            _ => {}
        }
        pos = end;
    }
}

/// Lot d'écritures : numéro de séquence (8 octets), nombre d'entrées (4), puis pour chacune le type (1 écriture,
/// 0 suppression), la clé et la valeur, précédées de leur longueur.
fn read_batch(b: &[u8], out: &mut BTreeMap<String, Option<String>>) {
    if b.len() < 12 {
        return;
    }
    let count = u32::from_le_bytes([b[8], b[9], b[10], b[11]]);
    let mut p = 12;
    for _ in 0..count {
        let Some(&tag) = b.get(p) else { return };
        p += 1;
        let Some(key) = slice(b, &mut p) else { return };
        let value = if tag == 1 {
            match slice(b, &mut p) {
                Some(v) => Some(v),
                None => return,
            }
        } else {
            None
        };
        if let Some(name) = ui_key(key) {
            out.insert(name, value.and_then(text));
        }
    }
}

fn varint(b: &[u8], p: &mut usize) -> Option<usize> {
    let mut n = 0usize;
    for shift in (0..35).step_by(7) {
        let byte = *b.get(*p)?;
        *p += 1;
        n |= ((byte & 0x7f) as usize) << shift;
        if byte & 0x80 == 0 {
            return Some(n);
        }
    }
    None
}

fn slice<'a>(b: &'a [u8], p: &mut usize) -> Option<&'a [u8]> {
    let n = varint(b, p)?;
    let s = b.get(*p..p.checked_add(n)?)?;
    *p += n;
    Some(s)
}

/// Clé « _<origine>\0<texte> » : celles de l'interface seulement.
fn ui_key(key: &[u8]) -> Option<String> {
    let rest = key.strip_prefix(b"_")?;
    let sep = rest.iter().position(|&c| c == 0)?;
    let name = text(&rest[sep + 1..])?;
    UI_KEYS.contains(&name.as_str()).then_some(name)
}

/// Texte de Chromium : un octet de format (1 Latin-1, 0 UTF-16 petit-boutiste) puis le contenu.
fn text(b: &[u8]) -> Option<String> {
    match b.split_first()? {
        (1, s) => Some(s.iter().map(|&c| c as char).collect()),
        (0, s) if s.len() % 2 == 0 => String::from_utf16(&s.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()).ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(key: &str, value: &str) -> Vec<u8> {
        let k = [b"_file://\x00\x01".as_slice(), key.as_bytes()].concat();
        let v = [b"\x01".as_slice(), value.as_bytes()].concat();
        [vec![1, k.len() as u8], k, vec![v.len() as u8], v].concat()
    }

    fn record(kind: u8, data: &[u8]) -> Vec<u8> {
        [vec![0, 0, 0, 0], (data.len() as u16).to_le_bytes().to_vec(), vec![kind], data.to_vec()].concat()
    }

    fn batch(entries: &[Vec<u8>]) -> Vec<u8> {
        [vec![0; 8], (entries.len() as u32).to_le_bytes().to_vec(), entries.concat()].concat()
    }

    #[test]
    fn journal() {
        let first = batch(&[put("pg-chat-seen", "{\"a\":[\"1\"]}"), put("autre", "x")]);
        let second = batch(&[put("pg-chat-seen", "{\"a\":[\"2\"]}"), put("pg-scoreboard-view", "all")]);
        let (head, tail) = second.split_at(10);
        let log = [record(1, &first), record(2, head), record(4, tail)].concat();
        let mut out = BTreeMap::new();
        read_log(&log, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out["pg-chat-seen"].as_deref(), Some("{\"a\":[\"2\"]}"));
        assert_eq!(out["pg-scoreboard-view"].as_deref(), Some("all"));
    }

    /// Journal réel d'Electron, donné par PG_LEVELDB_LOG.
    #[test]
    #[ignore]
    fn journal_reel() {
        let bytes = std::fs::read(std::env::var("PG_LEVELDB_LOG").unwrap()).unwrap();
        let mut out = BTreeMap::new();
        read_log(&bytes, &mut out);
        for (k, v) in &out {
            println!("{k} : {} caractères", v.as_ref().map_or(0, |v| v.chars().count()));
        }
    }
}
