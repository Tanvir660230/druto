//! The download engine: probing, splitting a file into ranges, parallel
//! connections with work stealing, retries, speed limiting and verification.

use crate::model::Segment;
use futures_util::StreamExt;
use parking_lot::Mutex;
use percent_encoding::percent_decode_str;
use reqwest::{
    header::{self, HeaderMap, HeaderValue},
    Client, StatusCode,
};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

/// A busy range is only split when both halves would be at least this big.
pub const MIN_SPLIT: u64 = 256 * 1024;
/// Smallest range given to one connection when a download starts.
const MIN_INITIAL: u64 = 1024 * 1024;
const STALL: Duration = Duration::from_secs(30);
const MAX_FAILS: u32 = 12;
/// Connections opened at the start; more are added while they make it faster.
const START_CONNS: u32 = 4;
const RAMP_STEP: u32 = 2;
const RAMP_EVERY: Duration = Duration::from_millis(1000);
/// After the server pushes back or extra connections stop helping, wait this long before trying again.
const COOL_DOWN: Duration = Duration::from_secs(10);
/// Longest wait for a server to start answering a request.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(20);
/// Honest name: servers that check browsers drop clients claiming to be a browser they are not.
const DEFAULT_UA: &str = concat!("Druto/", env!("CARGO_PKG_VERSION"), " (download manager)");

#[derive(Clone, Default)]
pub struct ReqInfo {
    pub referer: Option<String>,
    pub cookies: Option<String>,
    pub user_agent: Option<String>,
}

pub fn build_headers(info: &ReqInfo) -> HeaderMap {
    let mut h = HeaderMap::new();
    let ua = info.user_agent.as_deref().filter(|s| !s.is_empty()).unwrap_or(DEFAULT_UA);
    if let Ok(v) = HeaderValue::from_str(ua) {
        h.insert(header::USER_AGENT, v);
    }
    // Ranges must map to raw bytes, so never let the server compress.
    h.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    h.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
    if let Some(r) = info.referer.as_deref().filter(|s| !s.is_empty()) {
        if let Ok(v) = HeaderValue::from_str(r) {
            h.insert(header::REFERER, v);
        }
    }
    if let Some(c) = info.cookies.as_deref().filter(|s| !s.is_empty()) {
        if let Ok(v) = HeaderValue::from_str(c) {
            h.insert(header::COOKIE, v);
        }
    }
    h
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Probe {
    pub final_url: String,
    pub size: Option<u64>,
    pub ranges: bool,
    pub file_name: Option<String>,
    pub validator: Option<String>,
    pub mime: Option<String>,
}

/// Asks the server for the first byte only: that tells us the size, whether
/// ranges work, the real file name and a validator for safe resume.
pub async fn probe(client: &Client, url: &str, headers: &HeaderMap) -> Result<Probe, String> {
    let mut last = String::new();
    for attempt in 0..3u64 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(700 * attempt)).await;
        }
        match probe_once(client, url, headers).await {
            Ok(p) => return Ok(p),
            // A clear "no" from the server will not change on retry (busy servers and 5xx do).
            Err(e) if e.starts_with("FINAL:") => return Err(e.trim_start_matches("FINAL:").to_string()),
            Err(e) => last = e,
        }
    }
    Err(last)
}

async fn probe_once(client: &Client, url: &str, headers: &HeaderMap) -> Result<Probe, String> {
    let req = client.get(url).headers(headers.clone()).header(header::RANGE, "bytes=0-0").send();
    let resp = tokio::time::timeout(ANSWER_TIMEOUT, req)
        .await
        .map_err(|_| "The server did not answer for 20 seconds".to_string())?
        .map_err(|e| friendly(&e))?;
    let status = resp.status();
    if !status.is_success() {
        let m = status_message(status);
        let retry = status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::REQUEST_TIMEOUT;
        return Err(if retry { m } else { format!("FINAL:{m}") });
    }
    let h = resp.headers();
    let get = |k: header::HeaderName| h.get(k).and_then(|v| v.to_str().ok()).map(|s| s.to_string());
    let (size, ranges) = if status == StatusCode::PARTIAL_CONTENT {
        let total = get(header::CONTENT_RANGE)
            .and_then(|s| s.rsplit('/').next().map(|t| t.trim().to_string()))
            .and_then(|t| t.parse::<u64>().ok());
        (total, total.is_some())
    } else {
        (resp.content_length(), false)
    };
    let validator = match get(header::ETAG) {
        Some(e) if !e.starts_with("W/") => Some(e),
        _ => get(header::LAST_MODIFIED),
    };
    Ok(Probe {
        final_url: resp.url().to_string(),
        size,
        ranges,
        file_name: get(header::CONTENT_DISPOSITION).and_then(|v| disposition_name(&v)),
        validator,
        mime: get(header::CONTENT_TYPE).map(|m| m.split(';').next().unwrap_or("").trim().to_string()),
    })
}

