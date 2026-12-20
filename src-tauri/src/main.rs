#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bridge;
mod browsers;
mod engine;
mod logx;
mod manager;
mod media;
mod model;
mod tools;
mod torrent;
mod window;
mod winutil;

use manager::{AddReq, Manager, Snapshot};
use model::{is_torrent_source, Settings};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
    time::Duration,
};
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager as _, RunEvent, State, WindowEvent,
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

/// Reads a video page: title, qualities with sizes, or the videos of a playlist.
#[tauri::command]
async fn media_probe(m: M<'_>, app: AppHandle, url: String, playlist: bool) -> Result<media::MediaProbe, String> {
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

/// Fetches the video tools now (first-run screen), instead of on the first video.
#[tauri::command]
async fn prepare_tools(m: M<'_>, app: AppHandle) -> Result<(), String> {
    let report = move |msg: String| {
        let _ = app.emit("tools", msg);
    };
    m.tools.ensure(&m.client, &report).await.map(|_| ())
}

/// Adds every video of a playlist, together in a folder named after it. They
/// run a few at a time ("Downloads at once"), never all together.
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
        match tokio::time::timeout(Duration::from_secs(40), look).await {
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

/// A .torrent file dragged onto the window: kept in Druto's folder, returns its path.
#[tauri::command]
fn save_dropped_torrent(app: AppHandle, name: String, bytes: Vec<u8>) -> Result<String, String> {
    torrent::meta_from_bytes(&bytes)?;
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?.join("dropped");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let safe = engine::sanitize(&name);
    let p = dir.join(format!("{}-{}", &uuid::Uuid::new_v4().to_string()[..8], if safe.is_empty() { "dropped.torrent".into() } else { safe }));
    std::fs::write(&p, bytes).map_err(|e| e.to_string())?;
    Ok(p.to_string_lossy().to_string())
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
fn start_now(m: M, ids: Vec<String>) {
    m.start_now(&ids)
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
fn set_queue(app: AppHandle, m: M, on: bool) {
    m.set_queue(on);
    refresh_tray(&app);
}

#[tauri::command]
fn set_settings(app: AppHandle, m: M, settings: Settings) {
    m.set_settings(settings);
    refresh_tray(&app);
}

/// Browser downloads waiting for the window ("show this window first").
#[tauri::command]
fn take_requests(m: M) -> Vec<bridge::AddBody> {
    m.requests.lock().drain(..).collect()
}

#[tauri::command]
fn set_ui_language(app: AppHandle, m: M, lang: String) {
    *m.lang.lock() = if lang.starts_with("bn") { "bn".into() } else { "en".into() };
    refresh_tray(&app);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    version: &'static str,
    port: u32,
    autostart: bool,
    tools_ready: bool,
    crash: Option<String>,
    log_dir: String,
    default_port: u16,
}

#[tauri::command]
fn app_info(m: M) -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION"),
        port: m.port.load(Ordering::SeqCst),
        autostart: winutil::autostart_on(),
        tools_ready: m.tools.ready(),
        crash: logx::take_crash(),
        log_dir: logx::dir().map(|d| d.to_string_lossy().to_string()).unwrap_or_default(),
        default_port: Settings::default().port,
    }
}

#[tauri::command]
fn set_autostart(on: bool) -> Result<(), String> {
    winutil::set_autostart(on)
}

#[tauri::command]
fn open_logs() -> Result<(), String> {
    let d = logx::dir().ok_or("No log folder")?;
    explorer(&format!("\"{}\"", d.display()))
}

/// Where Druto keeps its own copy of the extension for adding it by hand.
fn extension_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().app_local_data_dir().map(|d| d.join("browser-extension")).map_err(|e| e.to_string())
}

#[tauri::command]
fn browser_status(m: M) -> Vec<browsers::Row> {
    browsers::status(&m.browsers)
}

/// Saves the extension for "Load unpacked" and opens the browser on its
/// extensions page. Answers the folder, for the window to copy.
#[tauri::command]
fn add_extension(app: AppHandle, browser: String) -> Result<String, String> {
    let dir = extension_dir(&app)?;
    browsers::write_extension(&dir).map_err(|e| format!("Could not save the extension: {e}"))?;
    browsers::open_extensions_page(&browser)?;
    Ok(dir.to_string_lossy().to_string())
}

/// The folder, for the window to copy before the browser takes the focus.
#[tauri::command]
fn extension_folder(app: AppHandle) -> Result<String, String> {
    extension_dir(&app).map(|d| d.to_string_lossy().to_string())
}

#[tauri::command]
fn open_extension_folder(app: AppHandle) -> Result<(), String> {
    let dir = extension_dir(&app)?;
    browsers::write_extension(&dir).map_err(|e| format!("Could not save the extension: {e}"))?;
    explorer(&format!("\"{}\"", dir.display()))
}

/// Opens a web page (help, the extension stores) in the default browser.
#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    if !url.starts_with("https://") || url.contains('"') {
        return Err("Only https links can be opened".into());
    }
    explorer(&format!("\"{url}\""))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateInfo {
    version: String,
    notes: Option<String>,
}

