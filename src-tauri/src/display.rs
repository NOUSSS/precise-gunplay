// Affichage pour la résolution étirée, en appels Windows directs (remplace l'assistant PowerShell
// stretch-display.ps1 d'Electron). Aucun accès au jeu : liste des processus du noyau (comme le Gestionnaire
// des tâches), recherche de fenêtre, réglages d'affichage Windows standard.
#![allow(non_snake_case)]
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{BOOL, PCSTR, PCWSTR};
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_BINARY};
use windows::Win32::System::WindowsProgramming::SYSTEM_PROCESS_INFORMATION;
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const GAME_EXE: &str = "valorant-win64-shipping.exe";
// L'instantané des processus coûte quelques millisecondes (la recherche de fenêtres, cinquante fois moins) et
// la boucle le demande 4 fois par seconde pendant toute la partie. Tant que le jeu garde une fenêtre visible,
// il n'est refait que toutes les 2 s : entre deux, les identifiants du jeu du dernier instantané suffisent.
const SNAPSHOT: Duration = Duration::from_millis(2000);

struct State {
    game_pids: Option<Vec<u32>>,
    snapshot_at: Option<Instant>,
    last_run: HashMap<String, bool>,
    known_models: HashMap<String, String>,
    proc_buf: Vec<u8>,
    adlx_tried: bool,
    adlx_system: usize,
}

static STATE: std::sync::LazyLock<Mutex<State>> = std::sync::LazyLock::new(|| {
    Mutex::new(State {
        game_pids: None,
        snapshot_at: None,
        last_run: HashMap::new(),
        known_models: HashMap::new(),
        proc_buf: Vec::new(),
        adlx_tried: false,
        adlx_system: 0,
    })
});

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(w: &[u16]) -> String {
    let end = w.iter().position(|c| *c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

fn new_devmode() -> DEVMODEW {
    DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() }
}

// ---------------------------------------------------------------- Processus et fenêtre du jeu
/// Processus en cours, noms en minuscules -> identifiants. Lecture directe de la liste du noyau.
fn processes(st: &mut State) -> HashMap<String, Vec<u32>> {
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC0000004u32 as i32;
    if st.proc_buf.is_empty() {
        st.proc_buf = vec![0u8; 512 * 1024];
    }
    for _ in 0..4 {
        let mut needed = 0u32;
        let status = unsafe {
            NtQuerySystemInformation(SYSTEM_INFORMATION_CLASS(5), st.proc_buf.as_mut_ptr() as *mut c_void, st.proc_buf.len() as u32, &mut needed)
        };
        if status.0 == STATUS_INFO_LENGTH_MISMATCH {
            // Tampon trop petit (beaucoup de threads) : agrandi avec de la marge, puis gardé.
            let size = (needed as usize).max(st.proc_buf.len()) + 128 * 1024;
            st.proc_buf = vec![0u8; size];
            continue;
        }
        if status.0 != 0 {
            break;
        }
        let mut found: HashMap<String, Vec<u32>> = HashMap::new();
        let mut offset = 0usize;
        loop {
            // SAFETY : entrées écrites par le noyau dans le tampon, chaînées par NextEntryOffset.
            let e = unsafe { &*(st.proc_buf.as_ptr().add(offset) as *const SYSTEM_PROCESS_INFORMATION) };
            let name = if e.ImageName.Buffer.is_null() {
                String::new()
            } else {
                let len = e.ImageName.Length as usize / 2;
                String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(e.ImageName.Buffer.0, len) }).to_lowercase()
            };
            found.entry(name).or_default().push(e.UniqueProcessId.0 as usize as u32);
            if e.NextEntryOffset == 0 {
                break;
            }
            offset += e.NextEntryOffset as usize;
        }
        return found;
    }
    HashMap::new()
}

