// Fonctions Windows de l'app : dossier des données, liens externes, démarrage avec Windows, lanceur du Riot Client.
use crate::util::*;
use std::ffi::c_void;
use std::path::PathBuf;
use windows::core::PCWSTR;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

// Nom de la valeur de démarrage : celui qu'Electron donne (identifiant de l'app), pour reprendre son réglage.
const LOGIN_NAME: &str = "com.nouss.precisegunplay";
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const APPROVED_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Dossier des données : celui d'Electron (%APPDATA%\Precise Gunplay), ou `--user-data-dir=` pour un profil à part.
pub fn data_dir() -> PathBuf {
    for a in std::env::args().skip(1) {
        if let Some(p) = a.strip_prefix("--user-data-dir=") {
            return PathBuf::from(p);
        }
    }
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("Precise Gunplay")
}

pub fn custom_data_dir() -> bool {
    std::env::args().any(|a| a.starts_with("--user-data-dir="))
}

// Seuls sites que l'app ouvre dans le navigateur : profil Tracker d'un joueur, connexion Discord de la liste de
// souhaits, dépôt et versions sur GitHub.
const EXTERNAL_HOSTS: [&str; 3] = ["tracker.gg", "discord.com", "github.com"];

pub fn open_external(url: &str) {
    let Ok(target) = tauri::Url::parse(url) else { return };
    if target.scheme() != "https" || !target.host_str().map(|h| EXTERNAL_HOSTS.contains(&h)).unwrap_or(false) {
        return;
    }
    let (op, file) = (wide("open"), wide(target.as_str()));
    unsafe { ShellExecuteW(None, PCWSTR(op.as_ptr()), PCWSTR(file.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
}

fn login_command() -> String {
    let exe = std::env::current_exe().unwrap_or_default();
    format!("\"{}\"", exe.display())
}

fn reg_string(key: &str, name: &str) -> Option<String> {
    let (k, n) = (wide(key), wide(name));
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut c_void), Some(&mut size)) };
    if r.is_err() {
        return None;
    }
    let len = (size as usize / 2).saturating_sub(1);
    Some(String::from_utf16_lossy(&buf[..len.min(buf.len())]))
}

/// Clé du registre présente, pour l'utilisateur (HKCU) ou pour la machine (HKLM).
pub fn reg_key_exists(machine: bool, key: &str) -> bool {
    let k = wide(key);
    let root = if machine { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
    let mut h = HKEY::default();
    unsafe {
        if RegOpenKeyExW(root, PCWSTR(k.as_ptr()), None, KEY_READ, &mut h).is_err() {
            return false;
        }
        let _ = RegCloseKey(h);
    }
    true
}

/// Démarrage avec Windows : l'état réel vient du registre, pas du fichier de paramètres.
pub fn login_item_enabled() -> bool {
    reg_string(RUN_KEY, LOGIN_NAME).map(|v| v.eq_ignore_ascii_case(&login_command())).unwrap_or(false)
}

pub fn set_login_item(open: bool) {
    let (run, approved, name) = (wide(RUN_KEY), wide(APPROVED_KEY), wide(LOGIN_NAME));
    unsafe {
        if open {
            let cmd = wide(&login_command());
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(run.as_ptr()), PCWSTR(name.as_ptr()), REG_SZ.0, Some(cmd.as_ptr() as *const c_void), (cmd.len() * 2) as u32);
            // Activé dans le Gestionnaire des tâches (onglet Démarrage), comme le fait Electron.
            let on: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(approved.as_ptr()), PCWSTR(name.as_ptr()), REG_BINARY.0, Some(on.as_ptr() as *const c_void), on.len() as u32);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(run.as_ptr()), PCWSTR(name.as_ptr()));
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(approved.as_ptr()), PCWSTR(name.as_ptr()));
        }
    }
}

/// Emplacement du Riot Client : indiqué par le Riot Client lui-même, avec l'installation par défaut en secours.
fn riot_client_path() -> Option<PathBuf> {
    let mut candidates: Vec<String> = vec![];
    let program_data = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| "C:/ProgramData".into());
    if let Some(installs) = read_json(&program_data.join("Riot Games").join("RiotClientInstalls.json")) {
        for k in ["rc_live", "rc_default"] {
            if let Some(p) = installs.at(k).as_str() {
                candidates.push(p.to_string());
            }
        }
        if let Some(o) = installs.at("associated_client").as_object() {
            candidates.extend(o.values().filter_map(|v| v.as_str().map(str::to_string)));
        }
    }
    candidates.push("C:/Riot Games/Riot Client/RiotClientServices.exe".into());
    candidates.into_iter().map(PathBuf::from).find(|p| p.exists())
}

pub fn launch_riot() -> Res<()> {
    let exe = riot_client_path().ok_or_else(|| Error::new("Riot Client introuvable sur ce PC. Installez VALORANT puis réessayez."))?;
    use std::os::windows::process::CommandExt;
    // Si le Riot Client tourne déjà, il se met simplement au premier plan.
    std::process::Command::new(exe)
        .creation_flags(0x0000_0008 | 0x0000_0200) // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    Ok(())
}
