#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bridge;
mod engine;
mod manager;
mod model;

use manager::{AddReq, Manager, Snapshot};
use model::Settings;
use std::sync::Arc;
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Manager as _, State, WindowEvent,
};

type M<'a> = State<'a, Arc<Manager>>;

#[tauri::command]
fn snapshot(m: M) -> Snapshot {
    m.snapshot()
}

#[tauri::command]
fn add(m: M, req: AddReq) -> Result<String, String> {
    m.add(req)
}

#[tauri::command]
async fn probe(m: M<'_>, url: String, referer: Option<String>, cookies: Option<String>, user_agent: Option<String>) -> Result<engine::Probe, String> {
    let headers = engine::build_headers(&engine::ReqInfo { referer, cookies, user_agent });
    let mut p = engine::probe(&m.client, url.trim(), &headers).await?;
    let name = p
        .file_name
        .as_deref()
        .map(engine::sanitize)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| engine::name_from_url(&p.final_url));
    p.file_name = Some(engine::ensure_ext(name, p.mime.as_deref()));
    Ok(p)
}

#[tauri::command]
fn pause(m: M, ids: Vec<String>) {
    m.pause(&ids)
}

#[tauri::command]
fn resume(m: M, ids: Vec<String>) {
    m.resume(&ids)
}

#[tauri::command]
fn restart(m: M, id: String) {
    m.restart(&id)
}

#[tauri::command]
fn remove(m: M, ids: Vec<String>, delete_files: bool) {
    m.remove(&ids, delete_files)
}

#[tauri::command]
fn enqueue(m: M, ids: Vec<String>) {
    m.enqueue(&ids)
}

#[tauri::command]
fn set_queue(m: M, on: bool) {
    m.set_queue(on)
}

#[tauri::command]
fn set_settings(m: M, settings: Settings) {
    m.set_settings(settings)
}

#[tauri::command]
fn open_file(m: M, id: String) -> Result<(), String> {
    let p = m.file_path(&id).ok_or("File not found")?;
    explorer(&format!("\"{}\"", p.display()))
}

#[tauri::command]
fn show_in_folder(m: M, id: String) -> Result<(), String> {
    let p = m.file_path(&id).ok_or("File not found")?;
    if p.is_dir() {
        explorer(&format!("\"{}\"", p.display()))
    } else {
        explorer(&format!("/select,\"{}\"", p.display()))
    }
}

#[tauri::command]
async fn file_hash(m: M<'_>, id: String) -> Result<String, String> {
    let p = m.file_path(&id).ok_or("File not found")?;
    tokio::task::spawn_blocking(move || engine::sha256_file(&p)).await.map_err(|e| e.to_string())?
}

fn explorer(arg: &str) -> Result<(), String> {
    let mut c = std::process::Command::new("explorer.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.raw_arg(arg);
    }
    #[cfg(not(windows))]
    c.arg(arg.trim_matches('"'));
    c.spawn().map(|_| ()).map_err(|e| e.to_string())
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| bridge::show_window(app)))
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let m = Manager::new(app.handle().clone());
            app.manage(m.clone());
            m.start_loops();
            let port = m.st.lock().settings.port;
            tauri::async_runtime::spawn(bridge::serve(m.clone(), port));

            let show = MenuItem::with_id(app, "show", "Open Druto", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &quit])?;
            let mut tray = TrayIconBuilder::with_id("main")
                .tooltip("Druto Download Manager")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| match e.id.as_ref() {
                    "show" => bridge::show_window(app),
                    "quit" => {
                        if let Some(m) = app.try_state::<Arc<Manager>>() {
                            m.save_if_dirty();
                        }
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, ev| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                        bridge::show_window(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            Ok(())
        })
        .on_window_event(|w, e| {
            // Closing the window keeps Druto in the tray so the browser can still hand over downloads.
            if let WindowEvent::CloseRequested { api, .. } = e {
                let _ = w.hide();
                api.prevent_close();
            }
        })
        .invoke_handler(tauri::generate_handler![
            snapshot, add, probe, pause, resume, restart, remove, enqueue, set_queue, set_settings, open_file,
            show_in_folder, file_hash
        ])
        .run(tauri::generate_context!())
        .expect("error while running Druto");
}
