// Réglages de l'app (settings.json, même fichier et même forme que la version Electron).
use crate::util::*;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::path::PathBuf;

fn defaults() -> Value {
    json!({
        "regionOverride": "",
        "px0": false, // liste de souhaits liée à PX-0 (le jeton du Riot Client lui est alors transmis)
        "overlay": true, // overlay en jeu : stats des alliés en sélection d'agent, joueurs de la partie sur Tab
        "stretch": {
            "enabled": false,
            "width": 0, // résolution étirée (0 = pas encore choisie)
            "height": 0,
            "monitors": true, // désactiver les écrans dans le Gestionnaire de périphériques pendant le jeu
            "gameConfig": true, // régler VALORANT (plein écran fenêtré, Remplir) et verrouiller ses fichiers
            "hotkeys": { "toggle": "Control+F8", "native": "Control+F9" },
            "native": null, // { w, h, hz } relevée automatiquement
        },
    })
}

// Régions proposées par l'interface ('' : automatique). Mêmes clés que SHARD_BY_REGION (riot.rs).
const REGIONS: [&str; 8] = ["", "na", "latam", "br", "eu", "ap", "kr", "pbe"];

fn is_bool(v: &Value) -> bool {
    v.is_boolean()
}
fn is_size(v: &Value) -> bool {
    v.as_i64().map(|n| (320..=16384).contains(&n)).unwrap_or(false) && v.as_f64().map(|f| f.fract() == 0.0).unwrap_or(false)
}
// Chaîne sans espace ni saut de ligne.
fn is_token(v: &Value, max: usize) -> bool {
    v.as_str().map(|s| !s.is_empty() && s.encode_utf16().count() <= max && !s.chars().any(char::is_whitespace)).unwrap_or(false)
}
fn is_optional_token(v: &Value, max: usize) -> bool {
    v.is_null() || v.as_str() == Some("") || is_token(v, max)
}
fn only_keys(v: &Value, rule: impl Fn(&str, &Value) -> Option<bool>) -> bool {
    match v.as_object() {
        Some(m) => m.iter().all(|(k, x)| rule(k, x) == Some(true)),
        None => false,
    }
}

fn screen_ok(v: &Value) -> bool {
    v.is_null()
        || only_keys(v, |k, x| match k {
            "id" => Some(is_optional_token(x, 300)),
            "gdi" => Some(is_optional_token(x, 64)),
            "name" => Some(x.is_null() || x.as_str().map(|s| s.encode_utf16().count() <= 200).unwrap_or(false)),
            _ => None,
        })
}

fn hotkeys_ok(v: &Value) -> bool {
    let Some(m) = v.as_object() else { return false };
    let mut keys: Vec<&str> = m.keys().map(|k| k.as_str()).collect();
    keys.sort();
    keys == ["native", "toggle"] && is_token(v.at("toggle"), 40) && is_token(v.at("native"), 40)
}

// Clés de « stretch » que l'interface peut modifier. « native » et « gameConfig » appartiennent au backend.
fn stretch_ok(v: &Value) -> bool {
    only_keys(v, |k, x| match k {
        "enabled" | "monitors" => Some(is_bool(x)),
        "width" | "height" => Some(is_size(x)),
        "hotkeys" => Some(hotkeys_ok(x)),
        "screen" => Some(screen_ok(x)),
        _ => None,
    })
}

/// Patch venu de l'interface : seules les clés connues, avec le bon type. Tout le reste est refusé.
pub fn sanitize_patch(patch: &Value) -> Res<Value> {
    let ok = only_keys(patch, |k, x| match k {
        "regionOverride" => Some(x.as_str().map(|s| REGIONS.contains(&s)).unwrap_or(false)),
        "px0" | "openAtLogin" | "overlay" => Some(is_bool(x)),
        "stretch" => Some(stretch_ok(x)),
        _ => None,
    });
    if !ok {
        return Err(Error::code("INVALID_SETTING", "Réglage invalide."));
    }
    Ok(patch.clone())
}

pub struct Settings {
    file: PathBuf,
    value: RefCell<Value>,
}

impl Settings {
    pub fn new(dir: &std::path::Path) -> Self {
        let file = dir.join("settings.json");
        let mut value = defaults();
        if let Some(Value::Object(mut saved)) = read_json_or_set_aside(&file) {
            // Réglages de l'agent auto, retiré : on les oublie au prochain enregistrement.
            saved.remove("autolock");
            saved.remove("notifications");
            let stretch = merge(defaults().at("stretch"), saved.get("stretch").unwrap_or(&NULL));
            let mut v = merge(&value, &Value::Object(saved));
            v["stretch"] = stretch;
            value = v;
        }
        Settings { file, value: RefCell::new(value) }
    }

    pub fn get(&self) -> Value {
        self.value.borrow().clone()
    }

    pub fn stretch(&self) -> Value {
        self.value.borrow().at("stretch").clone()
    }

    pub fn region_override(&self) -> String {
        self.value.borrow().at("regionOverride").s().to_string()
    }

    pub fn px0(&self) -> bool {
        self.value.borrow().at("px0").truthy()
    }

    pub fn overlay(&self) -> bool {
        self.value.borrow().at("overlay").as_bool().unwrap_or(true)
    }

    pub fn update(&self, patch: &Value) -> Value {
        let next = {
            let cur = self.value.borrow();
            let stretch = merge(cur.at("stretch"), patch.at("stretch"));
            let mut v = merge(&cur, patch);
            v["stretch"] = stretch;
            v
        };
        *self.value.borrow_mut() = next.clone();
        let _ = write_json_atomic(&self.file, &next, true);
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch() {
        assert!(sanitize_patch(&json!({ "px0": true })).is_ok());
        assert!(sanitize_patch(&json!({ "overlay": false })).is_ok());
        assert!(sanitize_patch(&json!({ "overlay": 1 })).is_err());
        assert!(sanitize_patch(&json!({ "regionOverride": "eu" })).is_ok());
        assert!(sanitize_patch(&json!({ "regionOverride": "evil.example" })).is_err());
        assert!(sanitize_patch(&json!({ "stretch": { "native": { "w": 1 } } })).is_err());
        assert!(sanitize_patch(&json!({ "stretch": { "width": 1440, "height": 1080, "enabled": true } })).is_ok());
        assert!(sanitize_patch(&json!({ "stretch": { "hotkeys": { "toggle": "Control+F8", "native": "Control F9" } } })).is_err());
        assert!(sanitize_patch(&json!({ "stretch": { "screen": { "id": "DISPLAY\\AUS", "gdi": "\\\\.\\DISPLAY1", "name": "x" } } })).is_ok());
        assert!(sanitize_patch(&json!([])).is_err());
    }
}
