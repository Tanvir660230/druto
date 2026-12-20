//! Keeps the download list, runs the queue and the schedule, saves state to disk
//! and tells the window what changed. Plain files, video sites and torrents all
//! go through here; each has its own engine.

use crate::engine::{self, Ctx, Job, Limiter, ReqInfo};
use crate::media::{self, MediaJob};
use crate::model::*;
use crate::tools::Tools;
use crate::torrent::{self, Source, TJob, Torrents};
use crate::winutil;
use parking_lot::Mutex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicI32, AtomicU32, Ordering},
        Arc,
    },
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager as _};

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    id: String,
    downloaded: u64,
    size: Option<u64>,
    speed: f64,
    /// Connections for files, people sharing for torrents.
    conns: u32,
    segments: Vec<Segment>,
    phase: Option<String>,
    files: Vec<u64>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub downloads: Vec<Download>,
    pub settings: Settings,
    pub queue_running: bool,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    downloads: Vec<Download>,
    settings: Settings,
    queue_running: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AddReq {
    pub url: String,
    pub file_name: Option<String>,
    pub dir: Option<String>,
    pub connections: Option<u32>,
    pub checksum: Option<String>,
    #[serde(default = "yes")]
    pub start: bool,
    pub referer: Option<String>,
    pub cookies: Option<String>,
    pub user_agent: Option<String>,
    /// "file", "media" or "torrent"; worked out from the link when missing.
    pub kind: Option<String>,
    pub media_format: Option<String>,
    /// The video's title, when the window already read it.
    pub title: Option<String>,
    pub only_files: Option<Vec<usize>>,
    pub mime: Option<String>,
}

fn yes() -> bool {
    true
}

/// A download that is running right now, with its engine's live state.
enum Live {
    Http(Arc<Job>),
    Media(Arc<MediaJob>),
    Torrent(Arc<TJob>),
}

impl Live {
    fn stop(&self) {
        match self {
            Live::Http(j) => j.stop.store(true, Ordering::SeqCst),
            Live::Media(j) => j.halt(),
            Live::Torrent(j) => j.stop.store(true, Ordering::SeqCst),
        }
    }
}

pub struct State {
    pub downloads: Vec<Download>,
    pub settings: Settings,
    pub queue_running: bool,
    jobs: HashMap<String, Live>,
    speed: HashMap<String, (u64, f64)>,
    dirty: bool,
    /// Whether the clock was inside the schedule window at the last check.
    sched_inside: Option<bool>,
    /// The queue started something since it was switched on.
    queue_worked: bool,
}

pub struct Manager {
    pub app: AppHandle,
    pub st: Mutex<State>,
    pub client: Client,
    limiter: Arc<Limiter>,
    path: PathBuf,
    pub tools: Tools,
    pub torrents: Torrents,
    /// The window's language ("en" or "bn"), for notifications.
    pub lang: Mutex<String>,
    /// Downloads the browser sent while "show this window first" is on, waiting for the window.
    pub requests: Mutex<VecDeque<crate::bridge::AddBody>>,
    notes: Mutex<HashMap<i32, String>>,
    next_note: AtomicI32,
    /// The port the browser bridge really listens on (the next free one if the usual is taken).
    pub port: AtomicU32,
    /// Which browsers' extensions have talked to Druto.
    pub browsers: crate::browsers::Seen,
}

enum Outcome {
    Done,
    Stopped,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn default_dir(s: &Settings, category: &str) -> String {
    let base = PathBuf::from(&s.dir);
    let p = if s.categorize || category == "Torrents" { base.join(category) } else { base };
    p.to_string_lossy().to_string()
}

fn empty(o: Option<String>) -> Option<String> {
    o.filter(|x| !x.trim().is_empty())
}

fn stem(name: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 => name[..i].to_string(),
        _ => name.to_string(),
    }
}

/// The name a magnet link gives itself (`dn=`), if any.
fn magnet_name(m: &str) -> Option<String> {
    let q = m.split_once('?')?.1;
    q.split('&')
        .find_map(|kv| kv.strip_prefix("dn="))
        .map(|v| percent_encoding::percent_decode_str(&v.replace('+', " ")).decode_utf8_lossy().to_string())
        .map(|n| engine::sanitize(&n))
        .filter(|n| !n.is_empty())
}

/// The folder a torrent's files are in.
fn torrent_out(d: &Download) -> PathBuf {
    if let Some(o) = &d.out_dir {
        return PathBuf::from(o);
    }
    // Saved before Druto remembered the folder: work it out the way it was chosen then.
    let multi = d.torrent_files.iter().filter(|f| !f.name.is_empty()).count() > 1;
    if multi {
        Path::new(&d.dir).join(engine::sanitize(&d.file_name))
    } else {
        PathBuf::from(&d.dir)
    }
}

fn in_window(hm: &str, start: &str, stop: &str) -> bool {
    if start <= stop {
        start <= hm && hm < stop
    } else {
        hm >= start || hm < stop
    }
}

fn fmt_size(n: u64) -> String {
    let gb = n as f64 / 1_073_741_824.0;
    if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.0} MB", n as f64 / 1_048_576.0)
    }
}

impl Manager {
    pub fn new(app: AppHandle) -> Arc<Self> {
        let dir = app.path().app_data_dir().unwrap_or_else(|_| std::env::temp_dir().join("druto"));
        let local = app.path().app_local_data_dir().unwrap_or_else(|_| dir.clone());
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("downloads.json");
        let saved: Saved = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let mut downloads = saved.downloads;
        for d in downloads.iter_mut() {
            // Downloads that were running when Druto (or the PC) stopped carry on by themselves.
            if d.status == Status::Running {
                d.status = Status::Waiting;
            }
        }
        let client = Client::builder()
            // One TCP connection per range: HTTP/2 would squeeze every range into one connection.
            .http1_only()
            .connect_timeout(Duration::from_secs(15))
            .pool_max_idle_per_host(64)
            .tcp_nodelay(true)
            .redirect(reqwest::redirect::Policy::limited(15))
            .build()
            .expect("http client");
        let limiter = Arc::new(Limiter::new(saved.settings.speed_limit_kb * 1024));
        Arc::new(Self {
            app,
            st: Mutex::new(State {
                downloads,
                settings: saved.settings,
                queue_running: saved.queue_running,
                jobs: HashMap::new(),
                speed: HashMap::new(),
                dirty: false,
                sched_inside: None,
                queue_worked: false,
            }),
            client,
            limiter,
            path,
            tools: Tools::new(local.join("tools")),
            browsers: crate::browsers::Seen::load(dir.join("browsers.json")),
            torrents: Torrents::new(dir),
            lang: Mutex::new("en".into()),
            requests: Mutex::new(VecDeque::new()),
            notes: Mutex::new(HashMap::new()),
            next_note: AtomicI32::new(1),
            port: AtomicU32::new(0),
        })
    }

