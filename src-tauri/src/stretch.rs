// Résolution étirée automatique, même fonctionnement que ValStretch :
// 1. dès le lanceur VALORANT.exe (avant la fenêtre du jeu), les écrans sont désactivés dans le Gestionnaire de
//    périphériques (pilote générique) : le jeu accepte alors la résolution du bureau ;
// 2. le journal du jeu (ShooterGame.log) dit quand l'écran de chargement se termine : passage en résolution
//    étirée à ce moment-là, retour en native à la fin de la partie ou en la quittant. Journal illisible : le
//    serveur de jeu (core-game, ou la présence du client Riot) prend le relais, avec 30 s d'attente ;
// 3. fermeture du jeu : résolution native + écrans réactivés.
// Rien ne touche au processus du jeu : liste des processus et fenêtre (comme le Gestionnaire des tâches),
// réglages d'affichage Windows, fichier journal lu comme un texte et état de partie.
use crate::app::Ctx;
use crate::display;
use crate::services::my_presence;
use crate::util::*;
use base64::Engine;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell, RefMut};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};

const LAUNCHER: &str = "valorant.exe";
const GAME: &str = display::GAME_EXE;
const TICK_MS: f64 = 250.0;
// Liste des processus relue toutes les 250 ms seulement quand le lanceur ou le jeu tourne ; sinon chaque seconde.
const IDLE_STEP_MS: f64 = 1000.0;
const SESSION_MS: f64 = 2000.0; // une requête core-game toutes les 2 s au plus, uniquement jeu lancé
const TEST_MS: f64 = 3000.0;
const PRESENCE_TRUST_MS: f64 = 10000.0; // la présence suit core-game avec du retard : elle ne le contredit pas aussitôt
const FALLBACK_DELAY_MS: f64 = 30000.0; // sans journal : core-game se dit en partie dès l'écran de chargement
// Version de l'installation élevée (droits du dossier, définition des tâches), la même que la version Electron.
const INSTALL_VERSION: f64 = 3.0;
const MONITORS_SCRIPT: &str = include_str!("../../src/stretch-monitors.ps1");
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// Tâches planifiées (droits administrateur) qui désactivent / réactivent les écrans.
fn task(mode: &str) -> String {
    format!("\\Precise Gunplay\\Ecrans {mode}")
}
fn shared_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into())).join("Precise Gunplay")
}
fn monitors_state() -> PathBuf {
    shared_dir().join("monitors-state.json")
}
fn monitors_result() -> PathBuf {
    shared_dir().join("monitors-result.json")
}
fn monitors_target() -> PathBuf {
    shared_dir().join("monitors-target.json") // écrans à préparer, modifiable par le compte
}
fn local_app_data() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default())
}
fn valorant_config() -> PathBuf {
    local_app_data().join("VALORANT").join("Saved").join("Config")
}
fn game_log_path() -> PathBuf {
    local_app_data().join("VALORANT").join("Saved").join("Logs").join("ShooterGame.log")
}

/// Programme sans fenêtre. `timeout` en ms (0 : aucune, pour la fenêtre d'autorisation Windows).
async fn run(file: &str, args: &[&str], timeout: u64) -> (i32, String) {
    let mut cmd = tokio::process::Command::new(file);
    cmd.args(args).creation_flags(CREATE_NO_WINDOW).kill_on_drop(true).stdin(std::process::Stdio::null());
    let out = cmd.output();
    let out = if timeout > 0 {
        match tokio::time::timeout(Duration::from_millis(timeout), out).await {
            Ok(r) => r,
            Err(_) => return (1, String::new()),
        }
    } else {
        out.await
    };
    match out {
        Ok(o) => {
            let text = if !o.stdout.is_empty() { &o.stdout } else { &o.stderr };
            (o.status.code().unwrap_or(1), String::from_utf8_lossy(text).trim().to_string())
        }
        Err(_) => (1, String::new()),
    }
}

/// Appel d'affichage hors du fil de la logique (un changement de mode peut prendre une seconde).
async fn dcall(f: impl FnOnce() -> Result<Value, String> + Send + 'static) -> Res<Value> {
    match tokio::time::timeout(Duration::from_secs(15), tokio::task::spawn_blocking(f)).await {
        Ok(Ok(Ok(v))) => Ok(v),
        Ok(Ok(Err(e))) => Err(Error::new(e)),
        Ok(Err(_)) => err("Assistant d’affichage arrêté."),
        Err(_) => err("Délai dépassé (affichage)."),
    }
}

// ---------------------------------------------------------------- Config du jeu (GameUserSettings.ini)
// « True stretch » : plein écran fenêtré, sans bandes noires, puis fichiers en lecture seule pour que le jeu ne
// réécrive pas ces réglages. Le jeu lit le fichier global (Config\WindowsClient, au démarrage) et celui du
// compte (<id>-<région>\WindowsClient) : tous sont réglés, ceux des autres comptes compris.
const GAME_VALUES: [(&str, &str); 5] = [
    ("bShouldLetterbox", "False"),
    ("bLastConfirmedShouldLetterbox", "False"),
    ("LastConfirmedFullscreenMode", "1"),
    ("PreferredFullscreenMode", "1"),
    ("FullscreenMode", "1"),
];
const GAME_SECTION: &str = "shootergameusersettings";
fn is_section(t: &str) -> bool {
    t.starts_with('[') && t.ends_with(']')
}

struct GameFile {
    file: PathBuf,
    active: bool,
    global: bool,
}

fn read_text(file: &Path) -> std::io::Result<String> {
    Ok(String::from_utf8_lossy(&std::fs::read(file)?).into_owned())
}

/// Fichiers lus par le jeu, le plus important d'abord : compte actif (LastKnownUser, sinon le dernier modifié),
/// fichier global, puis les autres comptes.
fn game_settings_files() -> Vec<GameFile> {
    let root = valorant_config();
    let last_user = read_text(&root.join("WindowsClient").join("RiotLocalMachine.ini")).ok().and_then(|t| {
        t.lines().find_map(|l| {
            let l = l.trim_start();
            let (k, v) = l.split_once('=')?;
            k.eq_ignore_ascii_case("LastKnownUser").then(|| v.trim().to_lowercase()).filter(|v| !v.is_empty())
        })
    });
    let mut accounts: Vec<(String, PathBuf, std::time::SystemTime)> = std::fs::read_dir(&root)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let dir = e.file_name().to_string_lossy().to_lowercase();
                    if dir == "windowsclient" {
                        return None;
                    }
                    let file = e.path().join("WindowsClient").join("GameUserSettings.ini");
                    let mtime = std::fs::metadata(&file).ok()?.modified().ok()?;
                    Some((dir, file, mtime))
                })
                .collect()
        })
        .unwrap_or_default();
    accounts.sort_by(|a, b| b.2.cmp(&a.2));
    let active = last_user.as_ref().and_then(|u| accounts.iter().position(|a| a.0.starts_with(u.as_str()))).or(if accounts.is_empty() { None } else { Some(0) });
    let global = root.join("WindowsClient").join("GameUserSettings.ini");
    let mut out = vec![];
    if let Some(i) = active {
        out.push(GameFile { file: accounts[i].1.clone(), active: true, global: false });
    }
    if global.exists() {
        out.push(GameFile { file: global, active: false, global: true });
    }
    for (i, a) in accounts.iter().enumerate() {
        if Some(i) != active {
            out.push(GameFile { file: a.1.clone(), active: false, global: false });
        }
    }
    out
}

/// Valeurs de la section du jeu seulement : une clé posée dans une autre section est ignorée par le jeu.
fn read_game_section(file: &Path) -> std::io::Result<std::collections::HashMap<String, String>> {
    let mut values = std::collections::HashMap::new();
    let mut in_target = false;
    for line in read_text(file)?.split('\n') {
        let t = line.trim();
        if is_section(t) {
            in_target = t.to_lowercase().contains(GAME_SECTION);
            continue;
        }
        if let Some(eq) = t.find('=').filter(|e| *e > 0) {
            if in_target {
                values.insert(t[..eq].trim().to_lowercase(), t[eq + 1..].trim().to_string());
            }
        }
    }
    Ok(values)
}

struct FileState {
    active: bool,
    global: bool,
    mode: Option<i64>,
    letterbox: bool,
    ok: bool,
    locked: bool,
}

/// Réglages d'affichage d'un fichier. `mode` : 0 plein écran, 1 plein écran fenêtré, 2 fenêtré ; au démarrage
/// le jeu reprend le dernier mode confirmé, un écart entre les deux compte. `letterbox` : format Boîte aux
/// lettres. `ok` : toutes les valeurs voulues.
fn game_file_state(entry: &GameFile) -> std::io::Result<FileState> {
    let v = read_game_section(&entry.file)?;
    // Number() de JavaScript : texte non numérique = NaN, différent de 1.
    let modes: Vec<f64> = ["lastconfirmedfullscreenmode", "fullscreenmode"].iter().filter_map(|k| v.get(*k)).map(|m| m.trim().parse::<f64>().unwrap_or(f64::NAN)).collect();
    let mode = modes.iter().find(|m| **m != 1.0).or(modes.first()).map(|m| if m.is_nan() { -1 } else { *m as i64 });
    let letterbox = ["bshouldletterbox", "blastconfirmedshouldletterbox"].iter().any(|k| v.get(*k).map(|b| b.eq_ignore_ascii_case("true")).unwrap_or(false));
    let ok = GAME_VALUES.iter().all(|(k, want)| v.get(&k.to_lowercase()).map(|x| x.eq_ignore_ascii_case(want)).unwrap_or(false));
    let locked = std::fs::metadata(&entry.file)?.permissions().readonly();
    Ok(FileState { active: entry.active, global: entry.global, mode, letterbox, ok, locked })
}

struct ConfigState {
    effective: FileState,
    locked: bool,
}

