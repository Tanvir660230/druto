//! Keeps the download list, runs the queue and the schedule, saves state to disk
//! and tells the window what changed.

use crate::engine::{self, Ctx, Job, Limiter, ReqInfo};
use crate::model::*;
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
    conns: u32,
    segments: Vec<Segment>,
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

#[derive(Deserialize, Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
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
}

fn yes() -> bool {
    true
}

pub struct State {
    pub downloads: Vec<Download>,
    pub settings: Settings,
    pub queue_running: bool,
    jobs: HashMap<String, Arc<Job>>,
    speed: HashMap<String, (u64, f64)>,
    dirty: bool,
    last_sched: String,
}

pub struct Manager {
    pub app: AppHandle,
    pub st: Mutex<State>,
    pub client: Client,
    limiter: Arc<Limiter>,
    path: PathBuf,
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
    let p = if s.categorize { base.join(category) } else { base };
    p.to_string_lossy().to_string()
}

impl Manager {
    pub fn new(app: AppHandle) -> Arc<Self> {
        let dir = app.path().app_data_dir().unwrap_or_else(|_| std::env::temp_dir().join("druto"));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("downloads.json");
        let saved: Saved = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let mut downloads = saved.downloads;
        for d in downloads.iter_mut() {
            if d.status == Status::Running {
                d.status = Status::Paused;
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
                last_sched: String::new(),
            }),
            client,
            limiter,
            path,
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
                if i % 20 == 0 {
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
        {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            for (id, job) in st.jobs.iter() {
                let segs = job.segs.lock().clone();
                let got: u64 = segs.iter().map(|s| s.done).sum();
                let (last, prev) = st.speed.get(id).copied().unwrap_or((got, -1.0));
                let inst = got.saturating_sub(last) as f64 * 2.0;
                let sp = if prev < 0.0 { inst } else { prev * 0.6 + inst * 0.4 };
                st.speed.insert(id.clone(), (got, sp));
                if let Some(d) = st.downloads.iter_mut().find(|d| &d.id == id) {
                    d.segments = segs.clone();
                    d.downloaded = got;
                    out.push(Progress {
                        id: id.clone(),
                        downloaded: got,
                        size: d.size,
                        speed: sp,
                        conns: job.conns.load(Ordering::Relaxed),
                        segments: segs,
                    });
                }
                st.dirty = true;
            }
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
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err("Only http:// and https:// links can be downloaded.".into());
        }
        let id = uuid::Uuid::new_v4().to_string();
        {
            let mut st = self.st.lock();
            let s = st.settings.clone();
            let user_name = req.file_name.as_deref().map(engine::sanitize).filter(|n| !n.is_empty());
            let file_name = user_name.clone().unwrap_or_else(|| engine::name_from_url(&url));
            let category = category_of(&file_name);
            let user_dir = req.dir.clone().filter(|d| !d.trim().is_empty());
            let empty = |o: Option<String>| o.filter(|x| !x.trim().is_empty());
            st.downloads.push(Download {
                id: id.clone(),
                url,
                final_url: None,
                dir: user_dir.clone().unwrap_or_else(|| default_dir(&s, &category)),
                dir_locked: user_dir.is_some(),
                file_name,
                name_locked: user_name.is_some(),
                part_path: None,
                size: None,
                downloaded: 0,
                status: Status::Waiting,
                error: None,
                resumable: false,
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
                probed: false,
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
            // A download whose old connections are still closing waits; its run calls pump again when done.
            for d in st.downloads.iter_mut().filter(|d| d.status == Status::Waiting && !jobs.contains_key(&d.id)) {
                if d.immediate {
                    d.status = Status::Running;
                    start.push(d.id.clone());
                } else if queue && running < max {
                    running += 1;
                    d.status = Status::Running;
                    start.push(d.id.clone());
                }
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
        let res = self.run_inner(&id).await;
        {
            let mut st = self.st.lock();
            st.jobs.remove(&id);
            st.speed.remove(&id);
            if let Some(d) = st.downloads.iter_mut().find(|d| d.id == id) {
                match res {
                    Ok(Outcome::Done) => {
                        d.status = Status::Done;
                        d.finished_at = Some(now());
                        d.segments.clear();
                        d.cookies = None;
                        d.error = None;
                    }
                    Ok(Outcome::Stopped) => {
                        if d.status == Status::Running {
                            d.status = Status::Paused;
                        }
                    }
                    Err(e) => {
                        d.status = Status::Failed;
                        d.error = Some(e);
                    }
                }
            }
            st.dirty = true;
        }
        self.emit_list();
        self.save_if_dirty();
        self.pump();
    }

    async fn run_inner(self: &Arc<Self>, id: &str) -> Result<Outcome, String> {
        let (mut d, settings) = {
            let st = self.st.lock();
            match st.downloads.iter().find(|d| d.id == id) {
                Some(d) => (d.clone(), st.settings.clone()),
                None => return Ok(Outcome::Stopped),
            }
        };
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
        {
            let mut st = self.st.lock();
            let Some(x) = st.downloads.iter_mut().find(|x| x.id == id) else { return Ok(Outcome::Stopped) };
            if x.status != Status::Running {
                return Ok(Outcome::Stopped);
            }
            *x = d.clone();
            x.status = Status::Running;
            st.jobs.insert(id.to_string(), job.clone());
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
                            j.stop.store(true, Ordering::SeqCst);
                        }
                    }
                    Status::Waiting => d.status = Status::Paused,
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
            d.probed = false;
            d.segments.clear();
            d.downloaded = 0;
            d.size = None;
            d.verified = None;
            d.error = None;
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

    pub fn remove(self: &Arc<Self>, ids: &[String], delete_files: bool) {
        let mut files = vec![];
        {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            for d in st.downloads.iter().filter(|d| ids.contains(&d.id)) {
                if let Some(j) = st.jobs.get(&d.id) {
                    j.stop.store(true, Ordering::SeqCst);
                }
                if let Some(p) = &d.part_path {
                    files.push(PathBuf::from(p));
                }
                if delete_files && d.status == Status::Done {
                    files.push(Path::new(&d.dir).join(&d.file_name));
                }
            }
            st.downloads.retain(|d| !ids.contains(&d.id));
        }
        self.mark();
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

    pub fn set_settings(self: &Arc<Self>, mut s: Settings) {
        s.connections = s.connections.clamp(1, 32);
        s.max_parallel = s.max_parallel.clamp(1, 10);
        self.limiter.set(s.speed_limit_kb * 1024);
        self.st.lock().settings = s;
        self.mark();
        self.save_if_dirty();
        self.pump();
    }

    /// Starts or stops the queue. Stopping puts queued downloads that are running back in line.
    pub fn set_queue(self: &Arc<Self>, on: bool) {
        {
            let mut guard = self.st.lock();
            let st = &mut *guard;
            st.queue_running = on;
            if !on {
                for d in st.downloads.iter_mut().filter(|d| d.status == Status::Running && !d.immediate) {
                    d.status = Status::Waiting;
                    if let Some(j) = st.jobs.get(&d.id) {
                        j.stop.store(true, Ordering::SeqCst);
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

    fn schedule(self: &Arc<Self>) {
        let now = chrono::Local::now();
        let hm = now.format("%H:%M").to_string();
        let key = format!("{}{}", now.format("%Y-%m-%d"), hm);
        let action = {
            let mut st = self.st.lock();
            if !st.settings.schedule_on || st.last_sched == key {
                None
            } else if hm == st.settings.schedule_start {
                st.last_sched = key;
                Some(true)
            } else if hm == st.settings.schedule_stop {
                st.last_sched = key;
                Some(false)
            } else {
                None
            }
        };
        if let Some(on) = action {
            self.set_queue(on);
        }
    }

    pub fn file_path(&self, id: &str) -> Option<PathBuf> {
        let st = self.st.lock();
        let d = st.downloads.iter().find(|d| d.id == id)?;
        if d.status == Status::Done {
            Some(Path::new(&d.dir).join(&d.file_name))
        } else {
            d.part_path.as_ref().map(PathBuf::from).or_else(|| Some(PathBuf::from(&d.dir)))
        }
    }
}