/// Plus grande fenêtre visible des processus donnés (pas une fenêtre technique de 1 × 1).
fn largest_window(pids: &[u32]) -> Option<HWND> {
    struct Search<'a> {
        pids: &'a [u32],
        best: i64,
        hwnd: Option<HWND>,
    }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        let s = unsafe { &mut *(l.0 as *mut Search) };
        let mut owner = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut owner)) };
        let mut r = RECT::default();
        if !unsafe { IsWindowVisible(h) }.as_bool() || !s.pids.contains(&owner) || unsafe { GetWindowRect(h, &mut r) }.is_err() {
            return true.into();
        }
        let area = (r.right - r.left) as i64 * (r.bottom - r.top) as i64;
        if area > s.best {
            s.best = area;
            s.hwnd = Some(h);
        }
        true.into()
    }
    let mut s = Search { pids, best: -1, hwnd: None };
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut s as *mut Search as isize)) };
    s.hwnd
}

fn game_window(st: &mut State) -> Option<HWND> {
    let procs = processes(st);
    procs.get(GAME_EXE).and_then(|p| largest_window(p))
}

/// Nom GDI (\\.\DISPLAY1) de l'écran qui affiche la fenêtre.
fn window_screen(hwnd: HWND) -> Option<String> {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    let ok = unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi.monitorInfo) };
    ok.as_bool().then(|| from_wide(&mi.szDevice))
}

/// Mode d'affichage réel du jeu, vu de Windows : 2 fenêtré (barre de titre), 0 plein écran exclusif (signalé
/// tant que le jeu est au premier plan), 1 plein écran fenêtré. None : indéterminable (jeu en arrière-plan).
fn window_mode(hwnd: HWND) -> Option<i64> {
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    if style & WS_CAPTION.0 == WS_CAPTION.0 {
        return Some(2);
    }
    if unsafe { GetForegroundWindow() } != hwnd {
        return None;
    }
    let state = unsafe { SHQueryUserNotificationState() }.ok()?;
    Some(if state == QUNS_RUNNING_D3D_FULL_SCREEN { 0 } else { 1 })
}

/// `procs <nom1> <nom2>` : processus lancés, fenêtre du jeu, sa taille, son écran et son mode.
pub fn procs(names: &[&str]) -> Value {
    let mut st = state();
    let mut hwnd = None;
    let fresh = st.snapshot_at.map(|t| t.elapsed() < SNAPSHOT).unwrap_or(false);
    if names.contains(&GAME_EXE) && fresh {
        if let Some(p) = &st.game_pids {
            hwnd = largest_window(p);
        }
    }
    if hwnd.is_none() {
        let procs = processes(&mut st);
        st.snapshot_at = Some(Instant::now());
        st.game_pids = procs.get(GAME_EXE).cloned();
        // La fenêtre du jeu se ferme ~15-20 s avant la fin du processus : elle sert à restaurer plus tôt.
        hwnd = st.game_pids.as_ref().and_then(|p| largest_window(p));
        for n in names {
            st.last_run.insert(n.to_string(), procs.contains_key(*n));
        }
    }
    let run: Vec<bool> = names.iter().map(|n| st.last_run.get(*n).copied().unwrap_or(false)).collect();
    let mut out = json!({ "run": run, "window": hwnd.is_some() });
    if let Some(h) = hwnd {
        let mut r = RECT::default();
        if unsafe { GetWindowRect(h, &mut r) }.is_ok() {
            out["ww"] = json!(r.right - r.left);
            out["wh"] = json!(r.bottom - r.top);
            out["screen"] = json!(window_screen(h).unwrap_or_default());
        }
        if let Some(m) = window_mode(h) {
            out["mode"] = json!(m);
        }
    }
    out
}

// ---------------------------------------------------------------- Écrans
/// Écran actif du bureau. `id` : identifiant Windows de l'écran branché (DISPLAY\AUS2405\...), `model` :
/// fabricant et produit ; tous deux absents en mode générique.
struct Screen {
    gdi: String,
    gpu: String,
    id: Option<String>,
    model: Option<String>,
    primary: bool,
}

