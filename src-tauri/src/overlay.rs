// Overlay en jeu : une petite fenêtre transparente posée sur l'écran de VALORANT, qui ne prend ni la souris ni le
// clavier. Elle s'affiche pendant la sélection d'agent (stats des alliés) et, en partie, tant que Tab est maintenue
// (joueurs de la partie, à côté du tableau des scores du jeu).
//
// Rien ne touche au processus du jeu : la partie est lue comme pour la page Partie en direct, le premier plan et la
// touche Tab par les fonctions ordinaires de Windows. La fenêtre n'existe que pendant une partie et reste masquée
// tant qu'elle n'a rien à montrer : en jeu, une fenêtre posée sur l'image peut retarder son affichage d'une image,
// elle n'y est donc que le temps de Tab.
use crate::app::{send, Ctx, Msg};
use crate::services::my_presence;
use crate::util::*;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
use std::time::Duration;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SW_HIDE,
};

const LABEL: &str = "overlay";
/// Largeur du panneau, en pixels à 100 % d'échelle.
const PANEL_WIDTH: f64 = 400.0;
const MARGIN: f64 = 16.0;
/// Phase lue dans la présence (Riot Client local, sans requête vers les serveurs de Riot).
const PHASE_MS: f64 = 2000.0;
/// Relecture de la partie : sélection d'agent (agents qui changent) et en jeu (score, stats qui arrivent).
const PREGAME_MS: f64 = 2500.0;
const INGAME_MS: f64 = 5000.0;

/// Lu par le fil des touches : une partie est en cours, il surveille le premier plan et Tab.
static ARMED: AtomicBool = AtomicBool::new(false);
/// Fenêtre principale du jeu (au premier plan) et sa position : bit 0 = jeu au premier plan, bit 1 = Tab.
static INPUT: AtomicU8 = AtomicU8::new(0);
static GAME_HWND: AtomicIsize = AtomicIsize::new(0);

pub struct Overlay {
    started: Cell<bool>,
    phase: Cell<&'static str>, // "idle" | "pregame" | "ingame"
    data: RefCell<Option<Value>>,
    shown: Cell<bool>,
    hwnd: Cell<isize>,
}

impl Default for Overlay {
    fn default() -> Self {
        Overlay {
            started: Cell::new(false),
            phase: Cell::new("idle"),
            data: RefCell::new(None),
            shown: Cell::new(false),
            hwnd: Cell::new(0),
        }
    }
}