/// État de tous les fichiers. `effective` : celui qui décide de l'affichage, le premier en défaut parmi le
/// compte actif et le fichier global. None : VALORANT jamais lancé.
fn game_config_state() -> Option<ConfigState> {
    let mut files: Vec<FileState> = game_settings_files().iter().filter_map(|e| game_file_state(e).ok()).collect();
    if files.is_empty() {
        return None;
    }
    let locked = files.iter().all(|f| f.locked && f.ok);
    let bad = |f: &FileState| (f.mode.is_some() && f.mode != Some(1)) || f.letterbox;
    let main: Vec<usize> = (0..files.len()).filter(|i| files[*i].active || files[*i].global).collect();
    let pick = main.iter().copied().find(|i| bad(&files[*i])).or(main.first().copied()).unwrap_or(0);
    Some(ConfigState { effective: files.swap_remove(pick), locked })
}

fn set_readonly(file: &Path, readonly: bool) -> std::io::Result<()> {
    let mut p = std::fs::metadata(file)?.permissions();
    p.set_readonly(readonly);
    std::fs::set_permissions(file, p)
}

/// Écrit les valeurs voulues et verrouille (lock) ou retire la lecture seule. Renvoie true si un fichier a
/// vraiment changé : jeu lancé, il ne le relit qu'au prochain démarrage.
fn set_game_config_lock(lock: bool) -> Res<bool> {
    let files = game_settings_files();
    if files.is_empty() {
        return err("Configuration de VALORANT introuvable : lancez le jeu une fois.");
    }
    let mut changed = false;
    for f in files {
        set_readonly(&f.file, false)?;
        if !lock {
            continue;
        }
        let raw = read_text(&f.file)?;
        let next = with_game_values(&raw);
        if next != raw {
            std::fs::write(&f.file, next)?;
            changed = true;
        }
        set_readonly(&f.file, true)?;
    }
    Ok(changed)
}

fn with_game_values(raw: &str) -> String {
    let eol = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<&str> = raw.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let wanted: Vec<(String, String)> = GAME_VALUES.iter().map(|(k, v)| (k.to_lowercase(), format!("{k}={v}"))).collect();
    // Toutes les clés vont dans [/Script/ShooterGame.ShooterGameUserSettings] : posées après
    // [ScalabilityGroups], le jeu les ignore.
    let mut out: Vec<String> = vec![];
    let mut seen = std::collections::HashSet::new();
    let (mut in_target, mut header_found) = (false, false);
    let mut insert_at: Option<usize> = None;
    for line in lines {
        let t = line.trim();
        if is_section(t) {
            if in_target && insert_at.is_none() {
                insert_at = Some(out.len());
            }
            in_target = t.to_lowercase().contains(GAME_SECTION);
            if in_target {
                header_found = true;
            }
            out.push(line.to_string());
            continue;
        }
        let key = t.find('=').filter(|e| *e > 0).map(|eq| t[..eq].trim().to_lowercase()).unwrap_or_default();
        if let Some((_, kv)) = wanted.iter().find(|(k, _)| *k == key) {
            if !in_target {
                continue; // clé posée dans la mauvaise section : retirée
            }
            seen.insert(key);
            out.push(kv.clone());
            continue;
        }
        out.push(line.to_string());
    }
    if in_target && insert_at.is_none() {
        insert_at = Some(out.len());
    }
    let added: Vec<String> = wanted.iter().filter(|(k, _)| !seen.contains(k)).map(|(_, kv)| kv.clone()).collect();
    if header_found {
        let at = insert_at.unwrap_or(out.len()); // toujours connu quand la section existe
        for (i, kv) in added.into_iter().enumerate() {
            out.insert(at + i, kv);
        }
    } else {
        let mut head = vec!["[/Script/ShooterGame.ShooterGameUserSettings]".to_string()];
        head.extend(added);
        head.push(String::new());
        head.extend(out);
        out = head; // section absente : créée en tête
    }
    out.join(eol) + eol
}

// ---------------------------------------------------------------- Écrans (Gestionnaire de périphériques)
fn monitors_disabled_by_us() -> bool {
    read_json(&monitors_state()).map(|v| v.at("ids").arr().iter().any(|x| x.truthy())).unwrap_or(false)
}

fn normalize(text: &str) -> String {
    text.strip_prefix('\u{FEFF}').unwrap_or(text).replace("\r\n", "\n")
}

/// "ready" : tâches en place et script à jour ; "outdated" : tâches utilisables, script d'une ancienne version
/// (à réautoriser pour le choix des écrans) ; None : rien d'installé.
async fn monitors_installed() -> Option<&'static str> {
    let installed = std::fs::read_to_string(shared_dir().join("monitors.ps1")).ok()?;
    let (off, on) = (task("off"), task("on"));
    let (qoff, qon) = (["/query", "/tn", off.as_str()], ["/query", "/tn", on.as_str()]);
    let (a, b) = tokio::join!(run("schtasks.exe", &qoff, 15000), run("schtasks.exe", &qon, 15000));
    if a.0 != 0 || b.0 != 0 {
        return None;
    }
    let current = read_json(&shared_dir().join("install.json")).map(|v| v.at("v").n() == INSTALL_VERSION).unwrap_or(false);
    Some(if current && normalize(&installed) == normalize(MONITORS_SCRIPT) { "ready" } else { "outdated" })
}

/// Script exécuté une fois avec les droits administrateur (voir install_monitors).
pub fn elevated_install_script(script: &str) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(script.as_bytes());
    r#"
