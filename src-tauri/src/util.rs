// Outils communs : erreurs renvoyées à l'interface, lecture des réponses JSON à la manière de JavaScript
// (champ absent = null, « || », « ?? »), dates et fichiers JSON.
use serde_json::{Map, Value};
use std::cmp::Ordering;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------- Erreurs
#[derive(Debug, Clone)]
pub struct Error {
    pub msg: String,
    pub code: Option<String>,
    /// Statut HTTP d'une réponse en erreur (API locale) ; absent : pas de réponse du tout.
    pub status: Option<u16>,
}

pub type Res<T> = Result<T, Error>;

impl Error {
    pub fn new(msg: impl Into<String>) -> Self {
        Error { msg: msg.into(), code: None, status: None }
    }
    pub fn code(code: &str, msg: impl Into<String>) -> Self {
        Error { msg: msg.into(), code: Some(code.to_string()), status: None }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl From<String> for Error {
    fn from(s: String) -> Self {
        Error::new(s)
    }
}
impl From<&str> for Error {
    fn from(s: &str) -> Self {
        Error::new(s)
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::new(e.to_string())
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::new(e.to_string())
    }
}
impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        // Mêmes messages que fetch() dans la version Electron (affichés tels quels par les pages).
        if e.is_timeout() {
            Error::new("The operation was aborted due to timeout")
        } else if e.is_decode() || e.is_body() {
            Error::new(e.to_string())
        } else {
            Error::new("fetch failed")
        }
    }
}

pub fn err<T>(msg: impl Into<String>) -> Res<T> {
    Err(Error::new(msg))
}

// ---------------------------------------------------------------- JSON façon JavaScript
pub static NULL: Value = Value::Null;

pub trait Js {
    /// `v.key` : null si absent ou si `v` n'est pas un objet.
    fn at(&self, key: &str) -> &Value;
    /// `v[i]`
    fn idx(&self, i: usize) -> &Value;
    /// Chaîne, sinon None.
    fn str_opt(&self) -> Option<&str>;
    /// Chaîne, sinon "".
    fn s(&self) -> &str;
    /// Nombre, sinon None.
    fn f(&self) -> Option<f64>;
    /// Nombre, sinon 0 (`x || 0`).
    fn n(&self) -> f64;
    fn truthy(&self) -> bool;
    /// Tableau, sinon vide (`x || []`).
    fn arr(&self) -> &[Value];
    /// `a || b`
    fn or<'a>(&'a self, other: &'a Value) -> &'a Value;
    /// `a ?? b`
    fn nn<'a>(&'a self, other: &'a Value) -> &'a Value;
    /// `String(v)`
    fn js_string(&self) -> String;
    /// `String(v).toLowerCase()`
    fn lower(&self) -> String {
        self.js_string().to_lowercase()
    }
}

impl Js for Value {
    fn at(&self, key: &str) -> &Value {
        match self {
            Value::Object(m) => m.get(key).unwrap_or(&NULL),
            _ => &NULL,
        }
    }
    fn idx(&self, i: usize) -> &Value {
        match self {
            Value::Array(a) => a.get(i).unwrap_or(&NULL),
            _ => &NULL,
        }
    }
    fn str_opt(&self) -> Option<&str> {
        self.as_str()
    }
    fn s(&self) -> &str {
        self.as_str().unwrap_or("")
    }
    fn f(&self) -> Option<f64> {
        self.as_f64()
    }
    fn n(&self) -> f64 {
        match self {
            Value::Number(x) => x.as_f64().unwrap_or(0.0),
            _ => 0.0,
        }
    }
    fn truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(x) => x.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(false),
            Value::String(s) => !s.is_empty(),
            _ => true,
        }
    }
    fn arr(&self) -> &[Value] {
        match self {
            Value::Array(a) => a.as_slice(),
            _ => &[],
        }
    }
    fn or<'a>(&'a self, other: &'a Value) -> &'a Value {
        if self.truthy() {
            self
        } else {
            other
        }
    }
    fn nn<'a>(&'a self, other: &'a Value) -> &'a Value {
        if self.is_null() {
            other
        } else {
            self
        }
    }
    fn js_string(&self) -> String {
        match self {
            Value::Null => "null".into(),
            Value::String(s) => s.clone(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => num_string(n.as_f64().unwrap_or(0.0)),
            Value::Array(a) => a.iter().map(|x| if x.is_null() { String::new() } else { x.js_string() }).collect::<Vec<_>>().join(","),
            Value::Object(_) => "[object Object]".into(),
        }
    }
}

