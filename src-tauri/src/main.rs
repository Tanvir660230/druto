#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bridge;
mod engine;
mod manager;
mod media;
mod model;
mod tools;
mod torrent;

use manager::{AddReq, Manager, Snapshot};
use model::{is_torrent_source, Settings};
use parking_lot::Mutex;
use serde::Serialize;
use std::{path::Path, sync::Arc};
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager as _, State, WindowEvent,
};

type M<'a> = State<'a, Arc<Manager>>;

/// Magnet links and .torrent files Windows opened Druto with, waiting for the window.
#[derive(Default)]
struct Pending(Mutex<Vec<String>>);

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

/// Reads a video page: title, qualities with sizes, or the videos of a playlist.
#[tauri::command]
async fn media_probe(m: M<'_>, app: tauri::AppHandle, url: String, playlist: bool) -> Result<media::MediaProbe, String> {
    if model::is_protected(&url) {
        return Err("This site locks its videos (DRM), so they cannot be downloaded.".into());
    }
    let report = move |msg: String| {
        let _ = app.emit("tools", msg);
    };
    let found = m.tools.ensure(&m.client, &report).await?;
    match media::probe(&found, url.trim(), playlist).await {
        Err(e) if media::needs_update(&e) => {
            m.tools.update(&found.ytdlp).await;
            media::probe(&found, url.trim(), playlist).await
        }
        r => r,
    }
}

/// Adds every video of a playlist, together in a folder named after it.
#[tauri::command]
async fn add_playlist(m: M<'_>, url: String, format: String, dir: Option<String>, start: bool) -> Result<usize, String> {
    let found = m.tools.ensure(&m.client, &|_| {}).await?;
    let p = media::probe(&found, url.trim(), true).await?;
    if p.entries.is_empty() {
        return Err("This playlist has no videos Druto can see.".into());
    }
    let category = if media::is_audio(&format) { "Music" } else { "Video" };
    let base = dir.filter(|d| !d.trim().is_empty()).unwrap_or_else(|| m.default_dir_for(category));
    let folder = Path::new(&base).join(media::file_title(p.playlist.as_deref().unwrap_or("Playlist")));
    let folder = folder.to_string_lossy().to_string();
    for e in &p.entries {
        m.add(AddReq {
            url: e.url.clone(),
            kind: Some("media".into()),
            media_format: Some(format.clone()),
            title: (!e.title.is_empty()).then(|| e.title.clone()),
            dir: Some(folder.clone()),
            start,
            ..Default::default()
        })?;
    }
    Ok(p.entries.len())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TorrentInfo {
    name: String,
    size: u64,
    files: Vec<model::TorrentFile>,
}

/// A torrent's name and files, for choosing what to download.
#[tauri::command]
async fn torrent_info(m: M<'_>, src: String, referer: Option<String>, cookies: Option<String>) -> Result<TorrentInfo, String> {
    let src = src.trim().to_string();
    let lower = src.to_ascii_lowercase();
    let meta = if lower.starts_with("magnet:") || (src.len() == 40 && src.chars().all(|c| c.is_ascii_hexdigit())) {
        let magnet = if lower.starts_with("magnet:") { src.clone() } else { format!("magnet:?xt=urn:btih:{src}") };
        let s = m.snapshot().settings;
        let session = m.torrents.session(Path::new(&m.default_dir_for("Torrents")), s.speed_limit_kb * 1024).await?;
        let look = m.torrents.inspect(&session, torrent::Source::Magnet(magnet));
        match tokio::time::timeout(std::time::Duration::from_secs(40), look).await {
            Ok(r) => r?.0,
            Err(_) => return Err("No one sharing this torrent answered yet. You can still start it: Druto keeps looking.".into()),
        }
    } else if src.starts_with("http") {
        let d = model::Download { referer, cookies, ..blank_download() };
        torrent::meta_from_bytes(&m.fetch_torrent(&src, &d).await?)?
    } else {
        let b = std::fs::read(&src).map_err(|e| format!("Could not read {src}: {e}"))?;
        let meta = torrent::meta_from_bytes(&b)?;
        m.torrents.remember(&src, &b);
        meta
    };
    Ok(TorrentInfo { name: meta.name, size: meta.size, files: meta.files })
}

fn blank_download() -> model::Download {
    serde_json::from_value(serde_json::json!({
        "id": "", "url": "", "fileName": "", "dir": "", "size": null, "downloaded": 0, "status": "waiting",
        "error": null, "resumable": false, "segments": [], "validator": null, "referer": null, "cookies": null,
        "userAgent": null, "connections": 1, "checksum": null, "verified": null, "category": "", "addedAt": 0,
        "finishedAt": null, "immediate": false
    }))
    .expect("blank download")
}

#[tauri::command]
async fn refresh_link(m: M<'_>, id: String, url: String, referer: Option<String>, cookies: Option<String>, user_agent: Option<String>) -> Result<(), String> {
    m.inner().clone().refresh_link(&id, url, referer, cookies, user_agent).await
}

#[tauri::command]
async fn set_torrent_files(m: M<'_>, id: String, files: Vec<usize>) -> Result<(), String> {
    m.inner().clone().set_torrent_files(&id, files).await
}

/// What Druto will do with a link: "file", "media", "torrent" or "protected".
#[tauri::command]
fn link_kind(url: String) -> &'static str {
    let u = url.trim();
    if is_torrent_source(u) {
        "torrent"
    } else if model::is_protected(u) {
        "protected"
    } else if model::is_media_page(u) {
        "media"
    } else {
        "file"
    }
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
    if !p.exists() {
        return Err("The file is not there any more: it was moved or deleted.".into());
    }
    explorer(&format!("\"{}\"", p.display()))
}