// ---------------------------------------------------------------- Fil des touches
fn game_pids() -> Vec<u32> {
    let mut out = vec![];
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase() == crate::display::GAME_EXE {
                out.push(e.th32ProcessID);
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// Surveille, pendant une partie seulement, si le jeu est au premier plan et si Tab est maintenue. Le fil logique
/// n'est prévenu qu'à chaque changement.
fn input_thread() {
    let mut pids: Vec<u32> = vec![];
    let mut pids_at = std::time::Instant::now() - Duration::from_secs(60);
    loop {
        if !ARMED.load(Ordering::SeqCst) {
            if INPUT.swap(0, Ordering::SeqCst) != 0 {
                send(Msg::OverlayInput);
            }
            std::thread::sleep(Duration::from_millis(400));
            continue;
        }
        if pids_at.elapsed() > Duration::from_secs(3) {
            pids = game_pids();
            pids_at = std::time::Instant::now();
        }
        let fg = unsafe { GetForegroundWindow() };
        let mut pid = 0u32;
        if !fg.0.is_null() {
            unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
        }
        let in_game = pid != 0 && pids.contains(&pid);
        // Bit de poids fort : touche enfoncée en ce moment (lecture de l'état du clavier, comme tout raccourci global).
        let tab = in_game && unsafe { GetAsyncKeyState(VK_TAB.0 as i32) } < 0;
        if in_game {
            GAME_HWND.store(fg.0 as isize, Ordering::SeqCst);
        }
        let next = in_game as u8 | (tab as u8) << 1;
        if INPUT.swap(next, Ordering::SeqCst) != next {
            send(Msg::OverlayInput);
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// Position et taille actuelles d'une fenêtre, en pixels.
fn window_rect(h: HWND) -> Option<(i32, i32, i32, i32)> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(h, &mut r) }.ok()?;
    Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
}

/// Écran du jeu en pixels, et son échelle.
fn game_monitor() -> Option<(RECT, f64)> {
    let h = GAME_HWND.load(Ordering::SeqCst);
    if h == 0 {
        return None;
    }
    unsafe {
        let mon = MonitorFromWindow(HWND(h as *mut _), MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut info).as_bool() {
            return None;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        Some((info.rcMonitor, dx as f64 / 96.0))
    }
}

// ---------------------------------------------------------------- Données envoyées à la page
/// Ajoute à chaque joueur ce que la page affiche sans connaître les données du jeu : agent et rang.
fn enrich(ctx: &Ctx, live: &Value) -> Value {
    let a = ctx.assets.data();
    let tiers = a.raw.at("tiers").arr();
    let player = |p: &Value| {
        let mut p = p.clone();
        if let Some(agent) = p.at("agentId").as_str().and_then(|id| a.agent(id)) {
            p["agentName"] = agent.at("name").clone();
            p["agentIcon"] = agent.at("icon").clone();
        }
        let tier = p.at("rank").at("tier").n();
        if tier > 0.0 {
            if let Some(t) = tiers.iter().find(|t| t.at("tier").n() == tier) {
                p["tierName"] = t.at("name").clone();
                p["tierIcon"] = t.at("icon").clone();
            }
        }
        p
    };
    let list = |k: &str| live.at(k).arr().iter().map(player).collect::<Vec<_>>();
    json!({
        "state": live.at("state"),
        "map": live.at("map").at("name"),
        "queue": live.at("queue"),
        "side": live.at("side"),
        "score": live.at("score"),
        "allies": list("allies"),
        "enemies": list("enemies"),
    })
}

impl Ctx {
    /// Démarre la surveillance des parties (une seule fois).
    pub fn overlay_start(self: &Rc<Self>) {
        if self.overlay.started.replace(true) {
            return;
        }
        let _ = std::thread::Builder::new().name("overlay".into()).spawn(input_thread);
        let me = self.clone();
        tokio::task::spawn_local(async move {
            let mut next_read = 0.0;
            loop {
                sleep(PHASE_MS).await;
                let phase = if me.settings.overlay() && me.client.connected() { me.overlay_phase().await } else { "idle" };
                if phase == "idle" {
                    me.overlay_stop();
                    continue;
                }
                let changed = me.overlay.phase.replace(phase) != phase;
                ARMED.store(true, Ordering::SeqCst);
                if changed || now_ms() >= next_read {
                    next_read = now_ms() + if phase == "pregame" { PREGAME_MS } else { INGAME_MS } - PHASE_MS / 2.0;
                    me.overlay_read().await;
                }
            }
        });
    }

    /// Sélection d'agent, partie ou rien, d'après notre présence. Une erreur garde la phase connue.
    async fn overlay_phase(&self) -> &'static str {
        let Ok(pr) = self.client.get_presences().await else { return self.overlay.phase.get() };
        let d = my_presence(&pr, &self.client.puuid_s());
        let lp = d.at("sessionLoopState").or(d.at("matchPresenceData").at("sessionLoopState"));
        match lp.s() {
            "PREGAME" => "pregame",
            "INGAME" => "ingame",
            _ => "idle",
        }
    }

    /// Relit la partie (même lecture que la page Partie en direct) et l'envoie à la page de l'overlay.
    async fn overlay_read(self: &Rc<Self>) {
        let Ok(live) = self.live_overlay().await else { return };
        let state = live.at("state").s();
        if state != "pregame" && state != "ingame" {
            return;
        }
        let data = enrich(self, &live);
        *self.overlay.data.borrow_mut() = Some(data);
        self.overlay_ensure_window();
        self.overlay_push();
        self.overlay_sync();
    }

    fn overlay_push(&self) {
        let Some(w) = self.app.get_webview_window(LABEL) else { return };
        let data = self.overlay.data.borrow().clone().unwrap_or(Value::Null);
        let _ = w.eval(format!("window.__ov&&window.__ov({data})"));
    }

    /// Page de l'overlay chargée : elle reçoit la dernière lecture.
    pub fn overlay_loaded(&self) {
        self.overlay_push();
    }

    /// Fenêtre créée au début de la partie, avec les mêmes options de WebView2 que la fenêtre principale (elles
    /// partagent le même navigateur).
    fn overlay_ensure_window(&self) {
        if self.app.get_webview_window(LABEL).is_some() || self.app.get_webview_window("main").is_none() {
            return;
        }
        let mut b = WebviewWindowBuilder::new(&self.app, LABEL, WebviewUrl::App("overlay.html".into()))
            .title("Precise Gunplay - overlay")
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .resizable(false)
            .skip_taskbar(true)
            .always_on_top(true)
            .focused(false)
            // Jamais activée (WS_EX_NOACTIVATE, tenu par Tauri) : le jeu garde le clavier.
            .focusable(false)
            .visible(false)
            .inner_size(PANEL_WIDTH, 600.0)
            .background_color(tauri::window::Color(0, 0, 0, 0))
            .additional_browser_args(&crate::browser_args())
            .browser_accelerator_keys(false)
            .zoom_hotkeys_enabled(false)
            .on_navigation(|url| url.scheme() == "tauri" || url.host_str() == Some("tauri.localhost"));
        if crate::win::custom_data_dir() {
            b = b.data_directory(self.data_dir.clone());
        }
        let Ok(w) = b.build() else { return };
        // La souris la traverse (WS_EX_TRANSPARENT et WS_EX_LAYERED, posés par Tauri).
        let _ = w.set_ignore_cursor_events(true);
        if let Ok(h) = w.hwnd() {
            self.overlay.hwnd.set(h.0 as isize);
        }
        self.overlay.shown.set(false);
    }

    /// Premier plan ou Tab changés.
    pub fn overlay_input(&self) {
        self.overlay_sync();
    }

    /// Affiche ou masque la fenêtre : jeu au premier plan, et sélection d'agent ou Tab maintenue en partie.
    fn overlay_sync(&self) {
        let h = self.overlay.hwnd.get();
        if h == 0 || self.app.get_webview_window(LABEL).is_none() {
            return;
        }
        let input = INPUT.load(Ordering::SeqCst);
        let (fg, tab) = (input & 1 != 0, input & 2 != 0);
        let has_data = self.overlay.data.borrow().is_some();
        let show = has_data
            && fg
            && match self.overlay.phase.get() {
                "pregame" => true,
                "ingame" => tab,
                _ => false,
            };
        let hwnd = HWND(h as *mut _);
        if show {
            let Some((m, scale)) = game_monitor() else { return };
            // Bande à droite de l'écran du jeu, sur toute sa hauteur : le panneau y est centré verticalement, sous
            // le fil des éliminations et à côté du tableau des scores.
            let w = (PANEL_WIDTH * scale).round() as i32;
            let x = m.right - w - (MARGIN * scale).round() as i32;
            let bounds = (x, m.top, w, m.bottom - m.top);
            if !self.overlay.shown.get() || window_rect(hwnd) != Some(bounds) {
                // Arrivée sur un écran d'une autre échelle : Tauri garde alors la taille logique de la fenêtre et
                // la redimensionne pendant le premier appel. Le second remet la bande voulue.
                for _ in 0..2 {
                    unsafe {
                        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), bounds.0, bounds.1, bounds.2, bounds.3, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    }
                    if window_rect(hwnd) == Some(bounds) {
                        break;
                    }
                }
                self.overlay.shown.set(true);
            }
        } else if self.overlay.shown.replace(false) {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }

    /// Plus de partie (ou overlay désactivé) : la fenêtre est fermée, sa mémoire rendue.
    pub fn overlay_stop(&self) {
        ARMED.store(false, Ordering::SeqCst);
        GAME_HWND.store(0, Ordering::SeqCst);
        self.overlay.phase.set("idle");
        self.overlay_left();
        *self.overlay.data.borrow_mut() = None;
        self.overlay.shown.set(false);
        self.overlay.hwnd.set(0);
        if let Some(w) = self.app.get_webview_window(LABEL) {
            let _ = w.destroy();
        }
    }
}
