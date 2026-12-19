//! Keeps the download list, runs the queue and the schedule, saves state to disk
//! and tells the window what changed. Plain files, video sites and torrents all
//! go through here; each has its own engine.

use crate::engine::{self, Ctx, Job, Limiter, ReqInfo};
use crate::media::{self, MediaJob};
use crate::model::*;
use crate::tools::Tools;
use crate::torrent::{self, Source, TJob, Torrents};
use parking_lot::Mutex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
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
            torrents: Torrents::new(dir),
        })
    }

    pub fn start_loops(self: &Arc<Self>) {
        let m = self.clone();
        tauri::async_runtime::spawn(async move {
            let mut i = 0u64;
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                i += 1;
                m.tick();
                if i % 6 == 0 {
                    m.save_if_dirty();
                }
                if i % 20 == 1 {
                    m.schedule();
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
            });
        }
        self.mark();
        self.pump();
        Ok(id)
    }

    /// Starts waiting downloads while there are free slots. Downloads the user
    /// started directly do not wait for the queue.
    pub fn pump(self: &Arc<Self>) {
        let mut start = vec![];
        {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            let mut running = st.downloads.iter().filter(|d| d.status == Status::Running && !d.immediate).count() as u32;
            let max = st.settings.max_parallel.max(1);
            let queue = st.queue_running;
            let jobs = &st.jobs;
            let mut queued_any = false;
            // A download whose old connections are still closing waits; its run calls pump again when done.
            for d in st.downloads.iter_mut().filter(|d| d.status == Status::Waiting && !jobs.contains_key(&d.id)) {
                if d.immediate {
                    d.status = Status::Running;
                    start.push(d.id.clone());
                } else if queue && running < max {
                    running += 1;
                    d.status = Status::Running;
                    start.push(d.id.clone());
                    queued_any = true;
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
            tauri::async_runtime::spawn(self.clone().run(id));
        }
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
                match res {
                    Ok(Outcome::Done) => {
                        d.status = Status::Done;
                        d.finished_at = Some(now());
                        d.segments.clear();
                        d.cookies = None;
                        d.error = None;
                        d.auto_retries = 0;
                        if s.notify {
                            notify = Some(("Download finished".to_string(), d.file_name.clone()));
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
                                notify = Some(("Download failed".to_string(), d.file_name.clone()));
                            }
                        }
                    }
                }
            }
            st.dirty = true;
        }
        if let Some((title, body)) = notify {
            self.notify(&title, &body);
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

    fn notify(&self, title: &str, body: &str) {
        // Only when the window is not already in front of the user.
        let looking = self
            .app
            .get_webview_window("main")
            .map(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false) && !w.is_minimized().unwrap_or(false))
            .unwrap_or(false);
        if looking {
            return;
        }
        use tauri_plugin_notification::NotificationExt;
        let _ = self.app.notification().builder().title(title).body(body).show();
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
            let fin = engine::unique_path(Path::new(&d.dir), &d.file_name);
            if let Some(n) = fin.file_name() {
                d.file_name = n.to_string_lossy().to_string();
            }
            d.part_path = Some(format!("{}.druto", fin.display()));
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
                return Err(format!("Size check failed: expected {sz} bytes, got {got}. Use Restart."));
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
        let mut fin = PathBuf::from(part.to_string_lossy().trim_end_matches(".druto"));
        if fin.exists() {
            fin = engine::unique_path(Path::new(&d.dir), &d.file_name);
        }
        std::fs::rename(&part, &fin).map_err(|e| format!("Could not rename the finished file: {e}"))?;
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
        for attempt in 0..2 {
            match media::download(&job, &found, &d.url, &fmt, Path::new(&d.dir), &title, d.referer.as_deref()).await {
                Ok(media::End::Done(path)) => {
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
        match self.torrents.run(&job, &session, id, src, Path::new(&d.dir), &d.only_files, s.seed).await? {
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

    /// Downloads the file again from the start (for a changed or damaged file).
    pub fn restart(self: &Arc<Self>, id: &str) {
        let part = {
            let mut st = self.st.lock();
            let Some(d) = st.downloads.iter_mut().find(|d| d.id == id) else { return };
            if d.status == Status::Running {
                return;
            }
            let part = d.part_path.take();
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
            part
        };
        if let Some(p) = part {
            let _ = std::fs::remove_file(p);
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
        let mut torrents = vec![];
        {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            for d in st.downloads.iter().filter(|d| ids.contains(&d.id)) {
                if let Some(j) = st.jobs.get(&d.id) {
                    j.stop();
                }
                if d.kind == Kind::Torrent {
                    torrents.push((d.id.clone(), d.info_hash.clone()));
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
        for (id, hash) in torrents {
            let m = self.clone();
            tauri::async_runtime::spawn(async move {
                // Let the torrent pause first so its files are closed.
                tokio::time::sleep(Duration::from_millis(800)).await;
                m.torrents.forget(&id, hash.as_deref(), delete_files).await;
            });
        }
        if !files.is_empty() {
            tauri::async_runtime::spawn(async move {
                // Give stopping connections a moment to close the file.
                for _ in 0..20 {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    files.retain(|f| f.exists() && std::fs::remove_file(f).is_err());
                    if files.is_empty() {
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
        crate::bridge::show_window(&self.app);
        let _ = self.app.emit("shutdown-soon", 120);
    }

    pub fn file_path(&self, id: &str) -> Option<PathBuf> {
        let st = self.st.lock();
        let d = st.downloads.iter().find(|d| d.id == id)?;
        if d.status == Status::Done {
            Some(Path::new(&d.dir).join(&d.file_name))
        } else if d.kind == Kind::Torrent && d.torrent_files.iter().filter(|f| !f.name.is_empty()).count() > 1 {
            Some(Path::new(&d.dir).join(engine::sanitize(&d.file_name)))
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