/// Nombre JSON : entier quand il l'est (même écriture que JavaScript, comparaisons justes).
pub fn num(f: f64) -> Value {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15 {
        Value::from(f as i64)
    } else if f.is_finite() {
        Value::from(f)
    } else {
        Value::Null
    }
}

pub fn num_string(f: f64) -> String {
    if f.fract() == 0.0 && f.abs() < 1e21 {
        format!("{}", f as i64)
    } else {
        format!("{}", f)
    }
}

/// Valeur JSON d'une option : null si absente.
pub fn opt<T: Into<Value>>(v: Option<T>) -> Value {
    v.map(Into::into).unwrap_or(Value::Null)
}

pub fn obj() -> Map<String, Value> {
    Map::new()
}

/// `{ ...a, ...b }` pour deux objets JSON.
pub fn merge(a: &Value, b: &Value) -> Value {
    let mut out = a.as_object().cloned().unwrap_or_default();
    if let Some(m) = b.as_object() {
        for (k, v) in m {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

/// `encodeURIComponent`
pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => out.push(b as char),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

pub fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    b.iter().enumerate().all(|(i, c)| match i {
        8 | 13 | 18 | 23 => *c == b'-',
        _ => c.is_ascii_hexdigit(),
    })
}

// ---------------------------------------------------------------- Tri à la française
// Équivalent de `a.localeCompare(b, 'fr')` pour des noms : lettres sans accent ni casse d'abord, puis
// les accents, puis la casse (minuscule avant majuscule).
fn fold(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' => 'a',
        'ç' | 'Ç' => 'c',
        'è' | 'é' | 'ê' | 'ë' | 'È' | 'É' | 'Ê' | 'Ë' => 'e',
        'ì' | 'í' | 'î' | 'ï' | 'Ì' | 'Í' | 'Î' | 'Ï' => 'i',
        'ñ' | 'Ñ' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' => 'o',
        'ù' | 'ú' | 'û' | 'ü' | 'Ù' | 'Ú' | 'Û' | 'Ü' => 'u',
        'ý' | 'ÿ' | 'Ý' => 'y',
        'œ' | 'Œ' => 'o',
        'æ' | 'Æ' => 'a',
        _ => c.to_lowercase().next().unwrap_or(c),
    }
}

fn primary_key(c: char) -> (u8, char) {
    let f = fold(c);
    // Ordre ICU : espaces et ponctuation, chiffres, puis lettres.
    let class = if f.is_whitespace() {
        0
    } else if f.is_alphanumeric() {
        if f.is_numeric() {
            2
        } else {
            3
        }
    } else {
        1
    };
    (class, f)
}

pub fn fr_cmp(a: &str, b: &str) -> Ordering {
    let pa: Vec<(u8, char)> = a.chars().map(primary_key).collect();
    let pb: Vec<(u8, char)> = b.chars().map(primary_key).collect();
    match pa.cmp(&pb) {
        Ordering::Equal => {}
        o => return o,
    }
    let accents = |s: &str| s.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect::<String>();
    match accents(a).cmp(&accents(b)) {
        Ordering::Equal => {}
        o => return o,
    }
    // Minuscule avant majuscule.
    b.cmp(a)
}

// ---------------------------------------------------------------- Dates
pub fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_millis() as f64
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// `Date.UTC(y, mois - 1, j, h, min, s, ms)`
pub fn utc_ms(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64, ms: i64) -> f64 {
    ((days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + s) * 1000 + ms) as f64
}

/// `Date.parse` d'une date ISO 8601 (« 2025-01-07T21:00:00Z », « 2025-01-07T21:00:00.000+01:00 »).
pub fn parse_iso(s: &str) -> Option<f64> {
    let b = s.trim();
    let num = |a: usize, l: usize| -> Option<i64> { b.get(a..a + l)?.parse().ok() };
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    if b.len() == 10 {
        return Some(utc_ms(y, mo, d, 0, 0, 0, 0));
    }
    let (h, mi) = (num(11, 2)?, num(14, 2)?);
    let mut i = 16;
    let mut sec = 0;
    let mut ms = 0;
    if b.as_bytes().get(i) == Some(&b':') {
        sec = num(17, 2)?;
        i = 19;
        if b.as_bytes().get(i) == Some(&b'.') {
            let frac: String = b[i + 1..].chars().take_while(|c| c.is_ascii_digit()).collect();
            i += 1 + frac.len();
            let f3: String = format!("{:0<3}", frac).chars().take(3).collect();
            ms = f3.parse().unwrap_or(0);
        }
    }
    let rest = &b[i..];
    let offset_min = if rest.is_empty() || rest.eq_ignore_ascii_case("z") {
        0
    } else {
        let sign = if rest.starts_with('-') { -1 } else { 1 };
        let r = rest.trim_start_matches(['+', '-']).replace(':', "");
        let oh: i64 = r.get(0..2)?.parse().ok()?;
        let om: i64 = r.get(2..4).and_then(|x| x.parse().ok()).unwrap_or(0);
        sign * (oh * 60 + om)
    };
    Some(utc_ms(y, mo, d, h, mi, sec, ms) - (offset_min * 60_000) as f64)
}

/// `new Date().toISOString()`
pub fn iso_now() -> String {
    let ms = now_ms() as i64;
    let (secs, milli) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let days = secs.div_euclid(86400);
    let sod = secs.rem_euclid(86400);
    // Algorithme inverse de days_from_civil.
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z", y, m, d, sod / 3600, sod % 3600 / 60, sod % 60, milli)
}

pub async fn sleep(ms: f64) {
    if ms > 0.0 {
        tokio::time::sleep(Duration::from_millis(ms as u64)).await;
    }
}

// ---------------------------------------------------------------- Fichiers JSON
/// Fichier temporaire puis renommage : un arrêt en cours d'écriture ne laisse pas de fichier tronqué.
pub fn write_json_atomic(file: &Path, value: &Value, pretty: bool) -> Res<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = if pretty { serde_json::to_string_pretty(value)? } else { serde_json::to_string(value)? };
    let tmp = file.with_file_name(format!("{}.tmp", file.file_name().and_then(|n| n.to_str()).unwrap_or("data")));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, file)?;
    Ok(())
}

