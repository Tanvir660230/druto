//! The main window. It is closed for real (not hidden) when Druto goes to the
//! tray: the web view behind it holds about 350 MB, which a download manager
//! waiting in the tray has no business keeping. Everything the window shows
//! lives in the Rust side, so a new window picks up exactly where the old one was.

use tauri::{AppHandle, Manager, WebviewWindowBuilder};

pub const MAIN: &str = "main";

/// Shows the window, creating it first when Druto was in the tray.
pub fn show(app: &AppHandle) {
    let app2 = app.clone();
    // Windows must be created on the main thread.
    let _ = app.run_on_main_thread(move || {
        if let Some(w) = app2.get_webview_window(MAIN) {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
            return;
        }
        let Some(cfg) = app2.config().app.windows.iter().find(|w| w.label == MAIN).cloned() else { return };
        match WebviewWindowBuilder::from_config(&app2, &cfg).and_then(|b| b.build()) {
            Ok(w) => {
                let _ = w.set_focus();
            }
            Err(e) => crate::log_warn!("could not open the window: {e}"),
        }
    });
}