fn display_device(dev: Option<&str>, n: u32, flags: u32) -> Option<DISPLAY_DEVICEW> {
    let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
    let w = dev.map(wide);
    let p = w.as_ref().map(|w| PCWSTR(w.as_ptr())).unwrap_or(PCWSTR::null());
    unsafe { EnumDisplayDevicesW(p, n, &mut dd, flags) }.as_bool().then_some(dd)
}

const EDD_GET_DEVICE_INTERFACE_NAME: u32 = 1;

fn active_screens(st: &mut State) -> Vec<Screen> {
    let mut list = vec![];
    for i in 0.. {
        let Some(dd) = display_device(None, i, 0) else { break };
        if (dd.StateFlags & DISPLAY_DEVICE_ACTIVE).0 == 0 {
            continue;
        }
        let gdi = from_wide(&dd.DeviceName);
        let mut s = Screen { gpu: from_wide(&dd.DeviceString), primary: (dd.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE).0 != 0, id: None, model: None, gdi };
        if let Some(mon) = display_device(Some(&s.gdi), 0, EDD_GET_DEVICE_INTERFACE_NAME) {
            // \\?\DISPLAY#AUS2405#7&e7f65c7&0&UID264#{...} -> DISPLAY\AUS2405\7&E7F65C7&0&UID264
            let id = from_wide(&mon.DeviceID);
            let p: Vec<&str> = id.split('#').collect();
            if p.len() > 2 && !p[1].eq_ignore_ascii_case("Default_Monitor") {
                let model = p[1].to_uppercase();
                st.known_models.insert(s.gdi.clone(), model.clone());
                s.model = Some(model);
                s.id = Some(format!("DISPLAY\\{}\\{}", p[1], p[2]).to_uppercase());
            }
        }
        list.push(s);
    }
    list
}

/// Écran visé : « auto » = celui de la fenêtre du jeu, sinon l'écran principal. Sinon l'écran choisi,
/// retrouvé par identifiant, nom GDI puis modèle (l'identifiant change en mode générique).
fn resolve<'a>(list: &'a [Screen], want: &str, want_gdi: &str, game_gdi: Option<&str>) -> Option<&'a Screen> {
    let primary = list.iter().find(|s| s.primary).or(list.first());
    if want.is_empty() || want == "auto" {
        return game_gdi.and_then(|g| list.iter().find(|s| s.gdi == g)).or(primary);
    }
    let model = want.split('\\').nth(1);
    list.iter()
        .find(|s| s.id.as_deref() == Some(want))
        .or_else(|| list.iter().find(|s| s.gdi == want_gdi))
        .or_else(|| list.iter().find(|s| s.model.is_some() && s.model.as_deref() == model))
        .or(primary)
}

fn current_mode(gdi: &str) -> Option<DEVMODEW> {
    let w = wide(gdi);
    let mut dm = new_devmode();
    unsafe { EnumDisplaySettingsW(PCWSTR(w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool().then_some(dm)
}

/// `display <écran> <gdi>` : écran visé, avec son mode actuel et ses modes 32 bits.
pub fn display(want: &str, want_gdi: &str) -> Result<Value, String> {
    let mut st = state();
    let game = game_window(&mut st).and_then(window_screen);
    let list = active_screens(&mut st);
    let sc = resolve(&list, want, want_gdi, game.as_deref()).ok_or("Aucun écran actif.")?;
    let cur = current_mode(&sc.gdi).ok_or("Écran illisible.")?;
    let w = wide(&sc.gdi);
    let mut modes: Vec<Value> = vec![];
    let mut seen = std::collections::HashSet::new();
    for m in 0..1000u32 {
        let mut dm = new_devmode();
        if !unsafe { EnumDisplaySettingsW(PCWSTR(w.as_ptr()), ENUM_DISPLAY_SETTINGS_MODE(m), &mut dm) }.as_bool() {
            break;
        }
        if dm.dmBitsPerPel != 32 {
            continue;
        }
        let key = (dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency);
        if seen.insert(key) {
            modes.push(json!([key.0, key.1, key.2]));
        }
    }
    Ok(json!({
        "gdi": sc.gdi, "id": sc.id, "gpu": sc.gpu, "primary": sc.primary,
        "w": cur.dmPelsWidth, "h": cur.dmPelsHeight, "hz": cur.dmDisplayFrequency, "modes": modes,
    }))
}

/// Nom commercial de l'écran (« VG24VQR »), lu dans son EDID : descripteur 0xFC.
fn friendly_name(id: &str) -> Option<String> {
    let key = wide(&format!("SYSTEM\\CurrentControlSet\\Enum\\{id}\\Device Parameters"));
    let value = wide("EDID");
    let mut buf = vec![0u8; 512];
    let mut size = buf.len() as u32;
    let r = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), PCWSTR(value.as_ptr()), RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr() as *mut c_void), Some(&mut size))
    };
    if r.is_err() || size < 128 {
        return None;
    }
    for d in [54usize, 72, 90, 108] {
        let b = &buf[d..d + 18];
        if b[0] == 0 && b[1] == 0 && b[2] == 0 && b[3] == 0xFC {
            let text: String = b[5..18].iter().take_while(|c| **c != 0x0A && **c != 0).map(|c| *c as char).collect();
            let text = text.trim().to_string();
            return (!text.is_empty()).then_some(text);
        }
    }
    None
}