pub fn initial_segments(size: Option<u64>, ranged: bool, conns: u32) -> Vec<Segment> {
    match (size, ranged) {
        (Some(0), _) => vec![],
        (Some(sz), true) => {
            let n = (conns.clamp(1, START_CONNS) as u64).min((sz / MIN_INITIAL).max(1));
            let part = sz / n;
            (0..n)
                .map(|i| Segment {
                    start: i * part,
                    end: if i == n - 1 { sz } else { (i + 1) * part },
                    done: 0,
                    busy: false,
                })
                .collect()
        }
        (sz, _) => vec![Segment { start: 0, end: sz.unwrap_or(u64::MAX), done: 0, busy: false }],
    }
}

/// Token-bucket speed limit shared by every connection. 0 = unlimited.
pub struct Limiter {
    rate: AtomicU64,
    state: tokio::sync::Mutex<(f64, Instant)>,
}

impl Limiter {
    pub fn new(bytes_per_sec: u64) -> Self {
        Self { rate: AtomicU64::new(bytes_per_sec), state: tokio::sync::Mutex::new((0.0, Instant::now())) }
    }
    pub fn set(&self, bytes_per_sec: u64) {
        self.rate.store(bytes_per_sec, Ordering::Relaxed);
    }
    pub async fn take(&self, n: u64) {
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 {
            return;
        }
        let mut st = self.state.lock().await;
        let now = Instant::now();
        let elapsed = now.duration_since(st.1).as_secs_f64();
        st.1 = now;
        st.0 = (st.0 + elapsed * rate as f64).min(rate as f64);
        st.0 -= n as f64;
        if st.0 < 0.0 {
            let wait = -st.0 / rate as f64;
            tokio::time::sleep(Duration::from_secs_f64(wait.min(5.0))).await;
        }
    }
}

pub struct Job {
    pub segs: Mutex<Vec<Segment>>,
    pub stop: AtomicBool,
    pub conns: AtomicU32,
    /// Set when the server refused an extra connection.
    pub limited: AtomicBool,
    file: File,
}

impl Job {
    pub fn new(segs: Vec<Segment>, file: File) -> Self {
        Self { segs: Mutex::new(segs), stop: AtomicBool::new(false), conns: AtomicU32::new(0), limited: AtomicBool::new(false), file }
    }

    /// Takes a free range, or splits the biggest busy one in half (work stealing),
    /// so a slow connection never holds up the end of the download.
    fn claim(&self) -> Option<usize> {
        let mut s = self.segs.lock();
        if let Some(i) = s.iter().position(|g| !g.busy && g.remaining() > 0) {
            s[i].busy = true;
            return Some(i);
        }
        let (i, rem) = s
            .iter()
            .enumerate()
            .filter(|(_, g)| g.busy && g.end != u64::MAX)
            .map(|(i, g)| (i, g.remaining()))
            .max_by_key(|x| x.1)?;
        if rem < 2 * MIN_SPLIT {
            return None;
        }
        let mid = s[i].pos() + rem / 2;
        let end = s[i].end;
        s[i].end = mid;
        s.push(Segment { start: mid, end, done: 0, busy: true });
        Some(s.len() - 1)
    }

    pub fn bytes(&self) -> u64 {
        self.segs.lock().iter().map(|s| s.done).sum()
    }

