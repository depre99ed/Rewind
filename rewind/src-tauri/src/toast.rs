//! Notification en jeu : petite fenêtre transparente, toujours devant, qui ne prend jamais
//! le focus (le jeu garde la main) et que les clics traversent.

use crate::{settings::Settings, util};
use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, HWND_TOPMOST, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

/// Capsule de 328 × 60 + 16 px de marge transparente autour : l'ombre doit tenir ENTIÈREMENT dans la
/// fenêtre, sinon Windows la coupe net au bord et on voit un rectangle sombre autour de la capsule.
const MARGIN: f64 = 16.0;
const W: f64 = 328.0 + 2.0 * MARGIN;
const H: f64 = 60.0 + 2.0 * MARGIN;
static GENERATION: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Serialize, Default)]
pub struct Toast {
    /// "saving", "saved", "failed", "shot"
    pub state: String,
    pub title: String,
    pub subtitle: String,
    pub game: String,
    pub thumb: String,
    pub badges: Vec<String>,
    pub seconds: f64,
    /// Bandeau d'accueil : (raccourci, action)
    pub keys: Vec<(String, String)>,
    /// Langue de l'interface ("fr" / "en"), remplie par `show`
    pub lang: String,
}

/// Hauteur de la fenêtre selon le contenu (le bandeau d'accueil liste les raccourcis).
fn height_for(t: &Toast) -> f64 {
    if t.state == "welcome" { 2.0 * MARGIN + 22.0 + 40.0 + 10.0 + 24.0 * t.keys.len() as f64 } else { H }
}

fn hwnd(w: &tauri::WebviewWindow) -> Option<*mut std::ffi::c_void> {
    w.hwnd().ok().map(|h| h.0 as *mut std::ffi::c_void)
}

/// Crée la fenêtre (cachée) : au démarrage si l'option « Notification en jeu » est active, sinon quand
/// elle s'active (`apply_setting`).
pub fn create(app: &AppHandle) {
    if app.get_webview_window("toast").is_some() {
        return;
    }
    let built = WebviewWindowBuilder::new(app, "toast", WebviewUrl::App("toast".into()))
        .title("Rewind — notification")
        .inner_size(W, H)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .focused(false)
        .visible(false)
        .build();
    match built {
        Ok(w) => {
            if let Some(h) = hwnd(&w) {
                unsafe {
                    let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
                    SetWindowLongPtrW(
                        h,
                        GWL_EXSTYLE,
                        ex | (WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_LAYERED) as isize,
                    );
                }
            }
        }
        Err(e) => log::warn!("notification en jeu indisponible : {e}"),
    }
}

/// Option « Notification en jeu » changée dans les Réglages (audit de performances du 2026-12-20) : la
/// fenêtre n'existe que si l'option est active. Avant, elle était créée au démarrage même coupée : une
/// WebView transparente, donc un processus de rendu de plus, pour rien. Créée quand l'option s'active,
/// détruite quand elle se coupe. Le réglage est relu sous le verrou : deux enregistrements rapprochés
/// finissent toujours sur le dernier état choisi. Appelé depuis `save_settings` (jamais depuis le fil
/// principal : on y attend la destruction de la fenêtre).
pub fn apply_setting(app: &AppHandle) {
    static SWITCH: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    // Destruction demandée mais pas encore faite par le fil principal (attente plafonnée dépassée)
    static DESTROYING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let _one_at_a_time = SWITCH.lock();
    let gone = |max: std::time::Duration| {
        let until = std::time::Instant::now() + max;
        while app.get_webview_window("toast").is_some() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        app.get_webview_window("toast").is_none()
    };
    let on = app.state::<crate::AppState>().settings.lock().notify_overlay;
    if on {
        // Coupée puis réactivée vite alors que le fil principal n'a pas encore détruit l'ancienne fenêtre
        // (relecture du 2026-12-20) : sans cette attente, on la trouvait encore, rien n'était recréé, puis
        // elle disparaissait, et plus de notification en jeu jusqu'au redémarrage.
        if DESTROYING.load(std::sync::atomic::Ordering::SeqCst) && gone(std::time::Duration::from_secs(10)) {
            DESTROYING.store(false, std::sync::atomic::Ordering::SeqCst);
        }
        if app.get_webview_window("toast").is_none() {
            log::info!("notification en jeu activée : fenêtre créée");
            create(app);
        } else if DESTROYING.load(std::sync::atomic::Ordering::SeqCst) {
            log::warn!("notification en jeu : l'ancienne fenêtre n'est toujours pas fermée, nouvel essai au prochain réglage");
        }
    } else if let Some(w) = app.get_webview_window("toast") {
        // `show` ne fait plus rien (option coupée) ; un masquage encore en attente ne trouve plus la fenêtre
        let destroyed = w.destroy();
        drop(w);
        match destroyed {
            Ok(()) => {
                // La destruction se fait plus tard sur le fil principal : on l'attend (2 s au plus) ; si elle
                // n'est pas encore faite, une réactivation l'attendra (DESTROYING)
                let done = gone(std::time::Duration::from_secs(2));
                DESTROYING.store(!done, std::sync::atomic::Ordering::SeqCst);
                log::info!("notification en jeu coupée : fenêtre fermée");
            }
            Err(e) => log::warn!("notification en jeu : fermeture impossible ({e})"),
        }
    }
}

