// Bouton Agrandir : petite fenêtre native quasi transparente posée sur le bouton de la page. Elle répond « bouton
// Agrandir » à Windows, qui affiche alors son menu d'ancrage (Windows 11) au survol, comme avec les boutons
// qu'Electron dessinait. Survol et appui sont renvoyés au bouton de la page, qui garde son apparence.
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::OnceLock;
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{GetStockObject, ValidateRect, BLACK_BRUSH, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

static OVERLAY: AtomicIsize = AtomicIsize::new(0);
static HOVER: AtomicBool = AtomicBool::new(false);
static PRESSED: AtomicBool = AtomicBool::new(false);
static WINDOW: OnceLock<tauri::WebviewWindow> = OnceLock::new();

// Mêmes mesures que les boutons de la page (init.js) : 46 × 40, Agrandir en deuxième position depuis la droite.
const BUTTON_W: i32 = 46;
const BUTTON_H: i32 = 40;

pub fn attach(window: &tauri::WebviewWindow) {
    let Ok(hwnd) = window.hwnd() else { return };
    let parent = HWND(hwnd.0);
    let _ = WINDOW.set(window.clone());
    unsafe {
        let instance = GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default();
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(overlay_proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: w!("PG_SNAP_MAXIMIZE"),
            ..Default::default()
        };
        RegisterClassExW(&class);
        let Ok(overlay) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE,
            w!("PG_SNAP_MAXIMIZE"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
            0,
            0,
            0,
            0,
            Some(parent),
            None,
            Some(instance),
            None,
        ) else {
            return;
        };
        // Opacité 1/255 : invisible à l'œil, mais Windows lui envoie la souris (à 0, elle serait traversée).
        let _ = SetLayeredWindowAttributes(overlay, COLORREF(0), 1, LWA_ALPHA);
        OVERLAY.store(overlay.0 as isize, Ordering::SeqCst);
        place(parent);
    }
}

/// À chaque changement de taille ou d'échelle de la fenêtre.
pub fn place(parent: HWND) {
    let overlay = HWND(OVERLAY.load(Ordering::SeqCst) as _);
    if overlay.is_invalid() {
        return;
    }
    unsafe {
        let mut rect = RECT::default();
        if GetClientRect(parent, &mut rect).is_err() || rect.right <= 0 {
            return; // fenêtre réduite
        }
        let scale = GetDpiForWindow(parent).max(96) as f64 / 96.0;
        let (w, h) = ((BUTTON_W as f64 * scale).round() as i32, (BUTTON_H as f64 * scale).round() as i32);
        let _ = SetWindowPos(overlay, Some(HWND_TOP), rect.right - 2 * w, 0, w, h, SWP_NOACTIVATE | SWP_NOOWNERZORDER);
    }
}

fn page(hover: bool, pressed: bool) {
    if let Some(w) = WINDOW.get() {
        let _ = w.eval(format!(
            "(b=>b&&(b.classList.toggle('hover',{hover}),b.classList.toggle('pressed',{pressed})))(document.querySelector('.pg-caption .max'))"
        ));
    }
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCHITTEST => LRESULT(HTMAXBUTTON as isize),
            WM_NCMOUSEMOVE => {
                if !HOVER.swap(true, Ordering::SeqCst) {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE | TME_NONCLIENT,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut track);
                    page(true, PRESSED.load(Ordering::SeqCst));
                }
                LRESULT(0)
            }
            WM_NCMOUSELEAVE => {
                HOVER.store(false, Ordering::SeqCst);
                PRESSED.store(false, Ordering::SeqCst);
                page(false, false);
                LRESULT(0)
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => {
                PRESSED.store(true, Ordering::SeqCst);
                page(true, true);
                LRESULT(0)
            }
            WM_NCLBUTTONUP => {
                if PRESSED.swap(false, Ordering::SeqCst) {
                    if let Ok(parent) = GetParent(hwnd) {
                        let _ = ShowWindow(parent, if IsZoomed(parent).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
                    }
                }
                page(HOVER.load(Ordering::SeqCst), false);
                LRESULT(0)
            }
            WM_PAINT => {
                let _ = ValidateRect(Some(hwnd), None);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