    fn release(&self, idx: usize) {
        self.segs.lock()[idx].busy = false;
    }

    /// Leaves one connection fewer, but never the last one.
    fn try_retire(&self) -> bool {
        let mut c = self.conns.load(Ordering::SeqCst);
        while c > 1 {
            match self.conns.compare_exchange(c, c - 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => {
                    self.limited.store(true, Ordering::SeqCst);
                    return true;
                }
                Err(x) => c = x,
            }
        }
        false
    }

    pub fn complete(&self) -> bool {
        self.segs.lock().iter().all(|s| s.remaining() == 0)
    }
}

pub struct Ctx {
    pub client: Client,
    pub url: String,
    pub headers: HeaderMap,
    pub validator: Option<String>,
    pub ranged: bool,
    pub limiter: Arc<Limiter>,
}

enum SegEnd {
    Finished,
    Retired,
}

/// Runs the download with up to `max_workers` connections until it is complete,
/// stopped, or fails for a reason retrying cannot fix.
///
/// Connections ramp up: it starts with a few and adds more only while the total
/// speed keeps rising. It stops adding once more connections stop helping or the
/// server pushes back, which is both faster and keeps servers from banning us.
pub async fn run(job: Arc<Job>, ctx: Arc<Ctx>, max_workers: u32) -> Result<(), String> {
    let max_workers = max_workers.max(1);
    for _round in 0..4 {
        let mut set = tokio::task::JoinSet::new();
        let spawn = |set: &mut tokio::task::JoinSet<Result<(), String>>| {
            let (j, c) = (job.clone(), ctx.clone());
            set.spawn(worker(j, c));
        };
        for _ in 0..max_workers.min(START_CONNS) {
            spawn(&mut set);
        }
        let mut tick = tokio::time::interval(RAMP_EVERY);
        tick.tick().await;
        let mut last_bytes = job.bytes();
        let mut best_speed = 0.0f64;
        let mut just_added = false;
        // Double the connections while it pays off, then add a few at a time (like TCP slow start).
        let mut slow_start = true;
        let mut next_try = Instant::now();
        let mut err = None;
        loop {
            tokio::select! {
                r = set.join_next() => {
                    let Some(r) = r else { break };
                    let e = match r {
                        Ok(Err(e)) => Some(e),
                        Err(e) => Some(e.to_string()),
                        _ => None,
                    };
                    if let (Some(e), None) = (e, &err) {
                        err = Some(e);
                        job.stop.store(true, Ordering::SeqCst);
                    }
                }
                _ = tick.tick() => {
                    let bytes = job.bytes();
                    let speed = bytes.saturating_sub(last_bytes) as f64 / RAMP_EVERY.as_secs_f64();
                    last_bytes = bytes;
                    let active = job.conns.load(Ordering::SeqCst);
                    let now = Instant::now();
                    if job.stop.load(Ordering::SeqCst) || job.complete() || active >= max_workers || now < next_try {
                        continue;
                    }
                    if job.limited.swap(false, Ordering::SeqCst) {
                        // The server refused a connection: hold at what works, try one more later.
                        next_try = now + COOL_DOWN;
                        best_speed = speed;
                        just_added = false;
                        slow_start = false;
                        continue;
                    }
                    if just_added && speed < best_speed * 1.08 {
                        // The last connections did not make it faster: pause adding, check again later.
                        next_try = now + COOL_DOWN;
                        best_speed = speed;
                        just_added = false;
                        slow_start = false;
                        continue;
                    }
                    best_speed = best_speed.max(speed);
                    let step = if slow_start { active.max(1) } else { RAMP_STEP };
                    for _ in 0..step.min(max_workers - active) {
                        spawn(&mut set);
                    }
                    just_added = true;
                }
            }
        }
        if let Some(e) = err {
            return Err(e);
        }
        if job.stop.load(Ordering::SeqCst) || job.complete() {
            return Ok(());
        }
    }
    Ok(())
}