/// `screens` : écrans actifs (nom GDI, identifiant, principal, mode actuel, nom commercial) et celui du jeu.
pub fn screens() -> Value {
    let mut st = state();
    let game = game_window(&mut st).and_then(window_screen);
    let list = active_screens(&mut st);
    let list: Vec<Value> = list
        .iter()
        .map(|s| {
            let cur = current_mode(&s.gdi).unwrap_or_else(new_devmode);
            json!({
                "gdi": s.gdi, "id": s.id, "primary": s.primary,
                "w": cur.dmPelsWidth, "h": cur.dmPelsHeight, "hz": cur.dmDisplayFrequency,
                "name": s.id.as_deref().and_then(friendly_name),
            })
        })
        .collect();
    json!({ "game": game, "list": list })
}

// ---------------------------------------------------------------- Changement de mode
/// CDS_TEST d'abord : un mode refusé par le pilote n'est jamais appliqué (pas d'écran noir). Sans
/// CDS_UPDATEREGISTRY : changement dynamique, Windows revient au mode enregistré au redémarrage. Le mode est
/// décrit de trois façons, essayées dans l'ordre : le mode actuel modifié, le mode enregistré s'il est celui
/// demandé (le natif en général), puis taille et fréquence seules. Certains pilotes refusent la première en
/// revenant en native : elle garde des réglages du mode étiré qui ne valent pas pour la résolution native.
fn apply_on(gdi: Option<&str>, w: u32, h: u32, hz: u32, test_only: bool) -> Option<String> {
    let wgdi = gdi.map(wide);
    let p = wgdi.as_ref().map(|w| PCWSTR(w.as_ptr())).unwrap_or(PCWSTR::null());
    let mut cur = new_devmode();
    let have_cur = unsafe { EnumDisplaySettingsW(p, ENUM_CURRENT_SETTINGS, &mut cur) }.as_bool();
    let freq = if hz > 0 { hz } else if have_cur { cur.dmDisplayFrequency } else { 60 };
    let mut tries: Vec<DEVMODEW> = vec![];
    if have_cur {
        let mut dm = cur;
        dm.dmPelsWidth = w;
        dm.dmPelsHeight = h;
        dm.dmDisplayFrequency = freq;
        dm.dmFields |= DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
        tries.push(dm);
    }
    let mut reg = new_devmode();
    if unsafe { EnumDisplaySettingsW(p, ENUM_REGISTRY_SETTINGS, &mut reg) }.as_bool() && reg.dmPelsWidth == w && reg.dmPelsHeight == h && reg.dmDisplayFrequency == freq {
        tries.push(reg);
    }
    let mut bare = new_devmode();
    bare.dmBitsPerPel = if have_cur && cur.dmBitsPerPel > 0 { cur.dmBitsPerPel } else { 32 };
    bare.dmPelsWidth = w;
    bare.dmPelsHeight = h;
    bare.dmDisplayFrequency = freq;
    bare.dmFields = DM_BITSPERPEL | DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
    tries.push(bare);
    let mut refused = 0;
    for dm in tries {
        let r = unsafe { ChangeDisplaySettingsExW(p, Some(&dm), None, CDS_TEST, None) };
        if r.0 != 0 {
            if refused == 0 {
                refused = r.0;
            }
            continue;
        }
        if test_only {
            return None;
        }
        let r = unsafe { ChangeDisplaySettingsExW(p, Some(&dm), None, CDS_TYPE(0), None) };
        return (r.0 != 0).then(|| format!("Échec du changement de résolution (code {}).", r.0));
    }
    Some(format!("Mode {w}x{h} @ {freq} Hz refusé par le pilote (code {refused})."))
}