#[tauri::command]
fn show_in_folder(m: M, id: String) -> Result<(), String> {
    let p = m.file_path(&id).ok_or("File not found")?;
    if p.is_dir() {
        explorer(&format!("\"{}\"", p.display()))
    } else if p.exists() {
        explorer(&format!("/select,\"{}\"", p.display()))
    } else {
        let dir = m.dir_of(&id).filter(|d| d.exists()).ok_or("The folder is not there any more.")?;
        explorer(&format!("\"{}\"", dir.display()))
    }
}

#[tauri::command]
async fn file_hash(m: M<'_>, id: String) -> Result<String, String> {
    let p = m.file_path(&id).ok_or("File not found")?;
    tokio::task::spawn_blocking(move || engine::sha256_file(&p)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn take_pending(p: State<Pending>) -> Vec<String> {
    std::mem::take(&mut *p.0.lock())
}

#[tauri::command]
fn cancel_shutdown() -> Result<(), String> {
    hidden("shutdown", &["/a"]).map(|_| ())
}

/// Makes Druto open magnet links and .torrent files (for this Windows user only).
#[tauri::command]
fn set_file_handler(on: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = exe.display().to_string();
    let open = format!("\"{exe}\" \"%1\"");
    let icon = format!("\"{exe}\",0");
    let k = |s: &str| format!("HKCU\\Software\\Classes\\{s}");
    if on {
        let set = |key: String, name: Option<&str>, value: &str| -> Result<String, String> {
            let mut a = vec!["add".to_string(), key];
            match name {
                Some(n) => a.extend(["/v".to_string(), n.to_string()]),
                None => a.push("/ve".to_string()),
            }
            a.extend(["/d".to_string(), value.to_string(), "/f".to_string()]);
            let args: Vec<&str> = a.iter().map(|x| x.as_str()).collect();
            hidden("reg", &args)
        };
        set(k("magnet"), None, "URL:Magnet link")?;
        set(k("magnet"), Some("URL Protocol"), "")?;
        set(k("magnet\\DefaultIcon"), None, &icon)?;
        set(k("magnet\\shell\\open\\command"), None, &open)?;
        set(k("Druto.Torrent"), None, "Torrent file")?;
        set(k("Druto.Torrent\\DefaultIcon"), None, &icon)?;
        set(k("Druto.Torrent\\shell\\open\\command"), None, &open)?;
        set(k(".torrent"), None, "Druto.Torrent")?;
    } else {
        // Only undo what Druto set: another torrent program's settings stay.
        let ours = hidden("reg", &["query", &k("magnet\\shell\\open\\command"), "/ve"]).map(|o| o.contains(&exe)).unwrap_or(false);
        if ours {
            let _ = hidden("reg", &["delete", &k("magnet"), "/f"]);
        }
        let torrent_ours = hidden("reg", &["query", &k(".torrent"), "/ve"]).map(|o| o.contains("Druto.Torrent")).unwrap_or(false);
        if torrent_ours {
            let _ = hidden("reg", &["delete", &k(".torrent"), "/ve", "/f"]);
        }
        let _ = hidden("reg", &["delete", &k("Druto.Torrent"), "/f"]);
    }
    Ok(())
}

/// Runs a Windows tool without flashing a console window.
fn hidden(program: &str, args: &[&str]) -> Result<String, String> {
    let mut c = std::process::Command::new(program);
    c.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let out = c.output().map_err(|e| format!("Could not run {program}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{program} failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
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

/// Magnet links and .torrent files among the program's arguments.
fn torrent_args(args: &[String]) -> Vec<String> {
    args.iter()
        .skip(1)
        .map(|a| a.trim().to_string())
        .filter(|a| a.to_ascii_lowercase().starts_with("magnet:") || (is_torrent_source(a) && Path::new(a).is_file()))
        .collect()
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            // Druto is already open and Windows handed it a magnet link or .torrent file.
            bridge::show_window(app);
            for a in torrent_args(&args) {
                let _ = app.emit("add-request", serde_json::json!({ "url": a }));
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .manage(Pending::default())
        .setup(|app| {
            let m = Manager::new(app.handle().clone());
            app.manage(m.clone());
            m.start_loops();
            let port = m.st.lock().settings.port;
            tauri::async_runtime::spawn(bridge::serve(m.clone(), port));
            let args: Vec<String> = std::env::args().collect();
            app.state::<Pending>().0.lock().extend(torrent_args(&args));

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
            snapshot,
            add,
            link_kind,
            probe,
            media_probe,
            add_playlist,
            torrent_info,
            refresh_link,
            set_torrent_files,
            pause,
            resume,
            restart,
            remove,
            enqueue,
            set_queue,
            set_settings,
            open_file,
            show_in_folder,
            file_hash,
            take_pending,
            cancel_shutdown,
            set_file_handler
        ])
        .run(tauri::generate_context!())
        .expect("error while running Druto");
}