#[tauri::command]
async fn check_update(app: AppHandle) -> Result<Option<UpdateInfo>, String> {
    use tauri_plugin_updater::UpdaterExt;
    let u = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| format!("Could not check for updates: {e}"))?;
    if let Some(u) = &u {
        crate::log_info!("update available: {}", u.version);
    }
    Ok(u.map(|u| UpdateInfo { version: u.version.clone(), notes: u.body.clone() }))
}

/// Downloads the new version, checks its signature, saves the download list
/// and restarts into the new version (running downloads carry on).
#[tauri::command]
async fn install_update(app: AppHandle, m: M<'_>) -> Result<(), String> {
    use tauri_plugin_updater::UpdaterExt;
    let u = app
        .updater()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| format!("Could not check for updates: {e}"))?
        .ok_or("Druto is already up to date")?;
    let a = app.clone();
    let mut got = 0u64;
    let mut last = 0u64;
    let bytes = u
        .download(
            move |n, total| {
                got += n as u64;
                let pct = total.map(|t| got * 100 / t.max(1)).unwrap_or(0);
                if pct != last {
                    last = pct;
                    let _ = a.emit("update-progress", pct);
                }
            },
            || {},
        )
        .await
        .map_err(|e| format!("Could not download the update: {e}"))?;
    crate::log_info!("installing update {}", u.version);
    m.shutdown();
    u.install(bytes).map_err(|e| format!("Could not install the update: {e}"))?;
    app.restart();
}