$ErrorActionPreference = 'Stop'
# Chemins lus par l'API Windows : une variable d'environnement du compte ne les déplace pas.
$sys = [Environment]::GetFolderPath('System')
$dir = Join-Path ([Environment]::GetFolderPath('CommonApplicationData')) 'Precise Gunplay'
# Dossier déjà présent : gardé seulement s'il appartient aux administrateurs ou au système et n'est pas
# un lien. Sinon il a pu être préparé sans élévation : il est supprimé et recréé.
if (Test-Path -LiteralPath $dir) {
  $owner = (Get-Acl -LiteralPath $dir).GetOwner([Security.Principal.SecurityIdentifier]).Value
  $link = [bool]((Get-Item -LiteralPath $dir -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)
  if ($link -or ($owner -ne 'S-1-5-32-544' -and $owner -ne 'S-1-5-18')) {
    & "$sys\cmd.exe" /c rd /s /q "$dir"
    if (Test-Path -LiteralPath $dir) { throw 'Dossier partagé impossible à reconstruire.' }
  }
}
if (-not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir | Out-Null }
& "$sys\icacls.exe" $dir /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX' | Out-Null
if ($LASTEXITCODE -ne 0) { throw "Droits du dossier partagé non posés ($LASTEXITCODE)." }
# Second contrôle, droits posés : un dossier glissé par un autre compte entre le premier contrôle et la
# création garderait son propriétaire, qui peut toujours en réécrire les droits. On s'arrête.
$owner = (Get-Acl -LiteralPath $dir).GetOwner([Security.Principal.SecurityIdentifier]).Value
$link = [bool]((Get-Item -LiteralPath $dir -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)
if ($link -or ($owner -ne 'S-1-5-32-544' -and $owner -ne 'S-1-5-18')) { throw 'Dossier partagé modifié pendant la demande.' }
# Script recréé après la pose des droits : il appartient au processus élevé, quoi qu'il y ait eu avant.
$file = Join-Path $dir 'monitors.ps1'
if (Test-Path -LiteralPath $file) { [IO.File]::Delete($file) }
[IO.File]::WriteAllText($file, [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{B64}')), [Text.UTF8Encoding]::new($true))
[IO.File]::WriteAllText((Join-Path $dir 'install.json'), '{"v":3}')
$me = [Security.Principal.WindowsIdentity]::GetCurrent()
# Écran à préparer (celui du jeu) : seul fichier que le compte peut modifier.
$target = Join-Path $dir 'monitors-target.json'
if (Test-Path -LiteralPath $target) { [IO.File]::Delete($target) }
[IO.File]::WriteAllText($target, '{"ids":[]}')
& "$sys\icacls.exe" $target /grant:r "*$($me.User.Value):(W)" | Out-Null
if ($LASTEXITCODE -ne 0) { throw "Droits du fichier des écrans non posés ($LASTEXITCODE)." }
# Compte système : la tâche ne charge ni l'environnement ni les modules PowerShell du compte.
$principal = New-ScheduledTaskPrincipal -UserId 'S-1-5-18' -LogonType ServiceAccount -RunLevel Highest
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Minutes 2) -MultipleInstances Queue
$ps = Join-Path $sys 'WindowsPowerShell\v1.0\powershell.exe'
$svc = New-Object -ComObject Schedule.Service
$svc.Connect()
foreach ($mode in 'off', 'on') {
  $action = New-ScheduledTaskAction -Execute $ps -Argument "-NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$file`" -Mode $mode"
  $params = @{ TaskPath = '\Precise Gunplay\'; TaskName = "Ecrans $mode"; Action = $action; Principal = $principal; Settings = $settings; Force = $true }
  # Écrans restés désactivés après un arrêt de Windows en pleine partie : réactivés à l'ouverture de
  # session, que l'app soit lancée ou non. Sans rien à réactiver, la tâche ne fait rien.
  if ($mode -eq 'on') { $params.Trigger = New-ScheduledTaskTrigger -AtLogOn }
  Register-ScheduledTask @params | Out-Null
  # Le compte (sans élévation) peut lire et lancer la tâche, sans pouvoir la modifier.
  $task = $svc.GetFolder('\Precise Gunplay').GetTask("Ecrans $mode")
  try {
    $sd = $task.GetSecurityDescriptor(4)
    $ace = "(A;;FRFX;;;$($me.User.Value))"
    if ($sd -notlike "*$ace*") { $task.SetSecurityDescriptor($sd + $ace, 0) }
  } catch {}
}
"#
    .replace("{B64}", &b64)
}

/// Une seule fenêtre UAC : copie le script dans un dossier que seul un administrateur peut modifier, puis crée
/// les deux tâches planifiées « avec les privilèges les plus élevés ». Les déclencher ensuite ne demande plus
/// d'autorisation.
async fn install_monitors() -> Res<()> {
    let elevated = elevated_install_script(MONITORS_SCRIPT);
    let utf16: Vec<u8> = elevated.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);
    let command = format!(
        "try {{ $p = Start-Process powershell.exe -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList '-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-EncodedCommand','{encoded}'; exit $p.ExitCode }} catch {{ exit 1223 }}"
    );
    let (code, _) = run("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", &command], 0).await;
    if code == 1223 {
        return err("Autorisation refusée.");
    }
    if code != 0 || monitors_installed().await != Some("ready") {
        return err(format!("Installation impossible (code {code})."));
    }
    Ok(())
}

async fn run_monitors_task(mode: &str) -> Res<Value> {
    // Seul un résultat écrit après celui déjà présent compte : le précédent peut dater d'une seconde.
    let previous = read_json(&monitors_result()).map(|v| v.at("at").n()).unwrap_or(0.0);
    let (code, _) = run("schtasks.exe", &["/run", "/tn", &task(mode)], 15000).await;
    if code != 0 {
        return err(format!("Tâche « Ecrans {mode} » introuvable : réautorisez la désactivation des écrans."));
    }
    let mut waited = 0;
    while waited < 60000 {
        sleep(250.0).await;
        waited += 250;
        if let Some(r) = read_json(&monitors_result()) {
            if r.at("mode").s() == mode && r.at("at").n() > previous {
                if r.at("error").truthy() {
                    return err(r.at("error").js_string());
                }
                return Ok(r);
            }
        }
    }
    err("Les écrans ne répondent pas (délai dépassé).")
}

/// Fermeture de session Windows : l'app n'a pas le temps d'attendre un résultat. La tâche est lancée sans suivi,
/// elle vit hors de l'app. Si Windows refuse de créer un processus à ce moment, le déclencheur « à l'ouverture de
/// session » de la tâche prend le relais.
pub fn fire_monitors_on() {
    if !monitors_disabled_by_us() {
        return;
    }
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("schtasks.exe")
        .args(["/run", "/tn", &task("on")])
        .creation_flags(CREATE_NO_WINDOW | 0x0000_0008) // DETACHED_PROCESS
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

// ---------------------------------------------------------------- Journal du jeu (ShooterGame.log)
// VALORANT y écrit chaque changement d'écran : « TransitionToInGame » à l'écran de chargement, « InGame » quand
// il se termine, « Match Ended » à la fin de la partie, « TransitionToMainMenu » en la quittant. Lignes en UTC.
const LOG_CHUNK: u64 = 4 * 1024 * 1024; // un long journal (app lancée en cours de session) se rattrape en quelques ticks

#[derive(Default)]
struct GameLog {
    since: f64, // lignes plus anciennes ignorées (journal d'une session précédente pas encore remplacé)
    head: Option<String>, // première ligne (« Log file open, <date> ») : elle change avec le fichier
    offset: u64,
    rest: Vec<u8>, // ligne pas encore terminée
    flow: Option<String>, // dernier état diffusé par le jeu
    ended: bool,          // « Match Ended » depuis le dernier changement d'état
    caught_up: bool,      // tout le fichier a été lu
}

thread_local! {
    static LOG_LINE: regex_lite::Regex = regex_lite::Regex::new(
        r"(?m)^\[(\d{4})\.(\d\d)\.(\d\d)-(\d\d)\.(\d\d)\.(\d\d):(\d{3})\]\[[^\]]*\](?:LogGameFlowStateManager: .*Broadcasting state changed to (\w+)|LogShooterGameState: Match Ended)"
    ).unwrap();
}

impl GameLog {
    fn new(since: f64) -> Self {
        GameLog { since, ..Default::default() }
    }

    fn reset(&mut self, head: Option<String>) {
        *self = GameLog { since: self.since, head, ..Default::default() };
    }

    /// "loading" | "playing" | "menu", None : aucun état lu (journal absent, illisible ou format changé).
    fn state(&self) -> Option<&'static str> {
        match self.flow.as_deref() {
            Some("InGame") => Some(if self.ended { "menu" } else { "playing" }),
            Some("TransitionToInGame") => Some("loading"),
            Some(_) => Some("menu"),
            None => None,
        }
    }

    fn read(&mut self) {
        let r = (|| -> std::io::Result<()> {
            let mut f = std::fs::File::open(game_log_path())?;
            let size = f.metadata()?.len();
            let mut first = [0u8; 80];
            let n = f.read(&mut first)?;
            let head = String::from_utf8_lossy(&first[..n]).split('\n').next().unwrap_or("").to_string();
            // Au lancement, le jeu renomme l'ancien journal en sauvegarde et en crée un nouveau.
            if Some(&head) != self.head.as_ref() || size < self.offset {
                self.reset(Some(head));
            }
            let len = (size - self.offset).min(LOG_CHUNK);
            if len > 0 {
                f.seek(SeekFrom::Start(self.offset))?;
                let mut buf = vec![0u8; len as usize];
                let got = f.read(&mut buf)?;
                self.offset += got as u64;
                let mut data = std::mem::take(&mut self.rest);
                data.extend_from_slice(&buf[..got]);
                let end = data.iter().rposition(|b| *b == b'\n').map(|i| i + 1).unwrap_or(0);
                self.rest = data[end..].to_vec();
                let text = String::from_utf8_lossy(&data[..end]).into_owned();
                self.parse(&text);
            }
            self.caught_up = self.offset >= size;
            Ok(())
        })();
        if r.is_err() {
            self.caught_up = true; // journal absent : le serveur de jeu prend le relais
        }
    }

    fn parse(&mut self, text: &str) {
        LOG_LINE.with(|re| {
            for m in re.captures_iter(text) {
                let n = |i: usize| m.get(i).map(|x| x.as_str().parse::<i64>().unwrap_or(0)).unwrap_or(0);
                if utc_ms(n(1), n(2), n(3), n(4), n(5), n(6), n(7)) < self.since {
                    continue;
                }
                if let Some(state) = m.get(8) {
                    self.flow = Some(state.as_str().to_string());
                    self.ended = false;
                } else {
                    self.ended = true;
                }
            }
        });
    }
}

// ---------------------------------------------------------------- Gestionnaire
/// État d'une session de jeu, remis à zéro à chaque lancement ou fermeture du jeu.
#[derive(Default)]
struct Game {
    running: bool,
    launcher_seen: bool,
    launcher_at: f64,
    log: GameLog,
    log_state: Option<&'static str>, // dernier état de partie lu dans le journal
    retry_at: f64,                    // changement de résolution raté : nouvel essai à ce moment
    window_seen: bool,
    window_gone: u32,
    ignore_until_exit: bool,
    armed_at: f64,
    next_session: f64,
    last_in_match: Option<bool>,
    core_at: f64,                  // dernière réponse de core-game
    manual: bool,                  // résolution choisie au raccourci, gardée jusqu'au prochain changement d'état
    joined_late: bool,             // jeu déjà là au premier coup d'œil de la surveillance
    oversized: u32,                // ticks où la fenêtre du jeu dépasse l'écran étiré
    game_screen: Option<String>,   // nom GDI de l'écran qui affiche le jeu
    live_mode: Option<i64>,        // mode d'affichage réel de la fenêtre du jeu (0, 1, 2)
    live_mode_seen: (Option<i64>, u32),
    config_written_in_game: bool, // réglages du jeu modifiés pendant qu'il tourne : à relancer
}

pub struct Stretch {
    chain: tokio::sync::Mutex<()>, // les actions (boucle, raccourcis, boutons) passent l'une après l'autre
    timer: RefCell<Option<tokio::task::AbortHandle>>,
    monitors_ready: Cell<bool>,
    monitors_outdated: Cell<bool>,
    hotkeys_on: RefCell<Vec<(String, Shortcut)>>, // raccourcis enregistrés
    hotkeys_failed: RefCell<Vec<String>>,
    hotkeys_paused: Cell<bool>, // saisie d'un nouveau raccourci en cours
    hotkeys_wanted: RefCell<String>,
    screens_off: Cell<usize>,            // écrans désactivés par la dernière tâche « off »
    screens_failed: RefCell<Vec<Value>>, // écrans que la dernière tâche « off » n'a pas pu préparer
    window_issue: RefCell<Option<String>>, // le jeu n'a pas suivi la résolution étirée
    next_step: Cell<f64>,
    ticking: Cell<bool>,
    g: RefCell<Game>,
    res: Cell<Option<&'static str>>, // "native" | "stretched" | None (inconnu)
    phase: Cell<&'static str>,
    stretched_to: RefCell<String>,
    screen_key: RefCell<Option<String>>,
    game_absent_seen: Cell<bool>,
    session_pending: Cell<bool>,
    last_error: RefCell<Option<(String, f64)>>,
}

impl Stretch {
    pub fn new(_data_dir: &Path) -> Self {
        Stretch {
            chain: tokio::sync::Mutex::new(()),
            timer: RefCell::new(None),
            monitors_ready: Cell::new(false),
            monitors_outdated: Cell::new(false),
            hotkeys_on: RefCell::new(vec![]),
            hotkeys_failed: RefCell::new(vec![]),
            hotkeys_paused: Cell::new(false),
            hotkeys_wanted: RefCell::new(String::new()),
            screens_off: Cell::new(0),
            screens_failed: RefCell::new(vec![]),
            window_issue: RefCell::new(None),
            next_step: Cell::new(0.0),
            ticking: Cell::new(false),
            g: RefCell::new(Game::default()),
            res: Cell::new(None),
            phase: Cell::new("off"),
            stretched_to: RefCell::new(String::new()),
            screen_key: RefCell::new(None),
            game_absent_seen: Cell::new(false),
            session_pending: Cell::new(false),
            last_error: RefCell::new(None),
        }
    }

    fn g(&self) -> RefMut<'_, Game> {
        self.g.borrow_mut()
    }

    fn reset_game(&self) {
        *self.g() = Game::default();
    }

    fn timer_on(&self) -> bool {
        self.timer.borrow().is_some()
    }
}

/// Fréquence demandée si elle existe pour cette résolution, sinon la plus élevée disponible.
fn pick_mode(d: &Value, w: f64, h: f64, hz: f64) -> (f64, f64, f64) {
    let want = if hz != 0.0 { hz } else { d.at("hz").n() };
    let same: Vec<f64> = d.at("modes").arr().iter().filter(|m| m.idx(0).n() == w && m.idx(1).n() == h).map(|m| m.idx(2).n()).collect();
    if same.contains(&want) {
        return (w, h, want);
    }
    if let Some(max) = same.iter().copied().reduce(f64::max) {
        return (w, h, max);
    }
    (w, h, if want != 0.0 { want } else { 60.0 })
}