/// Contenu du fichier, ou None s'il est absent. Illisible (tronqué, modifié à la main) : il est mis de côté
/// sous le nom « <fichier>.illisible » au lieu d'être écrasé par la prochaine sauvegarde, puis None.
pub fn read_json_or_set_aside(file: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(file).ok()?;
    match serde_json::from_str(raw.trim_start_matches('\u{feff}')) {
        Ok(v) => Some(v),
        Err(_) => {
            let aside = file.with_file_name(format!("{}.illisible", file.file_name().and_then(|n| n.to_str()).unwrap_or("data")));
            let _ = std::fs::rename(file, aside);
            None
        }
    }
}

pub fn read_json(file: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(file).ok()?;
    serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(parse_iso("2025-01-07T21:00:00.500Z"), Some(1736283600500.0));
        assert_eq!(parse_iso("2025-01-07T22:00:00+01:00"), Some(1736283600000.0));
        assert_eq!(utc_ms(2025, 1, 7, 21, 0, 0, 0), 1736283600000.0);
    }

    #[test]
    fn tri() {
        assert_eq!(fr_cmp("Écho", "Ecrou"), Ordering::Less);
        assert_eq!(fr_cmp("abc", "Abd"), Ordering::Less);
        assert_eq!(fr_cmp("Vandal (Prime)", "Vandal Prime"), Ordering::Less);
    }

    #[test]
    fn nombres() {
        assert_eq!(num(5.0), Value::from(5));
        assert_eq!(num(2.5), Value::from(2.5));
        assert_eq!(encode_uri_component("a b&c"), "a%20b%26c");
    }
}