#[tauri::command]
fn quit_app(app: AppHandle, m: M) {
    m.shutdown();
    app.exit(0);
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
fn cancel_shutdown() -> Result<(), String> {
    hidden("shutdown", &["/a"]).map(|_| ())
}

/// Makes Druto open magnet links and .torrent files (for this Windows user only).
#[tauri::command]
fn set_file_handler(on: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        use winutil::reg;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?.display().to_string();
        let open = format!("\"{exe}\" \"%1\"");
        let icon = format!("\"{exe}\",0");
        let k = |s: &str| format!("Software\\Classes\\{s}");
        if on {
            reg::set(&k("magnet"), None, "URL:Magnet link")?;
            reg::set(&k("magnet"), Some("URL Protocol"), "")?;
            reg::set(&k("magnet\\DefaultIcon"), None, &icon)?;
            reg::set(&k("magnet\\shell\\open\\command"), None, &open)?;
            reg::set(&k("Druto.Torrent"), None, "Torrent file")?;
            reg::set(&k("Druto.Torrent\\DefaultIcon"), None, &icon)?;
            reg::set(&k("Druto.Torrent\\shell\\open\\command"), None, &open)?;
            reg::set(&k(".torrent"), None, "Druto.Torrent")?;
        } else {
            // Only undo what Druto set: another torrent program's settings stay.
            if reg::get(&k("magnet\\shell\\open\\command"), None).is_some_and(|v| v.contains(&exe)) {
                reg::delete_tree(&k("magnet"));
            }
            if reg::get(&k(".torrent"), None).as_deref() == Some("Druto.Torrent") {
                reg::delete_tree(&k(".torrent"));
            }
            reg::delete_tree(&k("Druto.Torrent"));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = on;
        Err("Only on Windows".into())
    }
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

/// Hands links to the window's add dialog (queued, so none is lost).
fn offer(app: &AppHandle, urls: Vec<String>) {
    if urls.is_empty() {
        return;
    }
    if let Some(m) = app.try_state::<Arc<Manager>>() {
        let mut q = m.requests.lock();
        for url in urls {
            q.push_back(bridge::AddBody { url, file_name: None, referer: None, cookies: None, user_agent: None, size: None, mime: None, kind: None, check: false });
        }
    }
    window::show(app);
    let _ = app.emit("add-request", ());
}

/* ---------------- tray ---------------- */

const LIMITS: [u64; 6] = [0, 256, 512, 1024, 2048, 5120];

fn tray_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let m = app.state::<Arc<Manager>>();
    let bn = m.lang.lock().starts_with("bn");
    let s = m.st.lock().settings.clone();
    let queue_on = m.st.lock().queue_running;
    let t = |en: &'static str, b: &'static str| if bn { b } else { en };
    let limit_items: Vec<CheckMenuItem<tauri::Wry>> = LIMITS
        .iter()
        .map(|kb| {
            let label = match kb {
                0 => t("No limit", "কোনো সীমা নেই").to_string(),
                k if *k >= 1024 => format!("{} MB/s", k / 1024),
                k => format!("{k} KB/s"),
            };
            CheckMenuItem::with_id(app, format!("lim:{kb}"), label, true, s.speed_limit_kb == *kb, None::<&str>)
        })
        .collect::<Result<_, _>>()?;
    let refs: Vec<&dyn tauri::menu::IsMenuItem<tauri::Wry>> = limit_items.iter().map(|i| i as &dyn tauri::menu::IsMenuItem<tauri::Wry>).collect();
    let limits = Submenu::with_items(app, t("Speed limit", "স্পিড লিমিট"), true, &refs)?;
    Menu::with_items(
        app,
        &[
            &MenuItem::with_id(app, "show", t("Open Druto", "Druto খুলুন"), true, None::<&str>)?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "pause-all", t("Pause all", "সব থামান"), true, None::<&str>)?,
            &MenuItem::with_id(app, "resume-all", t("Resume all", "সব আবার চালান"), true, None::<&str>)?,
            &MenuItem::with_id(
                app,
                "queue",
                if queue_on { t("Stop the queue", "কিউ বন্ধ করুন") } else { t("Start the queue", "কিউ চালু করুন") },
                true,
                None::<&str>,
            )?,
            &limits,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "quit", t("Quit Druto", "Druto বন্ধ করুন"), true, None::<&str>)?,
        ],
    )
}

fn refresh_tray(app: &AppHandle) {
    if let (Some(tray), Ok(menu)) = (app.tray_by_id("main"), tray_menu(app)) {
        let _ = tray.set_menu(Some(menu));
    }
}

fn on_tray_menu(app: &AppHandle, id: &str) {
    let Some(m) = app.try_state::<Arc<Manager>>() else { return };
    let m = m.inner().clone();
    match id {
        "show" => window::show(app),
        "pause-all" => m.all(false),
        "resume-all" => m.all(true),
        "queue" => {
            let on = !m.st.lock().queue_running;
            m.set_queue(on);
        }
        "quit" => {
            m.shutdown();
            app.exit(0);
            return;
        }
        x => {
            if let Some(kb) = x.strip_prefix("lim:").and_then(|k| k.parse().ok()) {
                m.set_speed_limit(kb);
            }
        }
    }
    refresh_tray(app);
}