/// `apply` / `test <gdi> <l> <h> <hz>`.
pub fn apply(gdi: &str, w: u32, h: u32, hz: u32, test_only: bool) -> Result<Value, String> {
    let _st = state();
    let mut error = apply_on(Some(gdi), w, h, hz, test_only);
    // Secours : mode du bureau par défaut, seulement si l'écran visé est l'écran principal.
    if error.is_some() {
        let mut st = _st;
        let primary = active_screens(&mut st).iter().any(|s| s.gdi == gdi && s.primary);
        if primary && apply_on(None, w, h, hz, test_only).is_none() {
            error = None;
        }
    }
    match error {
        None => Ok(json!({ "ok": true })),
        Some(e) => Err(e),
    }
}

// ---------------------------------------------------------------- Carte AMD (ADLX, fourni avec le pilote)
// Interfaces C d'ADLX : chaque objet commence par sa table de fonctions (ordre des en-têtes du SDK).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CustomResolution {
    res_width: i32,
    res_height: i32,
    refresh_rate: i32,
    presentation: i32,
    timing_standard: i32,
    g_pixel_clock: i32, // horloge en kHz
    timing_flags: i32,
    h_total: i32,
    v_total: i32,
    h_display: i32,
    v_display: i32,
    h_front_porch: i32,
    v_front_porch: i32,
    h_sync_width: i32,
    v_sync_width: i32,
    h_polarity: i32,
    v_polarity: i32,
}

type Obj = *mut c_void;
type GetPtrFn = unsafe extern "C" fn(Obj, *mut Obj) -> i32;
type GetPtrForFn = unsafe extern "C" fn(Obj, Obj, *mut Obj) -> i32;
type SizeFn = unsafe extern "C" fn(Obj) -> u32;
type AtFn = unsafe extern "C" fn(Obj, u32, *mut Obj) -> i32;
type GetBoolFn = unsafe extern "C" fn(Obj, *mut u8) -> i32; // adlx_bool : 1 octet
type SetBoolFn = unsafe extern "C" fn(Obj, u8) -> i32;
type GetIntFn = unsafe extern "C" fn(Obj, *mut i32) -> i32;
type SetIntFn = unsafe extern "C" fn(Obj, i32) -> i32;
type GetResFn = unsafe extern "C" fn(Obj, *mut CustomResolution) -> i32;
type SetResFn = unsafe extern "C" fn(Obj, CustomResolution) -> i32;
type WithPtrFn = unsafe extern "C" fn(Obj, Obj) -> i32;
type ReleaseFn = unsafe extern "C" fn(Obj) -> i32;
type GetStrFn = unsafe extern "C" fn(Obj, *mut *const i8) -> i32;

/// Fonction n° `index` de la table de l'objet.
unsafe fn vt<T: Copy>(obj: Obj, index: usize) -> T {
    unsafe {
        let table = *(obj as *const *const usize);
        std::mem::transmute_copy(&*table.add(index))
    }
}

/// Objet ADLX libéré à la fin de la portée.
struct Held(Obj);
impl Drop for Held {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { vt::<ReleaseFn>(self.0, 1)(self.0) };
        }
    }
}

