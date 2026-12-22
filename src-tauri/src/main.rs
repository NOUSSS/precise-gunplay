// Precise Gunplay, version Tauri : la même interface (renderer/) dans WebView2, la logique en Rust.
#![windows_subsystem = "windows"]

mod app;
mod assets;
mod caption;
mod display;
mod history;
mod migration;
mod overlay;
mod riot;
mod services;
mod settings;
mod stats;
mod stretch;
mod updater;
mod util;
mod win;
mod wishlist;

use serde_json::{json, Value};
use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::utils::assets::{AssetKey, AssetsIter, CspHash};
use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent, Wry};
use tauri_plugin_global_shortcut::ShortcutState;

/// La fermeture a été préparée (écrans remis en place) : la sortie n'est plus retenue.
pub static QUITTING: AtomicBool = AtomicBool::new(false);
static HIDDEN: AtomicBool = AtomicBool::new(false);

/// Ressources de l'interface : celles du dossier renderer/, plus les icônes d'agents gardées sur disque.
struct AppAssets {
    inner: Box<dyn tauri::Assets<Wry>>,
    icons: PathBuf,
}

impl tauri::Assets<Wry> for AppAssets {
    fn get(&self, key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        let path = key.as_ref();
        if let Some(name) = path.strip_prefix(&format!("/{}/", assets::ICON_ROUTE)) {
            let id = name.strip_suffix(".png")?;
            if !util::is_uuid(id) {
                return None;
            }
            return std::fs::read(self.icons.join(name)).ok().map(Cow::Owned);
        }
        let data = self.inner.get(key)?;
        if path == "/index.html" {
            // Le pont vers la logique passe par le protocole ipc: de WebView2, que la règle de la page doit permettre.
            let html = String::from_utf8_lossy(&data).replacen("default-src 'self';", "default-src 'self'; connect-src ipc: http://ipc.localhost;", 1);
            return Some(Cow::Owned(html.into_bytes()));
        }
        Some(data)
    }

    fn iter(&self) -> Box<AssetsIter<'_>> {
        self.inner.iter()
    }

    fn csp_hashes(&self, html_path: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        self.inner.csp_hashes(html_path)
    }
}

struct NoAssets;
impl tauri::Assets<Wry> for NoAssets {
    fn get(&self, _: &AssetKey) -> Option<Cow<'_, [u8]>> {
        None
    }
    fn iter(&self) -> Box<AssetsIter<'_>> {
        Box::new(std::iter::empty())
    }
    fn csp_hashes(&self, _: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        Box::new(std::iter::empty())
    }
}

/// Appel de l'interface (window.api.call) : { ok, data } ou { ok: false, error, code }.
#[tauri::command]
async fn api(channel: String, args: Option<Vec<Value>>) -> Value {
    let (tx, rx) = tokio::sync::oneshot::channel();
    if !app::send(app::Msg::Call(channel, args.unwrap_or_default(), tx)) {
        return json!({ "ok": false, "error": "Application en cours de fermeture." });
    }
    rx.await.unwrap_or_else(|_| json!({ "ok": false, "error": "Erreur interne." }))
}

/// Boutons de la fenêtre. Renvoie si elle est agrandie.
#[tauri::command]
fn win_cmd(window: tauri::WebviewWindow, action: String) -> bool {
    let maximized = window.is_maximized().unwrap_or(false);
    let _ = match action.as_str() {
        "min" => window.minimize(),
        "max" if maximized => window.unmaximize(),
        "max" => window.maximize(),
        "close" => window.close(),
        _ => Ok(()),
    };
    window.is_maximized().unwrap_or(false)
}

/// Fenêtre réduite : la page passe en arrière-plan (document.hidden), comme sous Electron, et ses rafraîchissements
/// sautent leur tour.
fn sync_visibility(window: &tauri::WebviewWindow) {
    let hidden = window.is_minimized().unwrap_or(false);
    if HIDDEN.swap(hidden, Ordering::SeqCst) == hidden {
        return;
    }
    let _ = window.with_webview(move |w| unsafe {
        let _ = w.controller().SetIsVisible(!hidden);
    });
}

/// Arrêt ou fermeture de session Windows : l'app n'est pas prévenue autrement. Taille ou échelle changée : le bouton
/// Agrandir natif suit.
unsafe extern "system" fn session_proc(
    hwnd: windows::Win32::Foundation::HWND,
    msg: u32,
    wp: windows::Win32::Foundation::WPARAM,
    lp: windows::Win32::Foundation::LPARAM,
    _id: usize,
    _data: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{WM_DPICHANGED, WM_ENDSESSION, WM_SIZE};
    if msg == WM_ENDSESSION && wp.0 != 0 {
        stretch::fire_monitors_on();
    }
    let r = unsafe { windows::Win32::UI::Shell::DefSubclassProc(hwnd, msg, wp, lp) };
    if msg == WM_SIZE || msg == WM_DPICHANGED {
        caption::place(hwnd);
    }
    r
}