/// Keeps the tray tooltip up to date: what is downloading and how fast.
fn tray_ticker(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last = String::new();
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(m) = app.try_state::<Arc<Manager>>() else { continue };
            let (running, waiting, speed) = m.counts();
            let bn = m.lang.lock().starts_with("bn");
            let tip = if running == 0 && waiting == 0 {
                if bn { "Druto: কিছু নামছে না".to_string() } else { "Druto: nothing downloading".to_string() }
            } else {
                let sp = if speed >= 1_048_576.0 { format!("{:.1} MB/s", speed / 1_048_576.0) } else { format!("{:.0} KB/s", speed / 1024.0) };
                if bn {
                    format!("Druto: {running}টা নামছে, {waiting}টা অপেক্ষায় · {sp}")
                } else {
                    format!("Druto: {running} downloading, {waiting} waiting · {sp}")
                }
            };
            if tip != last {
                if let Some(t) = app.tray_by_id("main") {
                    let _ = t.set_tooltip(Some(&tip));
                }
                last = tip;
            }
        }
    });
}

/* ---------------- clipboard ---------------- */

/// "Watch the clipboard": a link to a file copied anywhere opens the add dialog.
fn clipboard_watcher(app: AppHandle) {
    std::thread::spawn(move || {
        let mut seq = winutil::clipboard_seq();
        let mut last = String::new();
        loop {
            std::thread::sleep(Duration::from_millis(900));
            let now = winutil::clipboard_seq();
            if now == seq {
                continue;
            }
            seq = now;
            let Some(m) = app.try_state::<Arc<Manager>>() else { continue };
            if !m.st.lock().settings.clipboard_watch {
                continue;
            }
            let Some(text) = winutil::clipboard_text() else { continue };
            let url = text.trim().to_string();
            if url == last || url.contains(char::is_whitespace) || !model::looks_downloadable(&url) {
                continue;
            }
            // Druto's own "Copy link" copies links it already has.
            if m.st.lock().downloads.iter().any(|d| d.url == url) {
                continue;
            }
            last = url.clone();
            offer(&app, vec![url]);
        }
    });
}