async fn worker(job: Arc<Job>, ctx: Arc<Ctx>) -> Result<(), String> {
    job.conns.fetch_add(1, Ordering::SeqCst);
    let result = loop {
        if job.stop.load(Ordering::SeqCst) {
            break Ok(());
        }
        let Some(idx) = job.claim() else { break Ok(()) };
        let r = fetch_segment(&job, &ctx, idx).await;
        job.release(idx);
        match r {
            Ok(SegEnd::Finished) => continue,
            Ok(SegEnd::Retired) => return Ok(()), // already counted down
            Err(e) => break Err(e),
        }
    };
    job.conns.fetch_sub(1, Ordering::SeqCst);
    result
}

async fn fetch_segment(job: &Job, ctx: &Ctx, idx: usize) -> Result<SegEnd, String> {
    let mut fails = 0u32;
    loop {
        if job.stop.load(Ordering::SeqCst) {
            return Ok(SegEnd::Finished);
        }
        let (pos, end) = {
            let s = job.segs.lock();
            (s[idx].pos(), s[idx].end)
        };
        if pos >= end {
            return Ok(SegEnd::Finished);
        }
        let mut progressed = false;
        let res = stream_range(job, ctx, idx, pos, end, &mut progressed).await;
        let msg = match res {
            Ok(()) => {
                let mut s = job.segs.lock();
                let g = &mut s[idx];
                if g.end == u64::MAX {
                    // Unknown size: the server closing the stream means the file is complete.
                    g.end = g.pos();
                    return Ok(SegEnd::Finished);
                }
                if g.remaining() == 0 || job.stop.load(Ordering::SeqCst) {
                    return Ok(SegEnd::Finished);
                }
                "The connection closed early".to_string()
            }
            Err(e) => {
                if let Some(fatal) = e.strip_prefix("FATAL:") {
                    return Err(fatal.to_string());
                }
                e
            }
        };
        if progressed {
            fails = 0;
        }
        fails += 1;
        // A server that limits connections answers 429/503 or drops them: give the
        // range back to the other connections instead of failing the download.
        if fails >= 3 && job.try_retire() {
            return Ok(SegEnd::Retired);
        }
        if fails > MAX_FAILS {
            return Err(format!("{msg} (gave up after {MAX_FAILS} tries)"));
        }
        if !ctx.ranged {
            // Cannot resume mid-file on this server: start this file again from 0.
            job.segs.lock()[idx].done = 0;
        }
        let wait = Duration::from_millis((400u64 << fails.min(6)).min(15_000));
        let t0 = Instant::now();
        while t0.elapsed() < wait {
            if job.stop.load(Ordering::SeqCst) {
                return Ok(SegEnd::Finished);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

async fn stream_range(job: &Job, ctx: &Ctx, idx: usize, pos: u64, end: u64, progressed: &mut bool) -> Result<(), String> {
    let mut rb = ctx.client.get(&ctx.url).headers(ctx.headers.clone());
    if ctx.ranged {
        rb = rb.header(header::RANGE, format!("bytes={}-{}", pos, end - 1));
        if let Some(v) = &ctx.validator {
            rb = rb.header(header::IF_RANGE, v.as_str());
        }
    }
    let resp = tokio::time::timeout(ANSWER_TIMEOUT, rb.send())
        .await
        .map_err(|_| "The server did not answer for 20 seconds".to_string())?
        .map_err(|e| friendly(&e))?;
    let st = resp.status();
    if ctx.ranged && st == StatusCode::OK {
        return Err("FATAL:The file on the server changed since this download started. Use Restart to download it again.".into());
    }
    if st == StatusCode::TOO_MANY_REQUESTS || st.is_server_error() || st == StatusCode::REQUEST_TIMEOUT {
        return Err(status_message(st));
    }
    if !st.is_success() {
        return Err(format!("FATAL:{}", status_message(st)));
    }
    if ctx.ranged && st != StatusCode::PARTIAL_CONTENT {
        return Err(format!("FATAL:Unexpected answer {st} from the server"));
    }
    let mut stream = resp.bytes_stream();
    loop {
        let next = tokio::time::timeout(STALL, stream.next())
            .await
            .map_err(|_| "No data for 30 seconds".to_string())?;
        let Some(chunk) = next else { return Ok(()) };
        let chunk = chunk.map_err(|e| friendly(&e))?;
        ctx.limiter.take(chunk.len() as u64).await;
        if job.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let finished = {
            let mut s = job.segs.lock();
            let g = &mut s[idx];
            let p = g.pos();
            if p >= g.end {
                true
            } else {
                let take = (g.end - p).min(chunk.len() as u64) as usize;
                write_all_at(&job.file, &chunk[..take], p).map_err(|e| format!("FATAL:Could not write to disk: {e}"))?;
                g.done += take as u64;
                *progressed = true;
                take < chunk.len() || g.pos() >= g.end
            }
        };
        if finished {
            return Ok(());
        }
    }
}

/// Marks the file sparse so writing far into a big file does not make Windows
/// fill the whole gap before it with zeros first (that would stall every connection).
#[cfg(windows)]
pub fn make_sparse(f: &File) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::{Ioctl::FSCTL_SET_SPARSE, IO::DeviceIoControl};
    let mut returned = 0u32;
    // Best effort: on file systems without sparse support the download still works, only slower to start.
    unsafe {
        DeviceIoControl(f.as_raw_handle() as _, FSCTL_SET_SPARSE, std::ptr::null(), 0, std::ptr::null_mut(), 0, &mut returned, std::ptr::null_mut());
    }
}

#[cfg(not(windows))]
pub fn make_sparse(_f: &File) {}

/// Free space on the drive that holds `dir` (or its nearest existing parent).
#[cfg(windows)]
pub fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut p = dir.to_path_buf();
    while !p.exists() {
        p = p.parent()?.to_path_buf();
    }
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free = 0u64;
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

#[cfg(not(windows))]
pub fn free_space(_dir: &Path) -> Option<u64> {
    None
}

/// Errors that come from the network rather than the server or the file:
/// worth trying again by themselves a little later.
pub fn is_network_error(e: &str) -> bool {
    let l = e.to_ascii_lowercase();
    [
        "could not connect",
        "did not answer",
        "no data for",
        "took too long",
        "closed early",
        "error sending request",
        "connection reset",
        "connection closed",
        "connection aborted",
        "dns error",
        "timed out",
        "network",
        "too many connections (429)",
        "server answered 5",
    ]
    .iter()
    .any(|k| l.contains(k))
}

#[cfg(windows)]
fn write_all_at(f: &File, mut buf: &[u8], mut off: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_write(buf, off)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn write_all_at(f: &File, buf: &[u8], off: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.write_all_at(buf, off)
}

fn friendly(e: &reqwest::Error) -> String {
    if e.is_connect() {
        "Could not connect to the server".into()
    } else if e.is_timeout() {
        "The server took too long to answer".into()
    } else {
        let mut s = e.to_string();
        let mut src = std::error::Error::source(e);
        while let Some(x) = src {
            s = format!("{s}: {x}");
            src = x.source();
        }
        s
    }
}

fn status_message(st: StatusCode) -> String {
    match st.as_u16() {
        401 | 403 => format!("Server refused access ({st}). The link may need a login or has expired: copy a fresh link from the browser."),
        404 | 410 => format!("File not found on the server ({st})."),
        429 => "Server says too many connections (429).".into(),
        _ => format!("Server answered {st}"),
    }
}

pub fn disposition_name(v: &str) -> Option<String> {
    let parts: Vec<&str> = v.split(';').map(|p| p.trim()).collect();
    for p in &parts {
        if p.to_ascii_lowercase().starts_with("filename*=") {
            let rest = p[10..].trim_matches('"');
            let enc = rest.splitn(3, '\'').nth(2).unwrap_or(rest);
            return Some(percent_decode_str(enc).decode_utf8_lossy().to_string());
        }
    }
    for p in &parts {
        if p.to_ascii_lowercase().starts_with("filename=") {
            let rest = p[9..].trim().trim_matches('"');
            return Some(percent_decode_str(rest).decode_utf8_lossy().to_string());
        }
    }
    None
}

pub fn name_from_url(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let after = path.split_once("://").map(|x| x.1).unwrap_or(path);
    let seg = after.split('/').skip(1).filter(|s| !s.is_empty()).last().unwrap_or("");
    let name = sanitize(&percent_decode_str(seg).decode_utf8_lossy());
    if name.is_empty() {
        "download".into()
    } else {
        name
    }
}

pub fn sanitize(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .collect();
    let mut s = cleaned.trim().trim_matches('.').trim().to_string();
    if s.chars().count() > 180 {
        let (stem, ext) = split_ext(&s);
        let stem: String = stem.chars().take(170).collect();
        s = format!("{stem}{ext}");
    }
    let upper = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "LPT1", "LPT2", "LPT3"];
    if reserved.contains(&upper.as_str()) {
        s = format!("_{s}");
    }
    s
}

pub fn split_ext(name: &str) -> (String, String) {
    match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 10 => (name[..i].to_string(), name[i..].to_string()),
        _ => (name.to_string(), String::new()),
    }
}

/// Adds a file extension from the content type when the name has none.
pub fn ensure_ext(name: String, mime: Option<&str>) -> String {
    if split_ext(&name).1.len() > 1 {
        return name;
    }
    let ext = match mime.unwrap_or("") {
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/x-matroska" => "mkv",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "audio/ogg" => "ogg",
        "application/pdf" => "pdf",
        "application/zip" | "application/x-zip-compressed" => "zip",
        "application/x-rar-compressed" | "application/vnd.rar" => "rar",
        "application/x-7z-compressed" => "7z",
        "application/x-msdownload" | "application/x-msdos-program" => "exe",
        "application/vnd.android.package-archive" => "apk",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "text/plain" => "txt",
        _ => return name,
    };
    format!("{name}.{ext}")
}

/// The unfinished file of a download: "name.ext.druto".
pub fn part_of(fin: &Path) -> PathBuf {
    PathBuf::from(format!("{}.druto", fin.display()))
}

/// Claims a file name in `dir` for a new download by creating its part file
/// with `create_new`, which Windows does atomically: two downloads started at the
/// same moment can never end up writing into the same file. Takes "name (1).ext",
/// "name (2).ext"… when the name is used by a file or another download.
/// Returns the final path (without ".druto").
pub fn reserve(dir: &Path, name: &str) -> io::Result<PathBuf> {
    for i in 0..10_000 {
        let fin = crate::winutil::numbered(dir, name, i);
        if fin.exists() {
            continue;
        }
        match std::fs::OpenOptions::new().write(true).create_new(true).open(part_of(&fin)) {
            Ok(_) => return Ok(fin),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("no free file name"))
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(disposition_name("attachment; filename=\"a b.zip\"").unwrap(), "a b.zip");
        assert_eq!(disposition_name("attachment; filename*=UTF-8''%E0%A6%95.pdf").unwrap(), "ক.pdf");
        assert_eq!(name_from_url("https://x.com/dir/My%20File.iso?x=1"), "My File.iso");
        assert_eq!(name_from_url("https://x.com/"), "download");
        assert_eq!(sanitize("a:b?.txt"), "a_b_.txt");
        assert_eq!(ensure_ext("video".into(), Some("video/mp4")), "video.mp4");
    }

    /// A hostile test server: ranges work, every 5th response is cut off halfway,
    /// and more than 6 connections at once get 503. The file must still come out exact.
    async fn flaky_server(data: Arc<Vec<u8>>, limit: u32, flaky: bool, delay_ms: u64) -> (String, Arc<AtomicU32>) {
        use axum::{body::Body, http::{HeaderMap as H, StatusCode as S}, response::Response, routing::get, Router};
        let active = Arc::new(AtomicU32::new(0));
        let reqs = Arc::new(AtomicU32::new(0));
        let max_seen = Arc::new(AtomicU32::new(0));
        let (a, r, m) = (active.clone(), reqs.clone(), max_seen.clone());
        let app = Router::new().route(
            "/file.bin",
            get(move |h: H| {
                let (data, active, reqs, max_seen) = (data.clone(), a.clone(), r.clone(), m.clone());
                async move {
                    let n = reqs.fetch_add(1, Ordering::SeqCst) + 1;
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    if now > limit {
                        active.fetch_sub(1, Ordering::SeqCst);
                        return Response::builder().status(S::SERVICE_UNAVAILABLE).body(Body::empty()).unwrap();
                    }
                    max_seen.fetch_max(now, Ordering::SeqCst);
                    let len = data.len() as u64;
                    let (s, e) = h
                        .get("range")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.strip_prefix("bytes="))
                        .and_then(|v| v.split_once('-'))
                        .map(|(a, b)| (a.parse::<u64>().unwrap(), b.parse::<u64>().unwrap_or(len - 1).min(len - 1)))
                        .unwrap_or((0, len - 1));
                    let slice = data[s as usize..=e as usize].to_vec();
                    let cut = flaky && n % 5 == 0 && slice.len() > 64 * 1024;
                    let guard_active = active.clone();
                    let stream = futures_util::stream::iter(
                        slice
                            .chunks(16 * 1024)
                            .enumerate()
                            .map(|(i, c)| (i, c.to_vec()))
                            .collect::<Vec<_>>(),
                    )
                    .then(move |(i, c)| async move {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        if cut && i == 3 {
                            Err(io::Error::other("cut"))
                        } else {
                            Ok::<_, io::Error>(c)
                        }
                    });
                    struct Dec(Arc<AtomicU32>);
                    impl Drop for Dec {
                        fn drop(&mut self) {
                            self.0.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                    let dec = Dec(guard_active);
                    let stream = stream.map(move |x| {
                        let _keep = &dec;
                        x
                    });
                    Response::builder()
                        .status(if h.contains_key("range") { S::PARTIAL_CONTENT } else { S::OK })
                        .header("content-range", format!("bytes {s}-{e}/{len}"))
                        .header("content-length", (e - s + 1).to_string())
                        .header("etag", "\"v1\"")
                        .header("content-disposition", "attachment; filename=\"test file.bin\"")
                        .body(Body::from_stream(stream))
                        .unwrap()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}/file.bin"), max_seen)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn downloads_exact_file_through_a_hostile_server() {
        let data: Vec<u8> = (0..24 * 1024 * 1024u64).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let want = hex::encode(Sha256::digest(&data));
        let size = data.len() as u64;
        let (url, max_seen) = flaky_server(Arc::new(data), 6, true, 1).await;

        let client = Client::builder().http1_only().build().unwrap();
        let headers = build_headers(&ReqInfo::default());
        let p = probe(&client, &url, &headers).await.unwrap();
        assert_eq!(p.size, Some(size));
        assert!(p.ranges);
        assert_eq!(p.file_name.as_deref(), Some("test file.bin"));
        assert_eq!(p.validator.as_deref(), Some("\"v1\""));

        let path = std::env::temp_dir().join(format!("druto-test-{}.bin", std::process::id()));
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        make_sparse(&file);
        file.set_len(size).unwrap();
        let job = Arc::new(Job::new(initial_segments(Some(size), true, 16), file));
        let ctx = Arc::new(Ctx { client, url, headers, validator: p.validator, ranged: true, limiter: Arc::new(Limiter::new(0)) });
        let t = Instant::now();
        run(job.clone(), ctx, 16).await.unwrap();
        assert!(job.complete(), "all ranges finished");
        drop(job);
        let have = sha256_file(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(have, want, "file must be byte-for-byte identical");
        assert!(max_seen.load(Ordering::SeqCst) <= 6);
        eprintln!("24 MiB through a flaky server in {:?}", t.elapsed());
    }

    /// Each connection is capped near 2 MB/s (like many CDNs): Druto has to discover
    /// on its own that more connections help, and the file must still be exact.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn ramps_up_when_more_connections_help() {
        let data: Vec<u8> = (0..48 * 1024 * 1024u64).map(|i| (i.wrapping_mul(40503) >> 7) as u8).collect();
        let want = hex::encode(Sha256::digest(&data));
        let size = data.len() as u64;
        let (url, max_seen) = flaky_server(Arc::new(data), 64, false, 8).await;
        let client = Client::builder().http1_only().build().unwrap();
        let headers = build_headers(&ReqInfo::default());
        let path = std::env::temp_dir().join(format!("druto-ramp-{}.bin", std::process::id()));
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        make_sparse(&file);
        file.set_len(size).unwrap();
        let job = Arc::new(Job::new(initial_segments(Some(size), true, 16), file));
        let ctx = Arc::new(Ctx { client, url, headers, validator: None, ranged: true, limiter: Arc::new(Limiter::new(0)) });
        let t = Instant::now();
        run(job.clone(), ctx, 16).await.unwrap();
        let secs = t.elapsed().as_secs_f64();
        drop(job);
        let have = sha256_file(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(have, want);
        let peak = max_seen.load(Ordering::SeqCst);
        eprintln!("48 MiB, ~2 MB/s per connection: {secs:.1}s, {:.1} MB/s, peak {peak} connections", 48.0 / secs);
        assert!(peak >= 12, "should have ramped up, peak was {peak}");
    }

    /// Real-internet comparison: one connection vs sixteen, 15 seconds each.
    /// Run with: DRUTO_URL=<big file> cargo test real_speed -- --ignored --nocapture
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore]
    async fn real_speed() {
        let url = std::env::var("DRUTO_URL").expect("set DRUTO_URL");
        let client = Client::builder().http1_only().build().unwrap();
        let headers = build_headers(&ReqInfo::default());
        let p = probe(&client, &url, &headers).await.unwrap();
        let size = p.size.unwrap();
        for conns in [1u32, 16] {
            let path = std::env::temp_dir().join(format!("druto-speed-{conns}.bin"));
            let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
            make_sparse(&file);
        file.set_len(size).unwrap();
            let job = Arc::new(Job::new(initial_segments(Some(size), true, conns), file));
            let ctx = Arc::new(Ctx { client: client.clone(), url: p.final_url.clone(), headers: headers.clone(), validator: p.validator.clone(), ranged: true, limiter: Arc::new(Limiter::new(0)) });
            let j = job.clone();
            let h = tokio::spawn(run(j, ctx, conns));
            for s in 1..=15 {
                let b0 = job.bytes();
                tokio::time::sleep(Duration::from_secs(1)).await;
                if s % 3 == 0 {
                    eprintln!("   {conns}: t={s}s conns={} {:.2} MB/s", job.conns.load(Ordering::SeqCst), (job.bytes() - b0) as f64 / 1048576.0);
                }
            }
            job.stop.store(true, Ordering::SeqCst);
            let _ = h.await;
            let got: u64 = job.segs.lock().iter().map(|s| s.done).sum();
            drop(job);
            let _ = std::fs::remove_file(&path);
            eprintln!("{conns:>2} connection(s): {:.2} MB/s", got as f64 / 15.0 / 1048576.0);
        }
    }

    /// The bug from the audit: two files with the same name started together wrote
    /// into one part file. Sixteen threads claim the same name at once: every one
    /// must get its own file.
    #[test]
    fn same_name_downloads_never_share_a_file() {
        let dir = std::env::temp_dir().join(format!("druto-reserve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("same.bin"), b"an older file the user has").unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(16));
        let handles: Vec<_> = (0..16)
            .map(|_| {
                let (d, b) = (dir.clone(), barrier.clone());
                std::thread::spawn(move || {
                    b.wait();
                    reserve(&d, "same.bin").unwrap()
                })
            })
            .collect();
        let mut got: Vec<PathBuf> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        got.sort();
        got.dedup();
        assert_eq!(got.len(), 16, "every download needs its own file");
        assert!(!got.contains(&dir.join("same.bin")), "an existing file is never reused");
        assert!(got.iter().all(|f| part_of(f).is_file()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn splitting() {
        let s = initial_segments(Some(100 * 1024 * 1024), true, 16);
        assert_eq!(s.len(), 4);
        assert_eq!(s.last().unwrap().end, 100 * 1024 * 1024);
        let small = initial_segments(Some(3 * 1024 * 1024), true, 16);
        assert_eq!(small.len(), 3);
        assert_eq!(initial_segments(None, false, 16)[0].end, u64::MAX);
    }
}