fn ok(r: i32, step: &str) -> Result<(), String> {
    if r != 0 {
        Err(format!("Carte AMD : {step} impossible (code {r})."))
    } else {
        Ok(())
    }
}

/// « AUS2405 » : fabricant et produit, tels que Windows les nomme. Écran en mode générique (pendant le jeu) :
/// Windows le nomme Default_Monitor, on reprend le dernier modèle lu pour cet écran avant sa désactivation.
fn monitor_model(st: &mut State, gdi: &str) -> Option<String> {
    let mon = display_device(Some(gdi), 0, EDD_GET_DEVICE_INTERFACE_NAME)?;
    let id = from_wide(&mon.DeviceID);
    let model = id.split('#').nth(1).map(|m| m.to_uppercase());
    if model.as_deref() == Some("DEFAULT_MONITOR") {
        return Some(st.known_models.get(gdi).cloned().unwrap_or_default());
    }
    if let Some(m) = &model {
        st.known_models.insert(gdi.to_string(), m.clone());
    }
    model
}

/// Même nom calculé depuis l'EDID (texte hexadécimal) : octets 8-9 fabricant, 10-11 produit.
fn edid_model(edid: &str) -> Option<String> {
    if edid.len() < 24 {
        return None;
    }
    let m = u32::from_str_radix(&edid[16..20], 16).ok()?;
    let product = u32::from_str_radix(&format!("{}{}", &edid[22..24], &edid[20..22]), 16).ok()?;
    let c = |x: u32| char::from(b'@' + (x & 31) as u8);
    Some(format!("{}{}{}{:04X}", c(m >> 10), c(m >> 5), c(m), product))
}

/// ADLX initialisé une fois pour toute la vie de l'app : le réinitialiser après ADLXTerminate dans le même
/// processus fait planter le pilote.
fn adlx_system(st: &mut State) -> Obj {
    if st.adlx_tried {
        return st.adlx_system as Obj;
    }
    st.adlx_tried = true;
    let name = wide("amdadlx64.dll");
    let Ok(dll) = (unsafe { LoadLibraryW(PCWSTR(name.as_ptr())) }) else { return std::ptr::null_mut() };
    let ver = unsafe { GetProcAddress(dll, PCSTR(c"ADLXQueryFullVersion".as_ptr() as *const u8)) };
    let init = unsafe { GetProcAddress(dll, PCSTR(c"ADLXInitialize".as_ptr() as *const u8)) };
    let (Some(ver), Some(init)) = (ver, init) else { return std::ptr::null_mut() };
    type VersionFn = unsafe extern "C" fn(*mut u64) -> i32;
    type InitFn = unsafe extern "C" fn(u64, *mut Obj) -> i32;
    let ver: VersionFn = unsafe { std::mem::transmute(ver) };
    let init: InitFn = unsafe { std::mem::transmute(init) };
    let mut version = 0u64;
    let mut system: Obj = std::ptr::null_mut();
    if unsafe { ver(&mut version) } == 0 && unsafe { init(version, &mut system) } == 0 {
        st.adlx_system = system as usize;
    }
    st.adlx_system as Obj
}

/// Écran du jeu dans la liste ADLX : seul écran AMD de ce modèle. Modèle illisible ou deux écrans identiques :
/// aucun (un réglage posé sur le mauvais écran ne servirait à rien).
fn amd_target(st: &mut State, gdi: &str, list: Obj) -> Result<Option<u32>, String> {
    // Juste après une création, Windows réénumère les écrans : le modèle reste illisible un moment.
    let mut model = monitor_model(st, gdi);
    for _ in 0..15 {
        if model.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
        model = monitor_model(st, gdi);
    }
    let count = unsafe { vt::<SizeFn>(list, 3)(list) };
    let (mut target, mut matches) = (None, 0);
    for i in 0..count {
        let mut display: Obj = std::ptr::null_mut();
        let r = unsafe { vt::<AtFn>(list, 11)(list, i, &mut display) };
        let display = Held(display);
        ok(r, "lecture de l'écran")?;
        let mut edid: *const i8 = std::ptr::null();
        unsafe { vt::<GetStrFn>(display.0, 7)(display.0, &mut edid) };
        let edid = if edid.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(edid) }.to_string_lossy().into_owned() };
        let hit = match model.as_deref() {
            None | Some("") => count == 1,
            Some(m) => edid_model(&edid).as_deref() == Some(m),
        };
        if hit {
            target = Some(i);
            matches += 1;
        }
    }
    Ok(if matches == 1 { target } else { None })
}