fn main() {
    let local = dirs::data_local_dir().unwrap_or_else(std::env::temp_dir).join("app.druto.downloader");
    logx::init(&local.join("logs"));
    crate::log_info!("Druto {} starting on {} {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH);

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            // Druto is already open: show it, and take any magnet link or .torrent file Windows handed over.
            let links = torrent_args(&args);
            if links.is_empty() {
                window::show(app);
            } else {
                offer(app, links);
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let m = Manager::new(app.handle().clone());
            app.manage(m.clone());
            m.start_loops();
            // A copy added by hand is refreshed here, so it gets each update of Druto
            // (the browser loads the new files the next time it starts).
            if let Ok(dir) = extension_dir(app.handle()) {
                if dir.is_dir() {
                    if let Err(e) = browsers::write_extension(&dir) {
                        crate::log_warn!("could not refresh the extension copy: {e}");
                    }
                }
            }
            let port = m.st.lock().settings.port;
            tauri::async_runtime::spawn(bridge::serve(m.clone(), port));

            // Notification buttons: open the finished file or its folder.
            {
                use tauri_plugin_notification::{Action, ActionType, NotificationExt};
                let types = vec![
                    ActionType::builder("done").actions(vec![Action::builder("open", "Open").build(), Action::builder("folder", "Show in folder").build()]).build(),
                    ActionType::builder("done-bn").actions(vec![Action::builder("open", "খুলুন").build(), Action::builder("folder", "ফোল্ডারে দেখুন").build()]).build(),
                ];
                let _ = app.notification().register_action_types(types);
                let h = app.handle().clone();
                let _ = app.notification().on_action(move |a| {
                    let Some(m) = h.try_state::<Arc<Manager>>() else { return };
                    let Some(id) = a.notification().and_then(|n| m.note_target(n.id())) else {
                        window::show(&h);
                        return;
                    };
                    let path = m.file_path(&id);
                    match (a.action_id(), path) {
                        ("folder", Some(p)) if p.exists() => {
                            let _ = explorer(&format!("/select,\"{}\"", p.display()));
                        }
                        ("open" | "tap", Some(p)) if p.exists() => {
                            let _ = explorer(&format!("\"{}\"", p.display()));
                        }
                        _ => window::show(&h),
                    }
                });
            }

            let args: Vec<String> = std::env::args().collect();
            let links = torrent_args(&args);
            let minimized = args.iter().any(|a| a == "--minimized");
            if !links.is_empty() {
                offer(app.handle(), links);
            } else if !minimized {
                window::show(app.handle());
            }

            let mut tray = TrayIconBuilder::with_id("main")
                .tooltip("Druto Download Manager")
                .menu(&tray_menu(app.handle())?)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| on_tray_menu(app, e.id.as_ref()))
                .on_tray_icon_event(|tray, ev| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                        window::show(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            tray_ticker(app.handle().clone());
            clipboard_watcher(app.handle().clone());
            Ok(())
        })
        .on_window_event(|w, e| {
            if let WindowEvent::CloseRequested { api, .. } = e {
                let app = w.app_handle();
                let Some(m) = app.try_state::<Arc<Manager>>() else { return };
                let (to_tray, tip_shown) = {
                    let s = &m.st.lock().settings;
                    (s.close_to_tray, s.tray_tip_shown)
                };
                if !to_tray {
                    api.prevent_close();
                    m.shutdown();
                    app.exit(0);
                    return;
                }
                // The window really closes (its memory is freed); Druto stays in the tray.
                if !tip_shown {
                    use tauri_plugin_notification::NotificationExt;
                    let bn = m.lang.lock().starts_with("bn");
                    let (title, body) = if bn {
                        ("Druto ট্রেতে চলছে", "ব্রাউজার থেকে ডাউনলোড নিতে Druto চালু থাকে। পুরো বন্ধ করতে ট্রে আইকনে রাইট-ক্লিক করে Quit চাপুন।")
                    } else {
                        ("Druto is still running", "It stays in the tray so your browser can hand it downloads. To quit, right-click the tray icon and choose Quit.")
                    };
                    let _ = app.notification().builder().title(title).body(body).show();
                    let s = Settings { tray_tip_shown: true, ..m.st.lock().settings.clone() };
                    m.set_settings(s);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            snapshot,
            add,
            link_kind,
            probe,
            media_probe,
            prepare_tools,
            add_playlist,
            torrent_info,
            save_dropped_torrent,
            refresh_link,
            set_torrent_files,
            pause,
            resume,
            start_now,
            restart,
            remove,
            enqueue,
            set_queue,
            set_settings,
            take_requests,
            set_ui_language,
            app_info,
            browser_status,
            add_extension,
            open_extension_folder,
            extension_folder,
            set_autostart,
            open_logs,
            open_url,
            check_update,
            install_update,
            quit_app,
            open_file,
            show_in_folder,
            file_hash,
            cancel_shutdown,
            set_file_handler
        ])
        .build(tauri::generate_context!())
        .expect("error while starting Druto");

    app.run(|app, ev| {
        if let RunEvent::ExitRequested { code, api, .. } = ev {
            // The last window closing is not quitting: Druto keeps working in the tray.
            if code.is_none() {
                api.prevent_exit();
            } else if let Some(m) = app.try_state::<Arc<Manager>>() {
                m.shutdown();
            }
        }
    });
}