    /// Saves the list before Druto quits, with running downloads still marked
    /// running so they carry on next time. Helper programs (yt-dlp, ffmpeg) sit in
    /// job objects that Windows ends together with Druto.
    pub fn shutdown(&self) {
        self.st.lock().dirty = true;
        self.save_if_dirty();
        crate::log_info!("quit");
    }

    pub fn start_loops(self: &Arc<Self>) {
        let m = self.clone();
        tauri::async_runtime::spawn(async move {
            let mut i = 0u64;
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                i += 1;
                // Progress, saving and the schedule must keep going even after a bug in one of them.
                let step = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    m.tick();
                    if i.is_multiple_of(6) {
                        m.save_if_dirty();
                    }
                    if i % 20 == 1 {
                        m.schedule();
                    }
                }));
                if step.is_err() {
                    crate::log_warn!("the 500 ms loop hit an internal error and carried on");
                }
            }
        });
        self.pump();
    }

    pub fn snapshot(&self) -> Snapshot {
        let st = self.st.lock();
        Snapshot { downloads: st.downloads.clone(), settings: st.settings.clone(), queue_running: st.queue_running }
    }

    pub fn emit_list(&self) {
        let _ = self.app.emit("downloads", self.snapshot());
    }

    fn tick(&self) {
        let mut out = vec![];
        let mut list_changed = false;
        {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            for (id, live) in st.jobs.iter() {
                let (got, size, conns, segs, phase, files, src_speed, meta) = match live {
                    Live::Http(job) => {
                        let segs = job.segs.lock().clone();
                        let got: u64 = segs.iter().map(|s| s.done).sum();
                        (got, None, job.conns.load(Ordering::Relaxed), Some(segs), None, None, None, None)
                    }
                    Live::Media(j) => {
                        let t = j.total.load(Ordering::Relaxed);
                        let phase = j.phase.lock().clone();
                        (j.downloaded.load(Ordering::Relaxed), (t > 0).then_some(t), 0, None, phase, None, Some(j.speed.load(Ordering::Relaxed)), None)
                    }
                    Live::Torrent(j) => {
                        let t = j.total.load(Ordering::Relaxed);
                        let phase = j.phase.lock().clone();
                        let files = j.files_done.lock().clone();
                        let meta = j.meta.lock().take();
                        (j.progress.load(Ordering::Relaxed), (t > 0).then_some(t), j.peers.load(Ordering::Relaxed), None, phase, Some(files), Some(j.speed.load(Ordering::Relaxed)), meta)
                    }
                };
                let (last, prev) = st.speed.get(id).copied().unwrap_or((got, -1.0));
                let inst = match src_speed {
                    // Checking pieces already on disk is not download speed.
                    Some(_) if phase.is_some() => 0.0,
                    Some(s) => s as f64,
                    None => got.saturating_sub(last) as f64 * 2.0,
                };
                let sp = if prev < 0.0 { inst } else { prev * 0.6 + inst * 0.4 };
                st.speed.insert(id.clone(), (got, sp));
                if let Some(d) = st.downloads.iter_mut().find(|d| &d.id == id) {
                    if let Some(m) = meta {
                        if !d.name_locked {
                            d.file_name = engine::sanitize(&m.name);
                        }
                        d.info_hash = Some(m.info_hash);
                        d.torrent_files = m.files;
                        let all = d.only_files.is_empty();
                        for (i, f) in d.torrent_files.iter_mut().enumerate() {
                            f.selected = !f.name.is_empty() && (all || d.only_files.contains(&i));
                        }
                        d.size = Some(d.torrent_files.iter().filter(|f| f.selected).map(|f| f.size).sum());
                        list_changed = true;
                    }
                    if let Some(s) = size {
                        d.size = Some(s);
                    }
                    if let Some(s) = &segs {
                        d.segments = s.clone();
                    }
                    if let Some(f) = &files {
                        for (tf, done) in d.torrent_files.iter_mut().zip(f) {
                            tf.done = *done;
                        }
                    }
                    d.downloaded = got;
                    out.push(Progress {
                        id: id.clone(),
                        downloaded: got,
                        size: d.size,
                        speed: sp,
                        conns,
                        segments: segs.unwrap_or_default(),
                        phase,
                        files: files.unwrap_or_default(),
                    });
                }
                st.dirty = true;
            }
            // Remember the folder a torrent chose, so resuming (even after a crash) finds its files.
            for (id, live) in st.jobs.iter() {
                let Live::Torrent(j) = live else { continue };
                let Some(o) = j.out.lock().clone() else { continue };
                if let Some(d) = st.downloads.iter_mut().find(|d| &d.id == id && d.out_dir.is_none()) {
                    d.out_dir = Some(o.to_string_lossy().to_string());
                }
            }
        }
        if list_changed {
            self.emit_list();
        }
        if !out.is_empty() {
            let _ = self.app.emit("progress", &out);
        }
    }

    pub fn save_if_dirty(&self) {
        let data = {
            let mut st = self.st.lock();
            if !st.dirty {
                return;
            }
            st.dirty = false;
            serde_json::to_vec(&Saved {
                downloads: st.downloads.clone(),
                settings: st.settings.clone(),
                queue_running: st.queue_running,
            })
        };
        if let Ok(bytes) = data {
            let tmp = self.path.with_extension("json.tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &self.path);
            }
        }
    }

    fn mark(&self) {
        self.st.lock().dirty = true;
        self.emit_list();
    }

    pub fn add(self: &Arc<Self>, req: AddReq) -> Result<String, String> {
        let url = req.url.trim().to_string();
        let is_http = url.starts_with("http://") || url.starts_with("https://");
        let mime = req.mime.clone().unwrap_or_default();
        let kind = match req.kind.as_deref() {
            Some("media") => Kind::Media,
            Some("torrent") => Kind::Torrent,
            Some("file") => Kind::File,
            _ if is_torrent_source(&url) || mime == "application/x-bittorrent" => Kind::Torrent,
            _ if is_media_page(&url) => Kind::Media,
            _ => Kind::File,
        };
        match kind {
            Kind::Torrent => {
                let local = Path::new(&url).is_file();
                if !(is_http || local || is_torrent_source(&url)) {
                    return Err("This is not a torrent link or .torrent file.".into());
                }
            }
            _ if !is_http => return Err("Only http:// and https:// links can be downloaded.".into()),
            Kind::Media if is_protected(&url) => {
                return Err("This site locks its videos (DRM), so they cannot be downloaded.".into());
            }
            _ => {}
        }
        let id = uuid::Uuid::new_v4().to_string();
        {
            let mut st = self.st.lock();
            let s = st.settings.clone();
            let user_name = req.file_name.as_deref().map(engine::sanitize).filter(|n| !n.is_empty());
            let fmt = req.media_format.clone().filter(|f| !f.is_empty()).unwrap_or_else(|| s.video_quality.clone());
            let title = empty(req.title.clone());
            let (file_name, category, probed) = match kind {
                Kind::File => {
                    let n = user_name.clone().unwrap_or_else(|| engine::name_from_url(&url));
                    let c = category_of(&n);
                    (n, c, false)
                }
                Kind::Media => {
                    let cat = if media::is_audio(&fmt) { "Music" } else { "Video" };
                    let n = match &title {
                        Some(t) => format!("{}.{}", media::file_title(t), media::ext_for(&fmt)),
                        None => format!("Video from {}", host_of(&url).unwrap_or_default()),
                    };
                    (n, cat.to_string(), title.is_some())
                }
                Kind::Torrent => {
                    let n = user_name.clone().or_else(|| magnet_name(&url)).unwrap_or_else(|| {
                        if is_http {
                            stem(&engine::name_from_url(&url))
                        } else {
                            Path::new(&url).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "Torrent".into())
                        }
                    });
                    (n, "Torrents".to_string(), false)
                }
            };
            let user_dir = req.dir.clone().filter(|d| !d.trim().is_empty());
            st.downloads.push(Download {
                id: id.clone(),
                url,
                kind,
                final_url: None,
                dir: user_dir.clone().unwrap_or_else(|| default_dir(&s, &category)),
                dir_locked: user_dir.is_some(),
                file_name,
                name_locked: user_name.is_some() && kind == Kind::File,
                part_path: None,
                size: None,
                downloaded: 0,
                status: Status::Waiting,
                error: None,
                resumable: kind != Kind::File,
                segments: vec![],
                validator: None,
                referer: empty(req.referer),
                cookies: empty(req.cookies),
                user_agent: empty(req.user_agent),
                connections: req.connections.unwrap_or(s.connections).clamp(1, 32),
                checksum: empty(req.checksum).map(|c| c.trim().to_ascii_lowercase()),
                verified: None,
                category,
                added_at: now(),
                finished_at: None,
                immediate: req.start,
                probed,
                media_format: (kind == Kind::Media).then_some(fmt),
                info_hash: None,
                torrent_files: vec![],
                only_files: req.only_files.unwrap_or_default(),
                auto_retries: 0,
                forced: false,
                out_dir: None,
            });
        }
        self.mark();
        self.pump();
        Ok(id)
    }

    /// Starts waiting downloads while there are free slots.
    ///
    /// "Downloads at once" is one limit for everything, so adding a playlist of
    /// 200 videos or pasting 50 links never starts them all together. Downloads
    /// the user started go first and do not need the queue to be running; queued
    /// ones fill the slots left while the queue runs; "Start now" skips the limit.
    pub fn pump(self: &Arc<Self>) {
        let mut start = vec![];
        {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            let mut running = st.downloads.iter().filter(|d| d.status == Status::Running).count() as u32;
            let max = st.settings.max_parallel.max(1);
            let queue = st.queue_running;
            let jobs = &st.jobs;
            let mut queued_any = false;
            // A download whose old connections are still closing waits; its run calls pump again when done.
            let ready = |d: &Download| d.status == Status::Waiting && !jobs.contains_key(&d.id);
            for pass in 0..3 {
                for d in st.downloads.iter_mut().filter(|d| ready(d)) {
                    let go = match pass {
                        0 => d.forced,
                        1 => d.immediate && running < max,
                        _ => queue && !d.immediate && running < max,
                    };
                    if !go {
                        continue;
                    }
                    running += 1;
                    d.status = Status::Running;
                    start.push(d.id.clone());
                    queued_any |= pass == 2;
                }
            }
            if queued_any {
                st.queue_worked = true;
            }
        }
        if start.is_empty() {
            return;
        }
        self.mark();
        for id in start {
            let m = self.clone();
            tauri::async_runtime::spawn(async move {
                // A bug inside one download ends that download, not Druto.
                let inner = tauri::async_runtime::spawn(m.clone().run(id.clone()));
                if let Err(e) = inner.await {
                    m.crashed(&id, &e.to_string());
                }
            });
        }
    }

    fn crashed(self: &Arc<Self>, id: &str, why: &str) {
        crate::log_warn!("download {id} hit an internal error: {why}");
        {
            let mut st = self.st.lock();
            st.jobs.remove(id);
            st.speed.remove(id);
            if let Some(d) = st.downloads.iter_mut().find(|d| d.id == id) {
                d.status = Status::Failed;
                d.forced = false;
                d.error = Some("Druto hit an internal problem with this download. Press Resume to try again; if it happens again, please report it (Settings › Report a problem).".into());
            }
            st.dirty = true;
        }
        self.emit_list();
        self.pump();
    }

    async fn run(self: Arc<Self>, id: String) {
        let kind = self.st.lock().downloads.iter().find(|d| d.id == id).map(|d| d.kind);
        let res = match kind {
            Some(Kind::File) => self.run_file(&id).await,
            Some(Kind::Media) => self.run_media(&id).await,
            Some(Kind::Torrent) => self.run_torrent(&id).await,
            None => Ok(Outcome::Stopped),
        };
        let mut notify = None;
        let mut retry = None;
        {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            st.jobs.remove(&id);
            st.speed.remove(&id);
            let s = st.settings.clone();
            if let Some(d) = st.downloads.iter_mut().find(|d| d.id == id) {
                d.forced = false;
                match &res {
                    Ok(Outcome::Done) => crate::log_info!("done: {} ({:?} bytes, {:?})", crate::logx::site(&d.url), d.size, d.kind),
                    Ok(Outcome::Stopped) => crate::log_info!("stopped: {}", crate::logx::site(&d.url)),
                    Err(e) => crate::log_warn!("failed: {} ({:?}): {e}", crate::logx::site(&d.url), d.kind),
                }
                match res {
                    Ok(Outcome::Done) => {
                        d.status = Status::Done;
                        d.finished_at = Some(now());
                        d.segments.clear();
                        d.cookies = None;
                        d.error = None;
                        d.auto_retries = 0;
                        if s.notify {
                            notify = Some((true, d.file_name.clone()));
                        }
                    }
                    Ok(Outcome::Stopped) => {
                        if d.status == Status::Running {
                            d.status = Status::Paused;
                        }
                    }
                    // Paused while it was failing: stay paused.
                    Err(_) if d.status == Status::Paused => {}
                    Err(e) => {
                        d.status = Status::Failed;
                        let again = s.auto_retry && engine::is_network_error(&e) && d.auto_retries < 5;
                        if again {
                            let wait = 15u64 << d.auto_retries;
                            d.auto_retries += 1;
                            d.error = Some(format!("{e}. Trying again by itself in {wait} s."));
                            retry = Some((wait, d.auto_retries));
                        } else {
                            d.error = Some(e);
                            if s.notify {
                                notify = Some((false, d.file_name.clone()));
                            }
                        }
                    }
                }
            }
            st.dirty = true;
        }
        if let Some((ok, name)) = notify {
            self.notify(&id, ok, &name);
        }
        if let Some((wait, n)) = retry {
            let m = self.clone();
            let id = id.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                m.auto_resume(&id, n);
            });
        }
        self.emit_list();
        self.save_if_dirty();
        self.pump();
        self.check_queue_finished();
    }

    /// Tries a download again after a network failure, unless the user touched it meanwhile.
    fn auto_resume(self: &Arc<Self>, id: &str, attempt: u32) {
        {
            let mut st = self.st.lock();
            let Some(d) = st.downloads.iter_mut().find(|d| d.id == id) else { return };
            if d.status != Status::Failed || d.auto_retries != attempt {
                return;
            }
            d.status = Status::Waiting;
            d.error = None;
        }
        self.mark();
        self.pump();
    }

    /// A Windows notification for a finished or failed download. Clicking a
    /// finished one opens the file; its buttons open the file or its folder.
    fn notify(&self, id: &str, ok: bool, name: &str) {
        // Only when the window is not already in front of the user.
        let looking = self
            .app
            .get_webview_window("main")
            .map(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false) && !w.is_minimized().unwrap_or(false))
            .unwrap_or(false);
        if looking {
            return;
        }
        let bn = self.lang.lock().starts_with("bn");
        let title = match (ok, bn) {
            (true, false) => "Download finished",
            (true, true) => "ডাউনলোড শেষ",
            (false, false) => "Download failed",
            (false, true) => "ডাউনলোড হয়নি",
        };
        let nid = self.next_note.fetch_add(1, Ordering::Relaxed);
        self.notes.lock().insert(nid, id.to_string());
        use tauri_plugin_notification::NotificationExt;
        let mut b = self.app.notification().builder().id(nid).title(title).body(name);
        if ok {
            b = b.action_type_id(if bn { "done-bn" } else { "done" });
        }
        let _ = b.show();
    }

    /// The download a notification was about.
    pub fn note_target(&self, nid: i32) -> Option<String> {
        self.notes.lock().get(&nid).cloned()
    }

    /// Registers a running download so the window can follow it. Returns false
    /// when it was paused or removed in the meantime.
    fn register(&self, id: &str, live: Live, d: Option<&Download>) -> bool {
        let mut st = self.st.lock();
        let Some(x) = st.downloads.iter_mut().find(|x| x.id == id) else { return false };
        if x.status != Status::Running {
            return false;
        }
        if let Some(d) = d {
            *x = d.clone();
            x.status = Status::Running;
        }
        st.jobs.insert(id.to_string(), live);
        true
    }

    fn get(&self, id: &str) -> Option<(Download, Settings)> {
        let st = self.st.lock();
        st.downloads.iter().find(|d| d.id == id).map(|d| (d.clone(), st.settings.clone()))
    }

    fn check_space(dir: &Path, need: u64) -> Result<(), String> {
        if let Some(free) = engine::free_space(dir) {
            // Leave a little room so Windows itself does not run out.
            let reserve = 200 * 1024 * 1024;
            if free < need + reserve {
                let drive: String = dir.to_string_lossy().chars().take(2).collect();
                return Err(format!(
                    "Not enough free space on {drive}: this needs {}, only {} is free. Free up space or pick another folder, then press Resume.",
                    fmt_size(need + reserve),
                    fmt_size(free)
                ));
            }
        }
        Ok(())
    }

    async fn run_file(self: &Arc<Self>, id: &str) -> Result<Outcome, String> {
        let Some((mut d, settings)) = self.get(id) else { return Ok(Outcome::Stopped) };
        let info = ReqInfo { referer: d.referer.clone(), cookies: d.cookies.clone(), user_agent: d.user_agent.clone() };
        let headers = engine::build_headers(&info);

        if !d.probed {
            let p = engine::probe(&self.client, &d.url, &headers).await?;
            d.final_url = Some(p.final_url.clone());
            d.size = p.size;
            d.resumable = p.ranges;
            d.validator = p.validator.clone();
            if !d.name_locked {
                let n = p
                    .file_name
                    .as_deref()
                    .map(engine::sanitize)
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| engine::name_from_url(&p.final_url));
                d.file_name = engine::ensure_ext(n, p.mime.as_deref());
            }
            d.category = category_of(&d.file_name);
            if !d.dir_locked {
                d.dir = default_dir(&settings, &d.category);
            }
            d.segments = engine::initial_segments(d.size, d.resumable, d.connections);
            d.downloaded = 0;
            d.part_path = None;
            d.probed = true;
        }

        std::fs::create_dir_all(&d.dir).map_err(|e| format!("Could not create the folder {}: {e}", d.dir))?;
        if d.part_path.is_none() {
            // Creates the part file at once, so no other download can take this name.
            let fin = engine::reserve(Path::new(&d.dir), &d.file_name).map_err(|e| format!("Could not create the file: {e}"))?;
            if let Some(n) = fin.file_name() {
                d.file_name = n.to_string_lossy().to_string();
            }
            d.part_path = Some(engine::part_of(&fin).to_string_lossy().to_string());
            let part = d.part_path.clone();
            self.set_field(id, move |x| x.part_path = part);
        }
        let part = PathBuf::from(d.part_path.clone().unwrap_or_default());
        if (!part.exists() && d.segments.iter().any(|s| s.done > 0)) || !d.resumable {
            d.segments = engine::initial_segments(d.size, d.resumable, d.connections);
            d.downloaded = 0;
        }
        // The file is sparse, so Windows would not notice a full disk until mid-way.
        if let Some(sz) = d.size {
            let have: u64 = d.segments.iter().map(|s| s.done).sum();
            Self::check_space(Path::new(&d.dir), sz.saturating_sub(have))?;
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&part)
            .map_err(|e| format!("Could not create the file: {e}"))?;
        match (d.size, d.resumable) {
            (Some(sz), true) => {
                engine::make_sparse(&file);
                if file.metadata().map(|m| m.len()).unwrap_or(0) != sz {
                    file.set_len(sz).map_err(|e| format!("Not enough free disk space ({e})"))?;
                }
            }
            _ => {
                let _ = file.set_len(0);
            }
        }

        let job = Arc::new(Job::new(d.segments.clone(), file));
        if !self.register(id, Live::Http(job.clone()), Some(&d)) {
            if self.get(id).is_none() {
                // Deleted while it was starting: leave nothing behind.
                drop(job);
                let _ = std::fs::remove_file(&part);
            }
            return Ok(Outcome::Stopped);
        }
        self.emit_list();

        let ctx = Arc::new(Ctx {
            client: self.client.clone(),
            url: d.final_url.clone().unwrap_or_else(|| d.url.clone()),
            headers,
            validator: d.validator.clone(),
            ranged: d.resumable,
            limiter: self.limiter.clone(),
        });
        let workers = if d.resumable { d.connections.max(1) } else { 1 };
        let result = engine::run(job.clone(), ctx, workers).await;

        let segs = job.segs.lock().clone();
        let got: u64 = segs.iter().map(|s| s.done).sum();
        let stopped = job.stop.load(Ordering::SeqCst);
        {
            let mut st = self.st.lock();
            st.jobs.remove(id);
            if let Some(x) = st.downloads.iter_mut().find(|x| x.id == id) {
                x.segments = segs.clone();
                x.downloaded = got;
            }
        }
        let complete = job.complete();
        drop(job); // closes the file so it can be renamed
        // Paused by the user: an error from a connection being cut is expected, not a failure.
        if stopped && result.is_err() {
            return Ok(Outcome::Stopped);
        }
        result?;
        if stopped {
            return Ok(Outcome::Stopped);
        }
        if !complete {
            return Err("The download stopped before the end. Press Resume to continue.".into());
        }

        // Accuracy checks before the file gets its real name.
        let len = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        match d.size {
            Some(sz) if got != sz || len != sz => {
                return Err(format!("Size check failed: the server said {sz} bytes, Druto received {got} and the file on disk has {len}. Use Restart."));
            }
            None => d.size = Some(got),
            _ => {}
        }
        if let Some(want) = d.checksum.clone() {
            let p = part.clone();
            let have = tokio::task::spawn_blocking(move || engine::sha256_file(&p))
                .await
                .map_err(|e| e.to_string())??;
            let ok = have.eq_ignore_ascii_case(&want);
            self.set_field(id, |x| x.verified = Some(ok));
            if !ok {
                return Err(format!("SHA-256 does not match: the file is damaged or different. Got {have}"));
            }
        }
        // Never replaces a file: if the name was taken meanwhile, it becomes "name (1).ext".
        let dir = part.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(&d.dir));
        let want = part.file_name().map(|n| n.to_string_lossy().trim_end_matches(".druto").to_string()).unwrap_or(d.file_name.clone());
        let fin = winutil::move_unique(&part, &dir, &want).map_err(|e| format!("Could not rename the finished file: {e}"))?;
        let name = fin.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or(d.file_name.clone());
        let size = d.size;
        self.set_field(id, move |x| {
            x.file_name = name;
            x.size = size;
            x.part_path = None;
        });
        Ok(Outcome::Done)
    }

    async fn run_media(self: &Arc<Self>, id: &str) -> Result<Outcome, String> {
        let Some((d, _settings)) = self.get(id) else { return Ok(Outcome::Stopped) };
        let job = Arc::new(MediaJob::default());
        if !self.register(id, Live::Media(job.clone()), None) {
            return Ok(Outcome::Stopped);
        }
        self.emit_list();
        let j = job.clone();
        let found = self.tools.ensure(&self.client, &move |msg| j.set_phase(Some(msg))).await?;
        if job.stop.load(Ordering::SeqCst) {
            return Ok(Outcome::Stopped);
        }
        job.set_phase(Some("Reading the video page".into()));
        let fmt = d.media_format.clone().unwrap_or_else(|| "best".into());
        let title = if d.probed { stem(&d.file_name) } else { String::new() };
        Self::check_space(Path::new(&d.dir), 0)?;
        let work = media::work_dir(Path::new(&d.dir), id);
        for attempt in 0..2 {
            match media::download(&job, &found, &d.url, &fmt, &work, &title, d.referer.as_deref()).await {
                Ok(media::End::Done(made)) => {
                    // Out of its working folder into the real one, never over another file.
                    let name = made.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| d.file_name.clone());
                    let path = winutil::move_unique(&made, Path::new(&d.dir), &name).map_err(|e| format!("Could not move the finished video into {}: {e}", d.dir))?;
                    let _ = std::fs::remove_dir_all(&work);
                    let size = std::fs::metadata(&path).map(|m| m.len()).ok();
                    self.set_field(id, move |x| {
                        if let Some(n) = path.file_name() {
                            x.file_name = n.to_string_lossy().to_string();
                        }
                        if let Some(p) = path.parent() {
                            x.dir = p.to_string_lossy().to_string();
                        }
                        x.size = size;
                        x.downloaded = size.unwrap_or(0);
                        x.probed = true;
                    });
                    return Ok(Outcome::Done);
                }
                Ok(media::End::Stopped) => return Ok(Outcome::Stopped),
                Err(e) if attempt == 0 && media::needs_update(&e) => {
                    // Video sites change often; a newer yt-dlp usually copes.
                    job.set_phase(Some("Updating yt-dlp for this site".into()));
                    self.tools.update(&found.ytdlp).await;
                }
                Err(e) => return Err(e),
            }
        }
        Err("The video could not be downloaded".into())
    }

    async fn run_torrent(self: &Arc<Self>, id: &str) -> Result<Outcome, String> {
        let Some((d, s)) = self.get(id) else { return Ok(Outcome::Stopped) };
        let job = Arc::new(TJob::default());
        if !self.register(id, Live::Torrent(job.clone()), None) {
            return Ok(Outcome::Stopped);
        }
        self.emit_list();
        *job.phase.lock() = Some("Starting torrents".into());
        let session = self.torrents.session(Path::new(&default_dir(&s, "Torrents")), s.speed_limit_kb * 1024).await?;
        let url = d.url.trim();
        let src = if url.to_ascii_lowercase().starts_with("magnet:") {
            Source::Magnet(url.to_string())
        } else if url.len() == 40 && url.chars().all(|c| c.is_ascii_hexdigit()) {
            Source::Magnet(format!("magnet:?xt=urn:btih:{url}"))
        } else if let Some(b) = self.torrents.cached(url) {
            Source::Bytes(b)
        } else if self.torrents.has_stored(id) {
            Source::Bytes(vec![])
        } else if url.starts_with("http") {
            *job.phase.lock() = Some("Getting the .torrent file".into());
            Source::Bytes(self.fetch_torrent(url, &d).await?)
        } else {
            Source::Bytes(std::fs::read(url).map_err(|e| format!("Could not read {url}: {e}"))?)
        };
        if let Some(sz) = d.size {
            Self::check_space(Path::new(&d.dir), sz.saturating_sub(d.downloaded))?;
        }
        let saved_out = d.out_dir.as_deref().map(Path::new);
        match self.torrents.run(&job, &session, id, src, Path::new(&d.dir), saved_out, &d.only_files, s.seed).await? {
            torrent::End::Done(path) => {
                self.set_field(id, move |x| {
                    if let Some(n) = path.file_name() {
                        x.file_name = n.to_string_lossy().to_string();
                    }
                    if let Some(p) = path.parent() {
                        x.dir = p.to_string_lossy().to_string();
                    }
                    x.downloaded = x.size.unwrap_or(x.downloaded);
                });
                Ok(Outcome::Done)
            }
            torrent::End::Stopped => Ok(Outcome::Stopped),
        }
    }

    /// Fetches a .torrent file with the browser's cookies (private sites need them).
    pub async fn fetch_torrent(&self, url: &str, d: &Download) -> Result<Vec<u8>, String> {
        let h = engine::build_headers(&ReqInfo { referer: d.referer.clone(), cookies: d.cookies.clone(), user_agent: d.user_agent.clone() });
        let r = self
            .client
            .get(url)
            .headers(h)
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .map_err(|e| format!("Could not get the .torrent file: {e}"))?;
        if !r.status().is_success() {
            return Err(format!("Could not get the .torrent file: the server answered {}", r.status()));
        }
        let b = r.bytes().await.map_err(|e| format!("Could not get the .torrent file: {e}"))?;
        torrent::meta_from_bytes(&b)?;
        self.torrents.remember(url, &b);
        Ok(b.to_vec())
    }

    fn set_field(&self, id: &str, f: impl FnOnce(&mut Download)) {
        let mut st = self.st.lock();
        if let Some(x) = st.downloads.iter_mut().find(|x| x.id == id) {
            f(x);
        }
        st.dirty = true;
    }

    pub fn pause(self: &Arc<Self>, ids: &[String]) {
        {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            for d in st.downloads.iter_mut().filter(|d| ids.contains(&d.id)) {
                d.forced = false;
                match d.status {
                    Status::Running => {
                        d.status = Status::Paused;
                        if let Some(j) = st.jobs.get(&d.id) {
                            j.stop();
                        }
                    }
                    Status::Waiting => d.status = Status::Paused,
                    // A failed download waiting for its automatic retry: cancel that retry.
                    Status::Failed => {
                        d.status = Status::Paused;
                        d.auto_retries = 99;
                    }
                    _ => {}
                }
            }
        }
        self.mark();
    }

    pub fn resume(self: &Arc<Self>, ids: &[String]) {
        {
            let mut st = self.st.lock();
            for d in st.downloads.iter_mut().filter(|d| ids.contains(&d.id)) {
                if matches!(d.status, Status::Paused | Status::Failed) {
                    d.status = Status::Waiting;
                    d.immediate = true;
                    d.error = None;
                    d.auto_retries = 0;
                }
            }
        }
        self.mark();
        self.pump();
    }

    /// "Start now": starts at once even when the downloads-at-once limit is reached.
    pub fn start_now(self: &Arc<Self>, ids: &[String]) {
        {
            let mut st = self.st.lock();
            for d in st.downloads.iter_mut().filter(|d| ids.contains(&d.id)) {
                if matches!(d.status, Status::Paused | Status::Failed | Status::Waiting) {
                    d.status = Status::Waiting;
                    d.immediate = true;
                    d.forced = true;
                    d.error = None;
                    d.auto_retries = 0;
                }
            }
        }
        self.mark();
        self.pump();
    }

    /// Pauses or resumes everything at once (tray menu).
    pub fn all(self: &Arc<Self>, run: bool) {
        let ids: Vec<String> = {
            let st = self.st.lock();
            st.downloads
                .iter()
                .filter(|d| if run { matches!(d.status, Status::Paused | Status::Failed) } else { matches!(d.status, Status::Running | Status::Waiting) })
                .map(|d| d.id.clone())
                .collect()
        };
        if run {
            self.resume(&ids)
        } else {
            self.pause(&ids)
        }
    }

    /// Changes only the speed limit (tray menu).
    pub fn set_speed_limit(self: &Arc<Self>, kb: u64) {
        let s = Settings { speed_limit_kb: kb, ..self.st.lock().settings.clone() };
        self.set_settings(s);
    }

    /// Downloads waiting for a free slot, and how many are running.
    pub fn counts(&self) -> (usize, usize, f64) {
        let st = self.st.lock();
        let running = st.downloads.iter().filter(|d| d.status == Status::Running).count();
        let waiting = st.downloads.iter().filter(|d| d.status == Status::Waiting).count();
        let speed = st.speed.values().map(|(_, s)| s.max(0.0)).sum();
        (running, waiting, speed)
    }

    /// Downloads the file again from the start (for a changed or damaged file).
    pub fn restart(self: &Arc<Self>, id: &str) {
        let (part, work) = {
            let mut st = self.st.lock();
            let Some(d) = st.downloads.iter_mut().find(|d| d.id == id) else { return };
            if d.status == Status::Running {
                return;
            }
            let part = d.part_path.take();
            let work = (d.kind == Kind::Media).then(|| media::work_dir(Path::new(&d.dir), &d.id));
            d.probed = d.kind == Kind::Media && d.probed;
            d.segments.clear();
            d.downloaded = 0;
            if d.kind == Kind::File {
                d.size = None;
            }
            d.verified = None;
            d.error = None;
            d.auto_retries = 0;
            d.status = Status::Waiting;
            d.immediate = true;
            (part, work)
        };
        if let Some(p) = part {
            let _ = std::fs::remove_file(p);
        }
        if let Some(w) = work {
            let _ = std::fs::remove_dir_all(w);
        }
        self.mark();
        self.pump();
    }

    /// Gives a stopped download a fresh link (the old one expired) and keeps
    /// what is already downloaded, after checking the new link is the same file.
    pub async fn refresh_link(self: &Arc<Self>, id: &str, url: String, referer: Option<String>, cookies: Option<String>, user_agent: Option<String>) -> Result<(), String> {
        let Some((d, _)) = self.get(id) else { return Err("This download is gone".into()) };
        if d.kind != Kind::File {
            return Err("Only file downloads take a new link".into());
        }
        if matches!(d.status, Status::Running | Status::Done) {
            return Err("Pause the download first".into());
        }
        let url = url.trim().to_string();
        let info = ReqInfo { referer: empty(referer), cookies: empty(cookies), user_agent: empty(user_agent) };
        let p = engine::probe(&self.client, &url, &engine::build_headers(&info)).await?;
        if let (Some(old), Some(new)) = (d.size, p.size) {
            if old != new {
                return Err(format!("This link is a different file: {} instead of {}.", fmt_size(new), fmt_size(old)));
            }
        }
        {
            let mut st = self.st.lock();
            let Some(x) = st.downloads.iter_mut().find(|x| x.id == id) else { return Ok(()) };
            x.url = url;
            x.final_url = Some(p.final_url);
            if p.validator.is_some() {
                x.validator = p.validator;
            }
            x.resumable = x.resumable && p.ranges;
            x.referer = info.referer;
            x.cookies = info.cookies;
            x.user_agent = info.user_agent;
            x.error = None;
            x.auto_retries = 0;
            x.status = Status::Waiting;
            x.immediate = true;
        }
        self.mark();
        self.pump();
        Ok(())
    }

    pub fn remove(self: &Arc<Self>, ids: &[String], delete_files: bool) {
        let mut files = vec![];
        let mut folders = vec![];
        let mut torrents = vec![];
        {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            for d in st.downloads.iter().filter(|d| ids.contains(&d.id)) {
                if let Some(j) = st.jobs.get(&d.id) {
                    j.stop();
                }
                crate::log_info!("removed: {} (files too: {delete_files})", crate::logx::site(&d.url));
                match d.kind {
                    Kind::Torrent => torrents.push((d.id.clone(), d.info_hash.clone(), torrent_out(d), d.torrent_files.clone())),
                    // Half-done pieces of a video are no use to anyone.
                    Kind::Media => folders.push(media::work_dir(Path::new(&d.dir), &d.id)),
                    Kind::File => {}
                }
                if let Some(p) = &d.part_path {
                    files.push(PathBuf::from(p));
                }
                if delete_files && d.status == Status::Done && d.kind != Kind::Torrent {
                    files.push(Path::new(&d.dir).join(&d.file_name));
                }
            }
            st.downloads.retain(|d| !ids.contains(&d.id));
        }
        self.mark();
        for (id, hash, out, list) in torrents {
            let m = self.clone();
            tauri::async_runtime::spawn(async move {
                // Let the torrent pause first so its files are closed.
                tokio::time::sleep(Duration::from_millis(800)).await;
                m.torrents.forget(&id, hash.as_deref(), delete_files).await;
                // A finished torrent is no longer in the torrent engine, so delete its files here.
                if delete_files {
                    for _ in 0..10 {
                        torrent::delete_files(&out, &list, true);
                        if list.iter().filter(|f| !f.name.is_empty()).all(|f| !out.join(&f.name).exists()) {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                }
            });
        }
        if !files.is_empty() || !folders.is_empty() {
            tauri::async_runtime::spawn(async move {
                // Give stopping connections and helper programs a moment to close their files.
                for _ in 0..20 {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    files.retain(|f| f.exists() && std::fs::remove_file(f).is_err());
                    folders.retain(|f| f.exists() && std::fs::remove_dir_all(f).is_err());
                    if files.is_empty() && folders.is_empty() {
                        break;
                    }
                }
            });
        }
        self.pump();
    }

    /// Chooses which files of a torrent to download.
    pub async fn set_torrent_files(self: &Arc<Self>, id: &str, files: Vec<usize>) -> Result<(), String> {
        if files.is_empty() {
            return Err("Choose at least one file".into());
        }
        let hash = {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            let Some(d) = st.downloads.iter_mut().find(|d| d.id == id) else { return Ok(()) };
            d.only_files = files.clone();
            for (i, f) in d.torrent_files.iter_mut().enumerate() {
                f.selected = !f.name.is_empty() && files.contains(&i);
            }
            d.size = Some(d.torrent_files.iter().filter(|f| f.selected).map(|f| f.size).sum());
            if d.status == Status::Done {
                // New files picked after it finished: fetch them now.
                d.status = Status::Waiting;
                d.immediate = true;
            }
            st.dirty = true;
            d.info_hash.clone()
        };
        if let Some(h) = hash {
            self.torrents.set_files(&h, &files).await?;
        }
        self.mark();
        self.pump();
        Ok(())
    }

    pub fn set_settings(self: &Arc<Self>, mut s: Settings) {
        s.connections = s.connections.clamp(1, 32);
        s.max_parallel = s.max_parallel.clamp(1, 10);
        self.limiter.set(s.speed_limit_kb * 1024);
        self.torrents.set_limit(s.speed_limit_kb * 1024);
        {
            let mut st = self.st.lock();
            if st.settings.schedule_on != s.schedule_on || st.settings.schedule_start != s.schedule_start || st.settings.schedule_stop != s.schedule_stop {
                st.sched_inside = None;
            }
            st.settings = s;
        }
        self.mark();
        self.save_if_dirty();
        self.pump();
        self.schedule();
    }

    /// Starts or stops the queue. Stopping puts queued downloads that are running back in line.
    pub fn set_queue(self: &Arc<Self>, on: bool) {
        {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            st.queue_running = on;
            st.queue_worked = false;
            if !on {
                for d in st.downloads.iter_mut().filter(|d| d.status == Status::Running && !d.immediate) {
                    d.status = Status::Waiting;
                    if let Some(j) = st.jobs.get(&d.id) {
                        j.stop();
                    }
                }
            }
        }
        self.mark();
        self.pump();
    }

    /// Moves downloads into the queue (or out of it to start right away).
    pub fn enqueue(self: &Arc<Self>, ids: &[String]) {
        {
            let mut st = self.st.lock();
            for d in st.downloads.iter_mut().filter(|d| ids.contains(&d.id)) {
                d.immediate = false;
                if matches!(d.status, Status::Paused | Status::Failed) {
                    d.status = Status::Waiting;
                    d.error = None;
                }
            }
        }
        self.mark();
        self.pump();
    }

    /// The queue runs inside the daily window. Acting on entering and leaving the
    /// window (not on the exact minute) means a PC that was asleep or off at the
    /// start time still starts the queue when it wakes up inside the window.
    fn schedule(self: &Arc<Self>) {
        let hm = chrono::Local::now().format("%H:%M").to_string();
        let action = {
            let mut st = self.st.lock();
            if !st.settings.schedule_on {
                st.sched_inside = None;
                None
            } else {
                let inside = in_window(&hm, &st.settings.schedule_start, &st.settings.schedule_stop);
                let before = st.sched_inside.replace(inside);
                match before {
                    Some(b) if b == inside => None,
                    // First check after starting Druto: only start, never stop a queue the user runs.
                    None if !inside => None,
                    _ => Some(inside),
                }
            }
        };
        if let Some(on) = action {
            self.set_queue(on);
        }
    }

    /// "When the queue is done: shut down", with two minutes to cancel.
    fn check_queue_finished(self: &Arc<Self>) {
        let go = {
            let mut st = self.st.lock();
            let busy = st.downloads.iter().any(|d| matches!(d.status, Status::Running | Status::Waiting));
            if st.settings.after_queue == "shutdown" && st.queue_running && st.queue_worked && !busy {
                st.queue_running = false;
                st.queue_worked = false;
                st.dirty = true;
                true
            } else {
                false
            }
        };
        if !go {
            return;
        }
        self.emit_list();
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new("shutdown")
                .args(["/s", "/t", "120", "/c", "Druto finished the download queue. Windows shuts down in 2 minutes."])
                .creation_flags(0x0800_0000)
                .spawn();
        }
        crate::window::show(&self.app);
        let _ = self.app.emit("shutdown-soon", 120);
    }

    pub fn file_path(&self, id: &str) -> Option<PathBuf> {
        let st = self.st.lock();
        let d = st.downloads.iter().find(|d| d.id == id)?;
        if d.status == Status::Done {
            Some(Path::new(&d.dir).join(&d.file_name))
        } else if d.kind == Kind::Torrent {
            let out = torrent_out(d);
            let real: Vec<&TorrentFile> = d.torrent_files.iter().filter(|f| !f.name.is_empty()).collect();
            Some(if real.len() == 1 { out.join(&real[0].name) } else { out })
        } else {
            d.part_path.as_ref().map(PathBuf::from).or_else(|| Some(PathBuf::from(&d.dir)))
        }
    }

    pub fn default_dir_for(&self, category: &str) -> String {
        default_dir(&self.st.lock().settings, category)
    }

    pub fn dir_of(&self, id: &str) -> Option<PathBuf> {
        self.st.lock().downloads.iter().find(|d| d.id == id).map(|d| PathBuf::from(&d.dir))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_window() {
        assert!(in_window("03:00", "02:00", "08:00"));
        assert!(!in_window("08:00", "02:00", "08:00"));
        assert!(in_window("23:30", "22:00", "06:00"));
        assert!(in_window("05:59", "22:00", "06:00"));
        assert!(!in_window("12:00", "22:00", "06:00"));
    }

    #[test]
    fn magnet_names() {
        assert_eq!(magnet_name("magnet:?xt=urn:btih:abc&dn=Big+Buck%20Bunny&tr=x").as_deref(), Some("Big Buck Bunny"));
        assert_eq!(magnet_name("magnet:?xt=urn:btih:abc"), None);
    }
}