/// Options de WebView2. `--remote-debugging-port=` (accepté aussi par la version Electron) ouvre le débogage pour
/// les mesures ; la fenêtre reste alors au premier plan pour Chromium même recouverte.
pub fn browser_args() -> String {
    let mut features = "msWebOOUI,msPdfOOUI,msSmartScreenProtection".to_string();
    let mut extra = String::new();
    if let Some(port) = std::env::args().find(|a| a.starts_with("--remote-debugging-port=")) {
        features.push_str(",CalculateNativeWinOcclusion");
        extra = format!(" {port} --disable-backgrounding-occluded-windows");
    }
    // Pas de composants d'Edge téléchargés en arrière-plan (listes anti-pub, reconnaissance vocale, césure…, environ
    // 25 Mo) : la page n'affiche que l'interface de l'app, et Electron n'en télécharge aucun.
    format!("--disable-features={features} --disable-gpu --disable-component-update{extra}")
}

fn main() {
    // Même identité Windows que la version Electron : la barre des tâches range la fenêtre avec les raccourcis et les
    // épinglages, qui portent cet identifiant.
    unsafe {
        let _ = windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(windows::core::w!("com.nouss.precisegunplay"));
    }
    let data_dir = win::data_dir();
    let ui_state = migration::ui_state_script(&data_dir);
    let mut context = tauri::generate_context!();
    let inner = context.set_assets(Box::new(NoAssets));
    context.set_assets(Box::new(AppAssets { inner, icons: data_dir.join(assets::ICON_ROUTE) }));

    let dir = data_dir.clone();
    let app = tauri::Builder::default()
        // Une seule instance : deux copies réécriraient chacune les réglages et les stats de l'autre, doubleraient
        // les requêtes vers Riot et piloteraient les écrans chacune de leur côté.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|_app, shortcut, event| {
                    if event.state == ShortcutState::Pressed {
                        app::send(app::Msg::Hotkey(shortcut.id().to_string()));
                    }
                })
                .build(),
        )
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![api, win_cmd])
        .on_page_load(|webview, payload| {
            if payload.event() == PageLoadEvent::Finished {
                app::send(if webview.label() == "overlay" { app::Msg::OverlayLoaded } else { app::Msg::PageLoaded });
            }
        })
        .on_window_event(|window, event| {
            // Fenêtre principale fermée : l'overlay part avec elle, sinon l'app resterait ouverte sans fenêtre.
            if let WindowEvent::Destroyed = event {
                if window.label() == "main" {
                    if let Some(o) = window.app_handle().get_webview_window("overlay") {
                        let _ = o.destroy();
                    }
                }
            }
            if let WindowEvent::Resized(_) = event {
                if let Some(w) = window.app_handle().get_webview_window("main") {
                    sync_visibility(&w);
                }
            }
        })
        .setup(move |app| {
            let mut builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("Precise Gunplay")
                .inner_size(1320.0, 840.0)
                .min_inner_size(1040.0, 680.0)
                .center()
                .decorations(false)
                .background_color(tauri::window::Color(0x0a, 0x0f, 0x14, 0xff))
                // Rendu logiciel, comme la version Electron : l'interface est presque statique et la carte graphique
                // reste entièrement au jeu.
                .additional_browser_args(&browser_args())
                .browser_accelerator_keys(false)
                .zoom_hotkeys_enabled(false)
                .initialization_script(include_str!("init.js"))
                // Les liens externes s'ouvrent dans le navigateur, jamais dans l'app.
                .on_navigation(|url| url.scheme() == "tauri" || url.host_str() == Some("tauri.localhost"))
                .on_new_window(|url, _| {
                    win::open_external(url.as_str());
                    NewWindowResponse::Deny
                });
            if let Some(script) = &ui_state {
                builder = builder.initialization_script(script);
            }
            if win::custom_data_dir() {
                builder = builder.data_directory(dir.clone()); // WebView2 y crée son dossier EBWebView
            }
            let window = builder.build()?;
            caption::attach(&window);
            if let Ok(hwnd) = window.hwnd() {
                unsafe {
                    let _ = windows::Win32::UI::Shell::SetWindowSubclass(windows::Win32::Foundation::HWND(hwnd.0), Some(session_proc), 1, 0);
                }
            }
            app::start(app.handle().clone(), dir.clone());
            migration::cleanup_later(dir.clone());
            Ok(())
        })
        .build(context)
        .expect("démarrage de l'app");

    app.run(|handle, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event {
            // Résolution étirée : à la fermeture, l'écran revient en natif et les écrans désactivés sont réactivés.
            if !QUITTING.load(Ordering::SeqCst) {
                api.prevent_exit();
                if !app::send(app::Msg::Quit) {
                    QUITTING.store(true, Ordering::SeqCst);
                    handle.exit(0);
                }
            }
        }
    });
}