/// Écran choisi, comparé en entier (comme JSON.stringify côté Electron) : identifiant, sortie GDI et nom.
fn screen_key(screen: &Value) -> String {
    serde_json::to_string(screen).unwrap_or_default()
}

impl Ctx {
    fn cfg(&self) -> Value {
        self.settings.stretch()
    }

    /// Jeu lancé (lu sans garder l'emprunt : il ne doit jamais traverser une attente).
    fn game_running(&self) -> bool {
        self.stretch.g.borrow().running
    }

    /// Écran visé : choisi sur la page (identifiant, nom GDI en secours), sinon celui du jeu ou le principal.
    fn display_target(&self) -> (String, String) {
        let sel = self.cfg().at("screen").clone();
        if sel.truthy() {
            let id = if sel.at("id").truthy() { sel.at("id").js_string() } else { "none".into() };
            let gdi = if sel.at("gdi").truthy() { sel.at("gdi").js_string() } else { "-".into() };
            (id, gdi)
        } else {
            ("auto".into(), "-".into())
        }
    }

    async fn screen(&self) -> Res<Value> {
        let (want, gdi) = self.display_target();
        dcall(move || display::display(&want, &gdi)).await
    }

    async fn exclusive<T, F: std::future::Future<Output = T>>(&self, f: F) -> T {
        let _turn = self.stretch.chain.lock().await;
        f.await
    }

    fn stretch_emit(&self) {
        self.emit("stretch", self.stretch_status());
    }

    fn stretch_status(&self) -> Value {
        let c = self.cfg();
        let s = &self.stretch;
        let (armed_at, from_log, game_screen) = {
            let g = s.g.borrow();
            (g.armed_at, g.log.state().is_some(), g.game_screen.clone())
        };
        json!({
            "enabled": c.at("enabled"),
            "phase": s.phase.get(),
            // Partie suivie par le journal : passage à la fin du chargement, sans compte à rebours.
            "switchAt": if s.phase.get() == "armed" && armed_at != 0.0 { num(armed_at + FALLBACK_DELAY_MS) } else { Value::Null },
            "fromLog": from_log,
            "res": s.res.get(),
            "width": c.at("width"),
            "height": c.at("height"),
            "native": c.at("native"),
            "monitors": c.at("monitors").truthy() && s.monitors_ready.get(),
            "monitorsReady": s.monitors_ready.get(),
            "monitorsOutdated": s.monitors_outdated.get(),
            "hotkeys": c.at("hotkeys"),
            "hotkeysFailed": *s.hotkeys_failed.borrow(),
            "screensOff": s.screens_off.get(),
            "screen": c.at("screen"),
            "gameScreen": game_screen,
            "problems": self.stretch_problems(),
        })
    }

    /// Ce qui empêche la résolution étirée de bien marcher, avec quoi faire. `action` : bouton de la page.
    fn stretch_problems(&self) -> Vec<Value> {
        let c = self.cfg();
        if !c.at("enabled").truthy() {
            return vec![];
        }
        let s = &self.stretch;
        let monitors = c.at("monitors").truthy();
        let mut list = vec![];
        if monitors && !s.monitors_ready.get() {
            list.push(json!({ "text": "Autorisation Windows manquante. Sans elle, VALORANT garde sa résolution et n’affiche qu’une partie de l’image.", "action": "install", "label": "Autoriser" }));
        } else if monitors && s.monitors_outdated.get() {
            list.push(json!({ "text": "Autorisation Windows à renouveler pour cette version. L’ancienne fonctionne encore.", "action": "install", "label": "Renouveler" }));
        }
        if !monitors {
            list.push(json!({ "text": "Écrans en mode générique désactivés. VALORANT risque de garder sa résolution et de n’afficher qu’une partie de l’image.", "action": "monitors", "label": "Réactiver" }));
        }
        let failed = s.screens_failed.borrow().iter().map(|x| x.js_string()).collect::<Vec<_>>();
        if !failed.is_empty() {
            list.push(json!({ "text": format!("Écran pas passé en mode générique : {}. Fermez VALORANT et relancez-le.", failed.join(", ")) }));
        }
        let (running, joined_late, game_screen) = {
            let g = s.g.borrow();
            (g.running, g.joined_late, g.game_screen.clone())
        };
        if running && joined_late && monitors {
            list.push(json!({ "text": "VALORANT a été lancé avant Precise Gunplay. Fermez le jeu et relancez-le, l’app restant ouverte." }));
        }
        if let Some(game) = self.game_config_problem() {
            list.push(game);
        }
        let screen = c.at("screen");
        if screen.truthy() && game_screen.is_some() && screen.at("gdi").as_str() != game_screen.as_deref() {
            list.push(json!({ "text": "VALORANT s’affiche sur un autre écran que celui choisi.", "action": "screen-auto", "label": "Viser l’écran du jeu" }));
        }
        if let Some(issue) = s.window_issue.borrow().clone() {
            list.push(json!({ "text": issue }));
        }
        list
    }

    /// Réglages de VALORANT : ceux de ses fichiers et, jeu lancé, le mode réel de sa fenêtre. Le jeu ne relit ses
    /// fichiers qu'au démarrage : corrigés pendant qu'il tourne, il faut le relancer.
    fn game_config_problem(&self) -> Option<Value> {
        let cfg = game_config_state();
        let f = cfg.as_ref().map(|c| &c.effective);
        let mode_name = |m: i64| if m == 0 { "plein écran" } else { "fenêtré" };
        let (running, live_mode, written) = {
            let g = self.stretch.g.borrow();
            (g.running, g.live_mode, g.config_written_in_game)
        };
        let then = if running { " Après correction, relancez le jeu." } else { "" };
        if let Some(m) = f.and_then(|f| f.mode).filter(|m| *m != 1) {
            return Some(json!({ "text": format!("VALORANT est réglé en mode {} : il garde sa propre résolution et n’affiche qu’une partie de l’image. La résolution étirée demande le plein écran fenêtré.{then}", mode_name(m)), "action": "lock", "label": "Régler VALORANT" }));
        }
        if f.map(|f| f.letterbox).unwrap_or(false) {
            return Some(json!({ "text": format!("Format d’image de VALORANT en Boîte aux lettres : l’image garde des bandes noires au lieu d’être étirée.{then}"), "action": "lock", "label": "Régler VALORANT" }));
        }
        if !running {
            return None;
        }
        if let Some(m) = live_mode.filter(|m| *m != 1) {
            return Some(json!({ "text": format!("VALORANT tourne en mode {} alors que ses réglages demandent le plein écran fenêtré. Relancez le jeu pour qu’il les reprenne.", mode_name(m)) }));
        }
        if written {
            return Some(json!({ "text": "Réglages de VALORANT corrigés pendant que le jeu tournait. Relancez-le pour qu’il les applique." }));
        }
        None
    }

    fn set_phase(&self, phase: &'static str) {
        self.stretch.phase.set(phase);
        self.stretch_emit();
    }

    /// La boucle réessaie toutes les 2 s : une même erreur n'est signalée qu'une fois par minute.
    fn notify(&self, message: &str, kind: &str) {
        if kind == "error" {
            let mut last = self.stretch.last_error.borrow_mut();
            if let Some((m, at)) = last.as_ref() {
                if m == message && now_ms() - at < 60000.0 {
                    return;
                }
            }
            *last = Some((message.to_string(), now_ms()));
        }
        self.emit("stretch-event", json!({ "type": kind, "message": message }));
    }

    /// Écran principal, modes disponibles, état des réglages : pour la page de l'interface.
    pub async fn stretch_info(self: &Rc<Self>) -> Res<Value> {
        let display = match self.screen().await {
            Ok(v) => v,
            Err(e) => json!({ "error": e.msg }),
        };
        let screens = dcall(|| Ok(display::screens())).await.ok().map(|v| v.at("list").clone());
        let config_locked = game_config_state().map(|s| s.locked);
        self.check_monitors().await;
        let mut out = self.stretch_status();
        out["display"] = display;
        if let Some(s) = screens {
            out["screens"] = s;
        }
        out["configLocked"] = opt(config_locked);
        Ok(out)
    }

    async fn check_monitors(&self) {
        let state = monitors_installed().await;
        self.stretch.monitors_ready.set(state.is_some());
        self.stretch.monitors_outdated.set(state == Some("outdated"));
    }

    pub fn stretch_start(self: &Rc<Self>) {
        let me = self.clone();
        tokio::task::spawn_local(async move {
            me.check_monitors().await;
            // Récupération après un arrêt brutal : écrans restés désactivés ou résolution étirée résiduelle.
            let r = if me.cfg().at("enabled").truthy() || monitors_disabled_by_us() {
                me.exclusive(me.recover()).await
            } else {
                me.exclusive(me.recover_resolution()).await
            };
            if let Err(e) = r {
                me.notify(&e.msg, "error");
            }
            me.stretch_configure();
        });
    }