fn displays(system: Obj) -> Result<(Held, Held), String> {
    let mut services: Obj = std::ptr::null_mut();
    let r = unsafe { vt::<GetPtrFn>(system, 3)(system, &mut services) };
    let services = Held(services);
    ok(r, "liste des écrans")?;
    let mut list: Obj = std::ptr::null_mut();
    let r = unsafe { vt::<GetPtrFn>(services.0, 4)(services.0, &mut list) };
    let list = Held(list);
    ok(r, "liste des écrans")?;
    Ok((services, list))
}

/// `amdscale <gdi>` : mise à l'échelle GPU en plein écran. La carte agrandit l'image et l'écran reçoit toujours
/// sa résolution native. Rien n'est touché si c'est déjà le cas.
pub fn amd_scale(gdi: &str) -> Result<Value, String> {
    let mut st = state();
    let system = adlx_system(&mut st);
    if system.is_null() {
        return Ok(json!({ "unsupported": true }));
    }
    let (services, list) = displays(system)?;
    let Some(target) = amd_target(&mut st, gdi, list.0)? else { return Ok(json!({ "unsupported": true })) };
    let mut display: Obj = std::ptr::null_mut();
    let r = unsafe { vt::<AtFn>(list.0, 11)(list.0, target, &mut display) };
    let display = Held(display);
    ok(r, "lecture de l'écran")?;
    let mut scaling: Obj = std::ptr::null_mut();
    let r = unsafe { vt::<GetPtrForFn>(services.0, 11)(services.0, display.0, &mut scaling) };
    let scaling = Held(scaling);
    ok(r, "mise à l'échelle GPU")?;
    let mut supported = 0u8;
    if unsafe { vt::<GetBoolFn>(scaling.0, 3)(scaling.0, &mut supported) } != 0 || supported == 0 {
        return Ok(json!({ "unsupported": true }));
    }
    let mut changed = false;
    let mut enabled = 0u8;
    ok(unsafe { vt::<GetBoolFn>(scaling.0, 4)(scaling.0, &mut enabled) }, "mise à l'échelle GPU")?;
    if enabled == 0 {
        ok(unsafe { vt::<SetBoolFn>(scaling.0, 5)(scaling.0, 1) }, "activation de la mise à l'échelle GPU")?;
        changed = true;
    }
    // Mode plein écran (1) : l'image 4:3 est étirée sur toute la dalle, sans bandes noires.
    let mut mode: Obj = std::ptr::null_mut();
    let r = unsafe { vt::<GetPtrForFn>(services.0, 12)(services.0, display.0, &mut mode) };
    let mode = Held(mode);
    let mut supported = 0u8;
    if r == 0 && unsafe { vt::<GetBoolFn>(mode.0, 3)(mode.0, &mut supported) } == 0 && supported != 0 {
        let mut current = 0i32;
        ok(unsafe { vt::<GetIntFn>(mode.0, 4)(mode.0, &mut current) }, "mode de mise à l'échelle")?;
        if current != 1 {
            ok(unsafe { vt::<SetIntFn>(mode.0, 5)(mode.0, 1) }, "mode de mise à l'échelle")?;
            changed = true;
        }
    }
    Ok(json!({ "ok": true, "changed": changed }))
}