/// Place la fenêtre dans le coin choisi de l'écran filmé.
fn place(w: &tauri::WebviewWindow, settings: &Settings, height: f64) {
    let monitors = util::monitors();
    let Some(m) = monitors
        .iter()
        .find(|m| !settings.monitor.is_empty() && m.name == settings.monitor)
        .or_else(|| monitors.iter().find(|m| m.primary))
    else {
        return;
    };
    let scale = w.scale_factor().unwrap_or(1.0);
    let (ww, hh) = ((W * scale) as i32, (height * scale) as i32);
    // 30 px entre le bord de l'écran et la capsule (la marge transparente de la fenêtre en fait partie)
    let margin = ((30.0 - MARGIN) * scale) as i32;
    // En bas : 78 px (au-dessus de la barre de vie / du chat de la plupart des jeux)
    let bottom = ((78.0 - MARGIN) * scale) as i32;
    let (x, y) = match settings.notify_position.as_str() {
        "top-left" => (m.x + margin, m.y + margin),
        "top-right" => (m.x + m.width - ww - margin, m.y + margin),
        "top-center" => (m.x + (m.width - ww) / 2, m.y + margin),
        "bottom-left" => (m.x + margin, m.y + m.height - hh - bottom),
        "bottom-right" => (m.x + m.width - ww - margin, m.y + m.height - hh - bottom),
        // Milieu gauche : zone libre dans la plupart des jeux (CS2 : sous le radar, au-dessus du chat)
        _ => (m.x + margin, m.y + (m.height - hh) / 2),
    };
    let _ = w.set_position(tauri::PhysicalPosition::new(x, y));
}

/// Affiche (ou met à jour) la notification sans voler le focus du jeu.
pub fn show(app: &AppHandle, settings: &Settings, mut toast: Toast) {
    if !settings.notify_overlay {
        return;
    }
    toast.lang = if util::english(&settings.language) { "en".into() } else { "fr".into() };
    let Some(w) = app.get_webview_window("toast") else { return };
    let height = height_for(&toast);
    let _ = w.set_size(tauri::LogicalSize::new(W, height));
    place(&w, settings, height);
    let duration = match toast.state.as_str() {
        "saving" => 9000,
        "welcome" => 6000,
        _ => 3600,
    };
    let _ = app.emit_to("toast", "toast", toast);
    if let Some(h) = hwnd(&w) {
        unsafe {
            ShowWindow(h, SW_SHOWNOACTIVATE);
            SetWindowPos(h, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
        }
    }
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(duration));
        if GENERATION.load(Ordering::SeqCst) != generation {
            return; // une notification plus récente a pris la place
        }
        let _ = app.emit_to("toast", "toast-hide", ());
        std::thread::sleep(std::time::Duration::from_millis(260));
        if GENERATION.load(Ordering::SeqCst) == generation
            && let Some(w) = app.get_webview_window("toast")
            && let Some(h) = hwnd(&w)
        {
            unsafe {
                ShowWindow(h, SW_HIDE);
            }
        }
    });
}