    fn spawn_exclusive<F>(self: &Rc<Self>, f: impl FnOnce(Rc<Self>) -> F + 'static)
    where
        F: std::future::Future<Output = Res<()>> + 'static,
    {
        let me = self.clone();
        tokio::task::spawn_local(async move {
            let r = me.exclusive(f(me.clone())).await;
            if let Err(e) = r {
                me.notify(&e.msg, "error");
            }
        });
    }

    pub fn stretch_configure(self: &Rc<Self>) {
        let c = self.cfg();
        let on = c.at("enabled").truthy();
        let s = &self.stretch;
        // Autre écran choisi : l'ancien revient en native, la résolution native du nouveau est relevée.
        let screen_key = screen_key(c.at("screen"));
        let previous = s.screen_key.replace(Some(screen_key.clone()));
        if previous.is_some() && previous.as_deref() != Some(screen_key.as_str()) {
            self.spawn_exclusive(|me| async move { me.switch_screen().await });
        }
        if on && !s.timer_on() {
            self.reset_game_and_log();
            s.game_absent_seen.set(false); // jeu pas encore vu absent depuis le début de la surveillance
            self.maintain_game_config();
            self.spawn_exclusive(|me| async move {
                let _ = me.capture_native().await;
                Ok(())
            });
            let me = self.clone();
            let handle = tokio::task::spawn_local(async move {
                let mut tick = tokio::time::interval(Duration::from_millis(TICK_MS as u64));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                tick.tick().await;
                loop {
                    tick.tick().await;
                    me.tick();
                }
            });
            *s.timer.borrow_mut() = Some(handle.abort_handle());
            if !s.hotkeys_paused.get() {
                self.register_hotkeys();
            }
            self.set_phase("idle");
        } else if !on && s.timer_on() {
            if let Some(t) = s.timer.borrow_mut().take() {
                t.abort();
            }
            if !s.hotkeys_paused.get() {
                self.register_hotkeys();
            }
            self.spawn_exclusive(|me| async move { me.restore().await });
            s.reset_game();
            // Fonction coupée : le jeu peut de nouveau enregistrer ses réglages.
            if c.at("gameConfig").truthy() {
                let _ = set_game_config_lock(false);
            }
            self.set_phase("off");
        } else {
            self.sync_hotkeys();
            // Nouvelle résolution choisie pendant que l'écran est étiré : appliquée tout de suite.
            let target = format!("{}x{}", c.at("width").js_string(), c.at("height").js_string());
            if on && s.res.get() == Some("stretched") && *s.stretched_to.borrow() != target {
                self.spawn_exclusive(|me| async move {
                    if me.stretch.res.get() == Some("stretched") {
                        me.apply_stretched().await?;
                    }
                    Ok(())
                });
            }
            self.stretch_emit();
        }
    }

    fn reset_game_and_log(&self) {
        self.stretch.reset_game();
    }

    async fn switch_screen(self: &Rc<Self>) -> Res<()> {
        let n = self.cfg().at("native").clone();
        if self.stretch.res.get() == Some("stretched") && n.at("gdi").truthy() {
            let (gdi, w, h, hz) = (n.at("gdi").js_string(), n.at("w").n() as u32, n.at("h").n() as u32, n.at("hz").n() as u32);
            dcall(move || display::apply(&gdi, w, h, hz, false)).await?;
            self.stretch.res.set(Some("native"));
            self.sync_hotkeys();
        }
        self.capture_native().await?;
        self.stretch_emit();
        Ok(())
    }

    // Raccourcis globaux. La bascule n'est prise que fonction activée. « Tout restaurer » l'est aussi fonction
    // coupée, tant qu'il reste quelque chose à restaurer : avec un seul écran devenu illisible, c'est le seul
    // moyen de s'en sortir. Le reste du temps, la combinaison est laissée aux autres applications.
    fn native_hotkey_needed(&self) -> bool {
        self.stretch.timer_on() || self.stretch.res.get() == Some("stretched") || monitors_disabled_by_us()
    }

    fn hotkeys_signature(&self) -> String {
        let keys = self.cfg().at("hotkeys").clone();
        let values: Vec<String> = keys.as_object().map(|o| o.values().map(|v| v.js_string()).collect()).unwrap_or_default();
        format!("{}|{}", values.join(","), self.native_hotkey_needed())
    }

    /// À appeler après tout changement de l'état de l'écran : prend ou rend « Tout restaurer » au besoin.
    fn sync_hotkeys(self: &Rc<Self>) {
        if !self.stretch.hotkeys_paused.get() && self.hotkeys_signature() != *self.stretch.hotkeys_wanted.borrow() {
            self.register_hotkeys();
        }
    }

    fn register_hotkeys(self: &Rc<Self>) {
        self.unregister_hotkeys();
        let keys = self.cfg().at("hotkeys").clone();
        let gs = self.app.global_shortcut();
        for (name, accel) in keys.as_object().cloned().unwrap_or_default() {
            if name == "toggle" && !self.stretch.timer_on() {
                continue;
            }
            if name == "native" && !self.native_hotkey_needed() {
                continue;
            }
            let shortcut = accel.as_str().and_then(|a| a.parse::<Shortcut>().ok());
            match shortcut.filter(|s| gs.register(*s).is_ok()) {
                Some(s) => self.stretch.hotkeys_on.borrow_mut().push((name, s)),
                None => self.stretch.hotkeys_failed.borrow_mut().push(name),
            }
        }
        *self.stretch.hotkeys_wanted.borrow_mut() = self.hotkeys_signature();
        if !self.stretch.hotkeys_failed.borrow().is_empty() {
            self.notify("Raccourci déjà utilisé par une autre application : choisissez-en un autre.", "error");
        }
    }

    /// Pendant la saisie d'un raccourci sur la page, les raccourcis actuels ne doivent pas agir.
    pub fn stretch_pause_hotkeys(self: &Rc<Self>, paused: bool) {
        self.stretch.hotkeys_paused.set(paused);
        if paused {
            self.unregister_hotkeys();
        } else {
            self.register_hotkeys();
        }
        self.stretch_emit();
    }

    fn unregister_hotkeys(&self) {
        let gs = self.app.global_shortcut();
        for (_, s) in self.stretch.hotkeys_on.borrow_mut().drain(..) {
            let _ = gs.unregister(s);
        }
        if !self.stretch.hotkeys_paused.get() {
            self.stretch.hotkeys_failed.borrow_mut().clear();
        }
        self.stretch.hotkeys_wanted.borrow_mut().clear();
    }

    /// Raccourci global pressé (identifiant du raccourci).
    pub fn stretch_hotkey(self: &Rc<Self>, id: &str) {
        let name = self.stretch.hotkeys_on.borrow().iter().find(|(_, s)| s.id().to_string() == id).map(|(n, _)| n.clone());
        let me = self.clone();
        match name.as_deref() {
            Some("toggle") => {
                tokio::task::spawn_local(async move {
                    if let Err(e) = me.stretch_toggle().await {
                        me.notify(&e.msg, "error");
                    }
                });
            }
            Some("native") => {
                tokio::task::spawn_local(async move {
                    if let Err(e) = me.force_native().await {
                        me.notify(&e.msg, "error");
                    }
                });
            }
            _ => {}
        }
    }

    async fn recover(self: &Rc<Self>) -> Res<()> {
        let p = dcall(|| Ok(display::procs(&[LAUNCHER, GAME]))).await?;
        let c = self.cfg();
        if p.at("run").arr().iter().any(|x| x.truthy()) {
            // Jeu déjà lancé (app relancée en pleine session) : la boucle prend le relais, en sachant si l'écran
            // est resté étiré. Sans cela, elle ne le remettrait jamais en native.
            if let Ok(d) = self.screen().await {
                if c.at("native").truthy() && d.at("w") == c.at("width") && d.at("h") == c.at("height") {
                    self.stretch.res.set(Some("stretched"));
                }
            }
            return Ok(());
        }
        self.enable_monitors().await?;
        let d = self.screen().await?;
        if c.at("native").truthy() && d.at("w") == c.at("width") && d.at("h") == c.at("height") {
            self.apply_native(self.game_running()).await?;
        }
        Ok(())
    }

    /// Fonction coupée : l'écran a pu rester étiré (app fermée de force pendant un essai, retour en native
    /// échoué). Un seul relevé au démarrage. Sans résolution native connue, l'app n'a jamais étiré l'écran.
    async fn recover_resolution(self: &Rc<Self>) -> Res<()> {
        let c = self.cfg();
        if !c.at("native").truthy() {
            return Ok(());
        }
        let d = self.screen().await?;
        if d.at("w") != c.at("width") || d.at("h") != c.at("height") {
            return Ok(());
        }
        self.stretch.res.set(Some("stretched")); // si le retour en native échoue, « Tout restaurer » reste pris
        self.apply_native(false).await // false : fonction coupée, aucun écran à repasser en générique
    }

    /// Résolution native = mode actuel de l'écran, tant qu'il n'est pas déjà étiré.
    async fn capture_native(self: &Rc<Self>) -> Res<()> {
        let d = self.screen().await?;
        let c = self.cfg();
        if d.at("w") == c.at("width") && d.at("h") == c.at("height") {
            return Ok(());
        }
        let n = c.at("native");
        if !n.truthy() || n.at("w") != d.at("w") || n.at("h") != d.at("h") || n.at("hz") != d.at("hz") || n.at("gdi") != d.at("gdi") {
            self.settings.update(&json!({ "stretch": { "native": { "w": d.at("w"), "h": d.at("h"), "hz": d.at("hz"), "gdi": d.at("gdi") } } }));
            self.stretch_emit();
        }
        Ok(())
    }

    fn tick(self: &Rc<Self>) {
        let s = &self.stretch;
        if s.ticking.get() || now_ms() < s.next_step.get() {
            return;
        }
        s.ticking.set(true);
        let me = self.clone();
        tokio::task::spawn_local(async move {
            let r = me.exclusive(me.step()).await;
            if let Err(e) = r {
                me.notify(&e.msg, "error");
            }
            let s = &me.stretch;
            s.ticking.set(false);
            let watching = {
                let g = s.g.borrow();
                g.running || g.launcher_seen || g.ignore_until_exit
            };
            s.next_step.set(if watching { 0.0 } else { now_ms() + IDLE_STEP_MS - TICK_MS });
        });
    }

    async fn step(self: &Rc<Self>) -> Res<()> {
        if !self.stretch.timer_on() {
            return Ok(());
        }
        let s = &self.stretch;
        let p = dcall(|| Ok(display::procs(&[LAUNCHER, GAME]))).await?;
        let launcher = p.at("run").idx(0).truthy();
        let game = p.at("run").idx(1).truthy();
        let window = p.at("window").truthy();
        if !game {
            s.game_absent_seen.set(true);
        }

        if game {
            if window {
                let changed_screen = {
                    let mut g = s.g();
                    g.window_seen = true;
                    g.window_gone = 0;
                    let screen = p.at("screen").as_str().filter(|x| !x.is_empty()).map(str::to_string);
                    if screen.is_some() && screen != g.game_screen {
                        g.game_screen = screen;
                        true
                    } else {
                        false
                    }
                };
                if changed_screen {
                    self.stretch_emit();
                }
                if let Some(m) = p.at("mode").as_i64() {
                    self.track_live_mode(m);
                }
            }
            let (running, ignore) = {
                let g = s.g.borrow();
                (g.running, g.ignore_until_exit)
            };
            if running {
                // La fenêtre se ferme avant le processus (qui reste ~15-20 s) : on restaure sans l'attendre.
                let gone = {
                    let mut g = s.g();
                    if g.window_seen && !window {
                        g.window_gone += 1;
                        g.window_gone >= 3
                    } else {
                        false
                    }
                };
                if gone {
                    let r = self.restore_after_game().await;
                    s.reset_game();
                    s.g().ignore_until_exit = true;
                    r?;
                }
            } else if !ignore {
                let (prepared, launcher_at) = {
                    let g = s.g.borrow();
                    (g.launcher_seen, g.launcher_at) // lanceur déjà vu : résolution native déjà relevée
                };
                let started_at = (if launcher_at != 0.0 { launcher_at } else { now_ms() }) - 10000.0;
                s.reset_game();
                {
                    let mut g = s.g();
                    g.running = true;
                    // Lancé avant l'app seulement s'il était déjà là au premier relevé : le lanceur démarre le jeu
                    // en une fraction de seconde, il peut ne jamais être vu seul.
                    g.joined_late = !s.game_absent_seen.get();
                    // Jeu lancé sous nos yeux : le journal d'avant son lancement ne compte pas.
                    g.log = GameLog::new(if g.joined_late { 0.0 } else { started_at });
                }
                self.set_phase("game");
                if !prepared {
                    self.capture_native().await?;
                }
                self.disable_monitors().await?;
            }
        } else {
            // Après la restauration, le lanceur peut survivre quelques secondes au jeu : ce n'est pas un nouveau lancement.
            if !launcher {
                s.g().ignore_until_exit = false;
            }
            let (running, launcher_seen, ignore) = {
                let g = s.g.borrow();
                (g.running, g.launcher_seen, g.ignore_until_exit)
            };
            if launcher {
                if !launcher_seen && !running && !ignore {
                    {
                        let mut g = s.g();
                        g.launcher_seen = true;
                        g.launcher_at = now_ms();
                    }
                    self.set_phase("launching");
                    self.maintain_game_config(); // avant que le jeu ne lise ses réglages
                    self.capture_native().await?;
                    self.disable_monitors().await?;
                }
            } else if running || launcher_seen {
                let r = self.restore_after_game().await;
                s.reset_game();
                r?;
            }
        }

        let running = s.g.borrow().running;
        if running && s.res.get() == Some("stretched") {
            self.check_game_window(&p).await?;
        } else {
            s.g().oversized = 0;
        }

        if !running {
            return Ok(());
        }
        let state = {
            let mut g = s.g();
            g.log.read();
            if !g.log.caught_up {
                return Ok(()); // journal en cours de rattrapage : son état n'est pas encore le dernier
            }
            g.log.state()
        };
        if let Some(state) = state {
            self.follow_log(state).await?;
        } else if now_ms() >= s.g.borrow().next_session {
            s.g().next_session = now_ms() + SESSION_MS;
            self.poll_session().await?;
        }
        Ok(())
    }

    /// État lu dans le journal à chaque tick : étirée dès la fin de l'écran de chargement, native dès la fin de la
    /// partie ou en la quittant. Ni délai ni requête à Riot.
    async fn follow_log(self: &Rc<Self>, state: &'static str) -> Res<()> {
        let s = &self.stretch;
        let (retry_at, manual) = {
            let mut g = s.g();
            if Some(state) != g.log_state {
                // Premier état lu : un choix fait au raccourci avant est gardé.
                if g.log_state.is_some() {
                    g.manual = false;
                }
                g.log_state = Some(state);
                g.armed_at = 0.0;
                g.retry_at = 0.0;
            }
            (g.retry_at, g.manual)
        };
        if now_ms() < retry_at {
            return Ok(());
        }
        let r = if state == "playing" {
            if !manual && s.res.get() != Some("stretched") {
                self.apply_stretched().await
            } else {
                Ok(())
            }
        } else if !manual && s.res.get() == Some("stretched") {
            self.apply_native(self.game_running()).await
        } else {
            Ok(())
        };
        if let Err(e) = r {
            s.g().retry_at = now_ms() + SESSION_MS; // pas un essai par tick
            return Err(e);
        }
        let phase = match state {
            "playing" => "stretched",
            "loading" => "armed",
            _ => "game",
        };
        if s.phase.get() != phase {
            self.set_phase(phase);
        }
        Ok(())
    }

    /// Mode retenu quand il reste le même 2 s : au démarrage, la fenêtre du jeu change de style.
    fn track_live_mode(&self, mode: i64) {
        let changed = {
            let mut g = self.stretch.g();
            if g.live_mode_seen.0 == Some(mode) {
                g.live_mode_seen.1 += 1;
            } else {
                g.live_mode_seen = (Some(mode), 1);
            }
            if g.live_mode_seen.1 as f64 >= 2000.0 / TICK_MS && g.live_mode != Some(mode) {
                g.live_mode = Some(mode);
                true
            } else {
                false
            }
        };
        if changed {
            self.stretch_emit();
        }
    }

    /// Réglage automatique de VALORANT : à l'activation, au lancement du jeu et après lui, un fichier apparu depuis
    /// (autre compte) ou réécrit est remis en ordre, sans attendre de clic.
    fn maintain_game_config(&self) {
        let c = self.cfg();
        if !c.at("enabled").truthy() || !c.at("gameConfig").truthy() {
            return;
        }
        if let Some(cfg) = game_config_state() {
            if !cfg.locked && set_game_config_lock(true).unwrap_or(false) {
                self.stretch_emit();
            }
        }
    }

    /// Fenêtre du jeu restée plus grande que l'écran étiré : on ne voit qu'une partie de l'image (écran pas en mode
    /// générique, jeu lancé avant l'app). Après 3 s sans qu'elle suive, retour en native.
    async fn check_game_window(self: &Rc<Self>, p: &Value) -> Res<()> {
        let c = self.cfg();
        let s = &self.stretch;
        let (ww, wh) = (p.at("ww").n(), p.at("wh").n());
        if ww == 0.0 || (ww <= c.at("width").n() + 8.0 && wh <= c.at("height").n() + 8.0) {
            s.g().oversized = 0;
            if ww != 0.0 && s.window_issue.borrow().is_some() {
                *s.window_issue.borrow_mut() = None;
                self.stretch_emit();
            }
            return Ok(());
        }
        let n = {
            let mut g = s.g();
            g.oversized += 1;
            g.oversized
        };
        if (n as f64) < 3000.0 / TICK_MS {
            return Ok(());
        }
        s.g().oversized = 0;
        self.apply_native(self.game_running()).await?;
        let (live_mode, joined_late) = {
            let mut g = s.g();
            g.manual = true; // pas de nouvel essai avant le prochain changement d'état
            (g.live_mode, g.joined_late)
        };
        let cause = if live_mode.is_some() && live_mode != Some(1) {
            "Il n’est pas en plein écran fenêtré : réglez-le puis relancez le jeu."
        } else if joined_late || s.screens_off.get() == 0 {
            if c.at("monitors").truthy() && s.monitors_ready.get() {
                "Fermez-le puis relancez-le avec Precise Gunplay ouvert."
            } else {
                "Activez « Écrans en mode générique pendant le jeu » dans les réglages avancés, puis relancez le jeu."
            }
        } else {
            "Relancez le jeu. Si cela se reproduit, activez la mise à l’échelle de la carte graphique en plein écran (« Plein panneau » chez AMD)."
        };
        *s.window_issue.borrow_mut() = Some(format!("VALORANT n’a pas suivi la résolution étirée à la dernière partie. {cause}"));
        self.notify(&format!("VALORANT n’a pas suivi la résolution étirée : retour en native. {cause}"), "error");
        self.stretch_emit();
        Ok(())
    }

    /// Journal illisible seulement. GET core-game : MatchID = en partie, 404 = pas en partie. S'il ne répond pas
    /// (limite Riot, réseau), la présence du client Riot prend le relais. Sans aucune réponse : on n'agit pas.
    async fn poll_session(self: &Rc<Self>) -> Res<()> {
        if !self.client.connected() {
            return Ok(());
        }
        let s = &self.stretch;
        let mut in_match: Option<bool> = None;
        if !s.session_pending.get() && self.client.rate_limited_until("/core-game").is_none() {
            // Une requête freinée par Riot (429, nouvelles tentatives) ne doit pas bloquer la boucle : au-delà de
            // 5 s on passe, la requête finit seule et aucune autre n'est lancée entre-temps.
            s.session_pending.set(true);
            let me = self.clone();
            let (tx, rx) = tokio::sync::oneshot::channel();
            tokio::task::spawn_local(async move {
                let r = me.client.get_coregame_player().await;
                me.stretch.session_pending.set(false);
                let _ = tx.send(r);
            });
            if let Ok(Ok(Ok(core))) = tokio::time::timeout(Duration::from_millis(5000), rx).await {
                in_match = Some(core.at("MatchID").truthy());
                s.g().core_at = now_ms();
            }
        }
        if in_match.is_none() {
            in_match = self.presence_in_match().await;
            // Juste après une réponse de core-game, la présence en retard ne le contredit pas : on garde son état.
            let g = s.g.borrow();
            if in_match.is_some() && g.last_in_match.is_some() && now_ms() - g.core_at < PRESENCE_TRUST_MS {
                in_match = g.last_in_match;
            }
        }
        let Some(in_match) = in_match else { return Ok(()) };
        let (first_state, armed_at, manual, joined_late) = {
            let mut g = s.g();
            let first = g.last_in_match.is_none();
            if Some(in_match) != g.last_in_match {
                // Premier état connu : un choix fait au raccourci avant la première réponse est gardé.
                if !first {
                    g.manual = false;
                }
                g.last_in_match = Some(in_match);
            }
            (first, g.armed_at, g.manual, g.joined_late)
        };
        if in_match {
            let mut armed_at = armed_at;
            if armed_at == 0.0 {
                // Jeu déjà lancé quand l'app l'a vu et déjà en partie au premier état connu : le chargement est
                // passé depuis longtemps, pas de délai.
                armed_at = if first_state && joined_late { now_ms() - FALLBACK_DELAY_MS } else { now_ms() };
                s.g().armed_at = armed_at;
                self.set_phase("armed");
            }
            if !manual && s.res.get() != Some("stretched") && now_ms() - armed_at >= FALLBACK_DELAY_MS {
                self.apply_stretched().await?;
            }
            return Ok(());
        }
        if armed_at != 0.0 {
            s.g().armed_at = 0.0;
        }
        if s.res.get() == Some("stretched") && !manual {
            self.apply_native(self.game_running()).await?;
        }
        if s.phase.get() != "game" {
            self.set_phase("game");
        }
        Ok(())
    }

    /// Présence de notre compte dans le client Riot (API locale, sans limite) : MENUS, PREGAME ou INGAME.
    async fn presence_in_match(&self) -> Option<bool> {
        let pr = tokio::select! {
            r = self.client.get_presences() => r.ok()?,
            _ = sleep(3000.0) => Value::Null,
        };
        let d = my_presence(&pr, &self.client.puuid_s());
        let lp = d.at("sessionLoopState").or(d.at("matchPresenceData").at("sessionLoopState"));
        lp.truthy().then(|| lp.s() == "INGAME")
    }

    async fn apply_mode(&self, w: f64, h: f64, hz: f64) -> Res<(f64, f64, f64)> {
        let d = self.screen().await?;
        let m = pick_mode(&d, w, h, hz);
        if d.at("w").n() != m.0 || d.at("h").n() != m.1 || d.at("hz").n() != m.2 {
            let gdi = d.at("gdi").js_string();
            dcall(move || display::apply(&gdi, m.0 as u32, m.1 as u32, m.2 as u32, false)).await?;
        }
        Ok(m)
    }

    /// Résolution saisie à la main : le pilote doit la connaître. Carte AMD : elle est créée au besoin ; autre
    /// carte : marche à suivre dans son panneau. L'affichage n'est pas changé.
    pub async fn stretch_check_mode(self: &Rc<Self>, w: i32, h: i32) -> Res<Value> {
        // Étapes courtes, chacune à son tour dans la file : la boucle et les raccourcis passent entre deux.
        let d = self.exclusive(self.screen()).await?;
        let n = if self.cfg().at("native").truthy() { self.cfg().at("native").clone() } else { d.clone() };
        let gdi = d.at("gdi").js_string();
        let nhz = n.at("hz").n() as u32;
        let accepted = || {
            let gdi = gdi.clone();
            async move { self.exclusive(dcall(move || display::apply(&gdi, w as u32, h as u32, nhz, true))).await.is_ok() }
        };
        let gpu = d.at("gpu").s().to_lowercase();
        // Carte AMD : mise à l'échelle GPU d'abord. Le pilote propose alors la résolution en mode agrandi (l'écran
        // garde sa native) : une résolution personnalisée n'est créée que s'il ne la propose toujours pas.
        if gpu.contains("amd") || gpu.contains("radeon") {
            let g = gdi.clone();
            let r = self.exclusive(dcall(move || display::amd_scale(&g))).await.unwrap_or(Value::Null);
            if r.at("changed").truthy() {
                sleep(1500.0).await; // le pilote réinitialise l'affichage
            }
        }
        if accepted().await {
            return Ok(Value::Null);
        }
        let (nw, nh) = (n.at("w").n(), n.at("h").n());
        if w as f64 > nw || h as f64 > nh {
            return err(format!("Choisissez une résolution jusqu’à {} × {}.", n.at("w").js_string(), n.at("h").js_string()));
        }
        // La nouvelle résolution reprend le mode actuel de l'écran : il doit être le mode natif.
        if d.at("w") != n.at("w") || d.at("h") != n.at("h") || d.at("hz") != n.at("hz") {
            return err(format!(
                "Repassez l’écran en {} × {} à {} Hz (Tout restaurer), puis validez de nouveau.",
                n.at("w").js_string(),
                n.at("h").js_string(),
                n.at("hz").js_string()
            ));
        }
        let g = gdi.clone();
        let amd = match self.exclusive(dcall(move || display::amd_mode(&g, w, h))).await {
            Ok(v) => v,
            Err(e) => json!({ "failed": e.msg }),
        };
        if amd.at("ok").truthy() {
            for _ in 0..10 {
                if accepted().await {
                    return Ok(Value::Null);
                }
                sleep(500.0).await; // le pilote met à jour sa liste de modes
            }
        }
        if amd.at("failed").truthy() {
            return err(amd.at("failed").js_string());
        }
        if gpu.contains("nvidia") {
            return err(format!("{w} × {h} n’existe pas pour cet écran. Créez-la dans le Panneau de configuration NVIDIA : Modifier la résolution, Personnaliser, Créer une résolution personnalisée. Validez-la ensuite ici."));
        }
        err(format!("{w} × {h} n’existe pas pour cet écran. Créez-la comme résolution personnalisée dans le logiciel de la carte graphique, puis validez-la ici."))
    }

    async fn apply_stretched(self: &Rc<Self>) -> Res<()> {
        let c = self.cfg();
        let (w, h) = (c.at("width").n(), c.at("height").n());
        if w == 0.0 || h == 0.0 {
            return err("Choisissez une résolution étirée.");
        }
        self.ensure_gpu_scaling().await?;
        self.apply_mode(w, h, 0.0).await?; // 0 = garder la fréquence actuelle
        self.stretch.res.set(Some("stretched"));
        self.sync_hotkeys();
        *self.stretch.stretched_to.borrow_mut() = format!("{}x{}", c.at("width").js_string(), c.at("height").js_string());
        if self.stretch.phase.get() == "armed" {
            self.set_phase("stretched");
        } else {
            self.stretch_emit();
        }
        Ok(())
    }

    /// Carte AMD : mise à l'échelle GPU en plein écran, sinon l'écran reçoit le signal étiré et beaucoup
    /// l'affichent mal (image figée, artefacts). Un échec n'empêche pas l'étirement.
    async fn ensure_gpu_scaling(&self) -> Res<()> {
        let d = self.screen().await?;
        let gpu = d.at("gpu").s().to_lowercase();
        if !gpu.contains("amd") && !gpu.contains("radeon") {
            return Ok(());
        }
        let gdi = d.at("gdi").js_string();
        let r = match dcall(move || display::amd_scale(&gdi)).await {
            Ok(v) => v,
            Err(e) => json!({ "failed": e.msg }),
        };
        if r.at("failed").truthy() {
            self.notify(&format!("Mise à l’échelle GPU non activée : {}", r.at("failed").js_string()), "error");
        }
        if r.at("changed").truthy() {
            sleep(1500.0).await; // le pilote réinitialise l'affichage
        }
        Ok(())
    }

    /// Écrans en mode générique : le pilote refuse de remonter à la résolution native (code -2 ou -5). Réactivés,
    /// ils reprennent d'eux-mêmes leur mode enregistré, le natif ; jeu lancé, ils repassent ensuite en mode
    /// générique pour la prochaine partie. Mode natif absent de la liste alors que l'app n'a rien désactivé :
    /// on attend qu'il revienne. `regeneric` : jeu lancé (valeur par défaut en JavaScript).
    async fn apply_native(self: &Rc<Self>, regeneric: bool) -> Res<()> {
        let n = self.cfg().at("native").clone();
        if !n.truthy() {
            return err("Résolution native inconnue.");
        }
        let (w, h, hz) = (n.at("w").n(), n.at("h").n(), n.at("hz").n());
        if let Err(e) = self.apply_mode(w, h, hz).await {
            let ours = monitors_disabled_by_us();
            if ours {
                self.enable_monitors().await?;
            } else if self.lists_mode(&n).await == Some("exact") {
                return Err(e); // mode connu mais refusé : réessayer n'y changerait rien
            }
            if self.wait_for_mode(&n).await.is_none() {
                return err(format!(
                    "L’écran ne propose plus {} × {} : il est sans doute resté en mode générique. Réactivez-le dans le Gestionnaire de périphériques, rubrique Moniteurs.",
                    n.at("w").js_string(),
                    n.at("h").js_string()
                ));
            }
            // Liste des modes revenue avant que le pilote ne les accepte : quelques essais de plus (2 s).
            let mut i = 0;
            loop {
                match self.apply_mode(w, h, hz).await {
                    Ok(_) => break,
                    Err(e2) => {
                        if i >= 3 {
                            return Err(e2);
                        }
                        sleep(500.0).await;
                    }
                }
                i += 1;
            }
            if regeneric {
                self.disable_monitors().await?;
            }
        }
        self.stretch.res.set(Some("native"));
        self.sync_hotkeys();
        self.stretch_emit();
        Ok(())
    }

    /// "exact" : le mode natif est dans la liste de l'écran ; "size" : la résolution seule (autre fréquence) ;
    /// None : absente, ou écran illisible pendant une reconfiguration.
    async fn lists_mode(&self, n: &Value) -> Option<&'static str> {
        let d = self.screen().await.ok()?;
        let same: Vec<&Value> = d.at("modes").arr().iter().filter(|m| m.idx(0) == n.at("w") && m.idx(1) == n.at("h")).collect();
        if same.iter().any(|m| m.idx(2) == n.at("hz")) {
            Some("exact")
        } else if !same.is_empty() {
            Some("size")
        } else {
            None
        }
    }