/// `amdmode <gdi> <l> <h>` : nouvelle résolution reprise du mode actuel de l'écran (mêmes marges et
/// synchronisation, horloge recalculée pour la même fréquence de balayage ligne).
pub fn amd_mode(gdi: &str, w: i32, h: i32) -> Result<Value, String> {
    let mut st = state();
    let system = adlx_system(&mut st);
    if system.is_null() {
        return Ok(json!({ "unsupported": true }));
    }
    let (services, list) = displays(system)?;
    let Some(target) = amd_target(&mut st, gdi, list.0)? else { return Ok(json!({ "unsupported": true })) };
    let mut display: Obj = std::ptr::null_mut();
    let r = unsafe { vt::<AtFn>(list.0, 11)(list.0, target, &mut display) };
    let display = Held(display);
    ok(r, "lecture de l'écran")?;
    let mut custom: Obj = std::ptr::null_mut();
    let r = unsafe { vt::<GetPtrForFn>(services.0, 18)(services.0, display.0, &mut custom) };
    let custom = Held(custom);
    ok(r, "résolutions personnalisées")?;
    let mut supported = 0u8;
    if unsafe { vt::<GetBoolFn>(custom.0, 3)(custom.0, &mut supported) } != 0 || supported == 0 {
        return Ok(json!({ "unsupported": true }));
    }
    let mut current: Obj = std::ptr::null_mut();
    let r = unsafe { vt::<GetPtrFn>(custom.0, 5)(custom.0, &mut current) };
    let current = Held(current);
    ok(r, "lecture du mode actuel")?;
    let mut cr = CustomResolution::default();
    ok(unsafe { vt::<GetResFn>(current.0, 3)(current.0, &mut cr) }, "lecture du mode actuel")?;
    let h_blank = cr.h_total - cr.h_display;
    let v_blank = cr.v_total - cr.v_display;
    cr.res_width = w;
    cr.h_display = w;
    cr.res_height = h;
    cr.v_display = h;
    cr.h_total = (w + h_blank + 7) / 8 * 8; // multiple de 8, comme les timings CVT
    cr.v_total = h + v_blank;
    cr.timing_standard = 4; // manuel : ces valeurs telles quelles
    cr.g_pixel_clock = ((cr.h_total as f64 * cr.v_total as f64 * cr.refresh_rate as f64 / 10000.0).round() as i32) * 10;
    ok(unsafe { vt::<SetResFn>(current.0, 4)(current.0, cr) }, "préparation du mode")?;
    ok(unsafe { vt::<WithPtrFn>(custom.0, 6)(custom.0, current.0) }, "création de la résolution")?;
    Ok(json!({ "ok": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modele_edid() {
        // En-tête EDID d'un écran ASUS (AUS), produit 0x2405.
        assert_eq!(edid_model("00FFFFFFFFFFFF0006B30524").as_deref(), Some("AUS2405"));
    }

    /// Mêmes commandes que l'assistant PowerShell d'Electron (une par ligne du fichier PG_DISPLAY_CMDS), pour
    /// comparer les réponses. Lecture et validation seulement (`test` ne change pas l'affichage) :
    /// cargo test --release -- --ignored --nocapture assistant
    #[test]
    #[ignore]
    fn assistant() {
        let Ok(file) = std::env::var("PG_DISPLAY_CMDS") else { return };
        for line in std::fs::read_to_string(file).unwrap().lines() {
            let t = std::time::Instant::now();
            let a: Vec<&str> = line.trim().split(' ').collect();
            let n = |i: usize| a[i].parse::<u32>().unwrap();
            let out = match a[0] {
                "procs" => procs(&a[1..]),
                "display" => display(a[1], a[2]).unwrap_or_else(|e| json!({ "error": e })),
                "screens" => screens(),
                "test" => apply(a[1], n(2), n(3), n(4), true).unwrap_or_else(|e| json!({ "error": e })),
                "amdscale" => amd_scale(a[1]).unwrap_or_else(|e| json!({ "error": e })),
                _ => continue,
            };
            println!("PG {out}");
            println!("MS {} {}", t.elapsed().as_millis(), line);
        }
    }
}