    /// Après une réactivation, Windows reconstruit la liste des modes de l'écran en quelques secondes : on attend
    /// la fréquence native (5 s au plus), sinon on se contente de la résolution.
    async fn wait_for_mode(&self, n: &Value) -> Option<&'static str> {
        let mut found = None;
        for _ in 0..20 {
            found = self.lists_mode(n).await;
            if found == Some("exact") {
                break;
            }
            sleep(250.0).await;
        }
        found
    }

    async fn disable_monitors(self: &Rc<Self>) -> Res<()> {
        let c = self.cfg();
        if !c.at("monitors").truthy() || !self.stretch.monitors_ready.get() {
            return Ok(());
        }
        // Tous les écrans, comme ValStretch : le jeu se place sur un écran encore reconnu ; s'il n'en reste aucun,
        // il prend l'écran principal du bureau. Une ancienne version ne visait que l'écran principal : sa liste
        // est vidée (fichier absent : tous les écrans, rien à écrire).
        if read_json(&monitors_target()).map(|v| !v.at("ids").arr().is_empty()).unwrap_or(false) && std::fs::write(monitors_target(), r#"{"ids":[]}"#).is_err() {
            return err("Écrans non préparés : renouvelez l’autorisation.");
        }
        let r = run_monitors_task("off").await?;
        let failed: Vec<Value> = r.at("failed").arr().to_vec();
        self.stretch.screens_off.set(r.at("disabled").arr().len());
        *self.stretch.screens_failed.borrow_mut() = failed.clone();
        self.stretch_emit();
        if !failed.is_empty() {
            let names: Vec<String> = failed.iter().map(|x| x.js_string()).collect();
            self.notify(&format!("Écran non préparé pour la résolution étirée : {}.", names.join(", ")), "error");
        }
        // Garde-fou : plus aucun écran actif après la reconfiguration, on réactive tout.
        let mut i = 0;
        loop {
            if dcall(|| display::display("auto", "-")).await.is_ok() {
                break;
            }
            if i < 5 {
                sleep(300.0).await;
                i += 1;
                continue;
            }
            self.enable_monitors().await?;
            return err("Plus aucun écran actif : écrans remis comme avant.");
        }
        sleep(400.0).await; // laisser Windows finir la reconfiguration
        Ok(())
    }

    async fn enable_monitors(self: &Rc<Self>) -> Res<()> {
        if !monitors_disabled_by_us() {
            return Ok(());
        }
        let r = run_monitors_task("on").await?;
        self.stretch.screens_off.set(0);
        self.stretch.screens_failed.borrow_mut().clear();
        if !r.at("failed").arr().is_empty() {
            let names: Vec<String> = r.at("failed").arr().iter().map(|x| x.js_string()).collect();
            self.notify(&format!("Écran pas remis comme avant : {}. Réactivez-le dans le Gestionnaire de périphériques, rubrique Moniteurs.", names.join(", ")), "error");
        }
        sleep(300.0).await;
        self.sync_hotkeys();
        Ok(())
    }

    async fn restore_after_game(self: &Rc<Self>) -> Res<()> {
        self.stretch.g().armed_at = 0.0;
        let r = self.restore().await;
        self.maintain_game_config();
        self.set_phase("idle");
        r
    }

    /// Les écrans sont réactivés même si le retour à la résolution native échoue.
    async fn restore(self: &Rc<Self>) -> Res<()> {
        let r = if self.stretch.res.get() == Some("stretched") { self.apply_native(false).await } else { Ok(()) };
        let e = self.enable_monitors().await;
        r.and(e)
    }

    // ---- Actions de l'interface et raccourcis ----
    /// Jeu lancé : le choix fait au raccourci n'est pas annulé par la boucle au sondage suivant.
    async fn stretch_toggle(self: &Rc<Self>) -> Res<()> {
        self.exclusive(async {
            if self.stretch.res.get() == Some("stretched") {
                self.apply_native(self.game_running()).await?;
            } else {
                self.apply_stretched().await?;
            }
            if self.stretch.g.borrow().running {
                self.stretch.g().manual = true;
            }
            Ok(())
        })
        .await
    }

    /// Jeu lancé : résolution native jusqu'au prochain changement d'état. Sinon : tout restaurer.
    async fn force_native(self: &Rc<Self>) -> Res<()> {
        if !self.stretch.g.borrow().running {
            return self.stretch_restore_all().await.map(|_| ());
        }
        self.exclusive(async {
            self.apply_native(self.game_running()).await?;
            self.stretch.g().manual = true;
            Ok(())
        })
        .await
    }

    pub async fn stretch_test(self: &Rc<Self>) -> Res<Value> {
        self.exclusive(async {
            self.capture_native().await?;
            self.apply_stretched().await?;
            sleep(TEST_MS).await;
            self.apply_native(self.game_running()).await
        })
        .await?;
        Ok(Value::Null)
    }

    pub async fn stretch_restore_all(self: &Rc<Self>) -> Res<Value> {
        self.exclusive(async {
            self.enable_monitors().await?;
            if self.cfg().at("native").truthy() {
                self.apply_native(self.game_running()).await?;
            }
            Ok::<(), Error>(())
        })
        .await?;
        Ok(Value::Null)
    }

    pub async fn stretch_install_monitors(self: &Rc<Self>) -> Res<Value> {
        install_monitors().await?;
        self.stretch.monitors_ready.set(true);
        self.stretch.monitors_outdated.set(false);
        self.stretch_emit();
        Ok(Value::Null)
    }

    /// `restart` : valeurs changées pendant que le jeu tourne, il ne les prendra qu'au prochain lancement.
    pub async fn stretch_set_game_config_lock(self: &Rc<Self>, lock: bool) -> Res<Value> {
        let restart = set_game_config_lock(lock)? && lock && self.stretch.g.borrow().running;
        self.settings.update(&json!({ "stretch": { "gameConfig": lock } }));
        if restart {
            self.stretch.g().config_written_in_game = true;
        }
        self.stretch_emit();
        Ok(json!({ "restart": restart }))
    }

    /// À la fermeture de l'app : rien ne doit rester étiré ni désactivé. Jeu ou lanceur vu : une désactivation peut
    /// être en cours sans que son fichier d'état soit encore écrit.
    pub fn stretch_needs_cleanup(&self) -> bool {
        let g = self.stretch.g.borrow();
        self.stretch.res.get() == Some("stretched") || monitors_disabled_by_us() || g.running || g.launcher_seen
    }

    pub async fn stretch_shutdown(self: &Rc<Self>) {
        if let Some(t) = self.stretch.timer.borrow_mut().take() {
            t.abort();
        }
        self.unregister_hotkeys();
        let _ = self.exclusive(self.restore()).await;
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn ecran_choisi() {
        let a = serde_json::json!({ "id": "A", "gdi": "\\\\.\\DISPLAY1", "name": "Écran A" });
        let b = serde_json::json!({ "id": "B", "gdi": "\\\\.\\DISPLAY2", "name": "Écran B" });
        assert_ne!(super::screen_key(&a), super::screen_key(&b));
        assert_eq!(super::screen_key(&a), super::screen_key(&a.clone()));
        assert_ne!(super::screen_key(&a), super::screen_key(&serde_json::Value::Null));
    }
    use super::*;

    #[test]
    fn valeurs_du_jeu() {
        let raw = "[/Script/ShooterGame.ShooterGameUserSettings]\r\nFullscreenMode=0\r\nbShouldLetterbox=True\r\n\r\n[ScalabilityGroups]\r\nsg.ViewDistanceQuality=3\r\n";
        let out = with_game_values(raw);
        assert_eq!(
            out,
            "[/Script/ShooterGame.ShooterGameUserSettings]\r\nFullscreenMode=1\r\nbShouldLetterbox=False\r\n\r\nbLastConfirmedShouldLetterbox=False\r\nLastConfirmedFullscreenMode=1\r\nPreferredFullscreenMode=1\r\n[ScalabilityGroups]\r\nsg.ViewDistanceQuality=3\r\n"
        );
        // Section absente : créée en tête.
        let out = with_game_values("[Other]\nA=1\n");
        assert!(out.starts_with("[/Script/ShooterGame.ShooterGameUserSettings]\nbShouldLetterbox=False\n"));
        assert!(out.ends_with("\n\n[Other]\nA=1\n"));
        // Mêmes sorties que la fonction JavaScript d'origine.
        assert_eq!(
            with_game_values("[ScalabilityGroups]\nFullscreenMode=2\n[/Script/ShooterGame.ShooterGameUserSettings]\nX=1"),
            "[ScalabilityGroups]\n[/Script/ShooterGame.ShooterGameUserSettings]\nX=1\nbShouldLetterbox=False\nbLastConfirmedShouldLetterbox=False\nLastConfirmedFullscreenMode=1\nPreferredFullscreenMode=1\nFullscreenMode=1\n"
        );
        assert_eq!(
            with_game_values(""),
            "[/Script/ShooterGame.ShooterGameUserSettings]\nbShouldLetterbox=False\nbLastConfirmedShouldLetterbox=False\nLastConfirmedFullscreenMode=1\nPreferredFullscreenMode=1\nFullscreenMode=1\n\n"
        );
    }

    #[test]
    fn journal() {
        let mut log = GameLog::new(0.0);
        log.parse("[2026.12.16-10.00.00:000][  1]LogGameFlowStateManager: Reconcile called with state: X. Broadcasting state changed to TransitionToInGame\n");
        assert_eq!(log.state(), Some("loading"));
        log.parse("[2026.12.16-10.01.00:000][  2]LogGameFlowStateManager: Broadcasting state changed to InGame\n");
        assert_eq!(log.state(), Some("playing"));
        log.parse("[2026.12.16-10.30.00:000][  3]LogShooterGameState: Match Ended\n");
        assert_eq!(log.state(), Some("menu"));
        let mut old = GameLog::new(utc_ms(2026, 12, 16, 11, 0, 0, 0));
        old.parse("[2026.12.16-10.01.00:000][  2]LogGameFlowStateManager: Broadcasting state changed to InGame\n");
        assert_eq!(old.state(), None);
    }

    #[test]
    fn script_eleve() {
        let s = elevated_install_script("abc");
        assert!(s.contains("FromBase64String('YWJj')"));
        assert!(s.contains("& \"$sys\\cmd.exe\" /c rd /s /q \"$dir\""));
        assert!(s.contains("-File `\"$file`\" -Mode $mode"));
        assert!(s.contains("TaskPath = '\\Precise Gunplay\\'"));
        // Comparaison au script de la version Electron : PG_ELEVATED_OUT reçoit le texte produit ici.
        if let Ok(out) = std::env::var("PG_ELEVATED_OUT") {
            std::fs::write(out, &s).unwrap();
        }
    }
}
