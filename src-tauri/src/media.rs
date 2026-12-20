//! Videos and songs from video sites (YouTube, Facebook, TikTok and about a
//! thousand more) through yt-dlp: reading the page, picking a quality, joining
//! video with sound and turning it into MP3.

use crate::tools::{self, Found};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, BufReader};

const HEIGHTS: [u64; 8] = [4320, 2160, 1440, 1080, 720, 480, 360, 240];

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct MediaOption {
    pub id: String,
    pub label: String,
    pub size: Option<u64>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub url: String,
    pub title: String,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct MediaProbe {
    pub title: String,
    pub uploader: Option<String>,
    pub duration: Option<f64>,
    pub thumbnail: Option<String>,
    pub site: Option<String>,
    pub options: Vec<MediaOption>,
    /// Set when the link is a playlist or channel.
    pub playlist: Option<String>,
    pub entries: Vec<Entry>,
    /// The link points at one video inside a playlist.
    pub in_playlist: bool,
}

/// Live state of one yt-dlp run, read by the window twice a second.
#[derive(Default)]
pub struct MediaJob {
    pub stop: AtomicBool,
    pub downloaded: AtomicU64,
    /// Expected size; 0 while unknown.
    pub total: AtomicU64,
    pub speed: AtomicU64,
    pub phase: Mutex<Option<String>>,
    /// yt-dlp and everything it started (ffmpeg): killed together.
    procs: Mutex<Option<std::sync::Arc<crate::winutil::ProcJob>>>,
}

impl MediaJob {
    pub fn set_phase(&self, p: Option<String>) {
        *self.phase.lock() = p;
    }
    pub fn halt(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.procs.lock().as_ref() {
            j.kill();
        }
    }
}

/// yt-dlp arguments for the chosen quality.
pub fn format_args(fmt: &str) -> Vec<String> {
    let v = |s: &str| s.to_string();
    match fmt {
        "mp3" => vec![v("-f"), v("ba/b"), v("-x"), v("--audio-format"), v("mp3"), v("--audio-quality"), v("0"), v("--embed-thumbnail"), v("--embed-metadata")],
        "m4a" => vec![v("-f"), v("ba[ext=m4a]/ba/b"), v("-x"), v("--audio-format"), v("m4a"), v("--embed-thumbnail"), v("--embed-metadata")],
        h if h.parse::<u32>().is_ok() => vec![
            v("-f"),
            v("bv*+ba/b"),
            v("-S"),
            format!("res:{h},fps,ext:mp4:m4a"),
            v("--merge-output-format"),
            v("mp4"),
            v("--embed-metadata"),
            v("--embed-chapters"),
        ],
        _ => vec![v("-f"), v("bv*+ba/b"), v("-S"), v("res,fps,ext:mp4:m4a"), v("--merge-output-format"), v("mp4"), v("--embed-metadata"), v("--embed-chapters")],
    }
}

pub fn ext_for(fmt: &str) -> &'static str {
    match fmt {
        "mp3" => "mp3",
        "m4a" => "m4a",
        _ => "mp4",
    }
}

pub fn is_audio(fmt: &str) -> bool {
    matches!(fmt, "mp3" | "m4a")
}

/// Reads a page: the title, the qualities on offer with their sizes, or the
/// list of videos when it is a playlist.
pub async fn probe(found: &Found, url: &str, whole_playlist: bool) -> Result<MediaProbe, String> {
    let mut c = tools::command(&found.ytdlp);
    c.args(["-J", "--flat-playlist", "--no-warnings", "--ignore-config"]);
    c.arg(if whole_playlist { "--yes-playlist" } else { "--no-playlist" });
    c.args(&found.js_args);
    c.arg("--").arg(url);
    let out = tools::output(c, Duration::from_secs(90)).await?;
    if !out.status.success() {
        return Err(friendly_error(&String::from_utf8_lossy(&out.stderr)));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("yt-dlp gave an answer Druto could not read: {e}"))?;
    let mut p = MediaProbe {
        title: str_of(&v, "title").unwrap_or_else(|| "Video".into()),
        uploader: str_of(&v, "uploader").or_else(|| str_of(&v, "channel")),
        duration: v.get("duration").and_then(Value::as_f64),
        thumbnail: str_of(&v, "thumbnail"),
        site: str_of(&v, "extractor_key"),
        in_playlist: url.contains("list="),
        ..Default::default()
    };
    if v.get("_type").and_then(Value::as_str) == Some("playlist") {
        p.playlist = Some(p.title.clone());
        p.entries = v
            .get("entries")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|e| {
                        let u = str_of(e, "url").or_else(|| str_of(e, "webpage_url"))?;
                        let u = if u.starts_with("http") { u } else { format!("https://www.youtube.com/watch?v={u}") };
                        Some(Entry { url: u, title: str_of(e, "title").unwrap_or_default() })
                    })
                    .collect()
            })
            .unwrap_or_default();
        p.options = default_options();
    } else {
        p.options = options_from(&v);
    }
    Ok(p)
}

fn str_of(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(|s| s.to_string()).filter(|s| !s.is_empty())
}

fn size_of(f: &Value) -> Option<u64> {
    f.get("filesize").and_then(Value::as_f64).or_else(|| f.get("filesize_approx").and_then(Value::as_f64)).map(|x| x as u64)
}

fn default_options() -> Vec<MediaOption> {
    let mut o: Vec<MediaOption> = ["best", "1080", "720", "480"]
        .iter()
        .map(|id| MediaOption { id: id.to_string(), label: if *id == "best" { "Best quality".into() } else { format!("{id}p") }, size: None })
        .collect();
    o.push(MediaOption { id: "mp3".into(), label: "MP3 audio".into(), size: None });
    o.push(MediaOption { id: "m4a".into(), label: "M4A audio (original sound, no re-encoding)".into(), size: None });
    o
}

/// The qualities a video offers, each with the size video and sound will take together.
pub fn options_from(v: &Value) -> Vec<MediaOption> {
    let formats: Vec<&Value> = v.get("formats").and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default();
    if formats.is_empty() {
        let mut o = vec![MediaOption { id: "best".into(), label: "Best quality".into(), size: size_of(v) }];
        o.push(MediaOption { id: "mp3".into(), label: "MP3 audio".into(), size: None });
        return o;
    }
    let codec = |f: &Value, k: &str| f.get(k).and_then(Value::as_str).unwrap_or("none").to_string();
    let is_av = |f: &Value| f.get("protocol").and_then(Value::as_str) != Some("mhtml") && codec(f, "ext") != "mhtml";
    let audio = formats
        .iter()
        .filter(|f| is_av(f))
        .filter(|f| codec(f, "vcodec") == "none" && codec(f, "acodec") != "none")
        .max_by(|a, b| {
            let br = |f: &Value| f.get("abr").and_then(Value::as_f64).unwrap_or(0.0);
            br(a).total_cmp(&br(b))
        });
    let audio_size = audio.and_then(|a| size_of(a));
    let mut out = vec![];
    let mut seen_best = None;
    for h in HEIGHTS {
        // Best video at this height, preferring mp4 like the download will.
        let best = formats
            .iter()
            .filter(|f| is_av(f))
            .filter(|f| codec(f, "vcodec") != "none" && f.get("height").and_then(Value::as_u64) == Some(h))
            .max_by_key(|f| (codec(f, "ext") == "mp4", f.get("tbr").and_then(Value::as_f64).unwrap_or(0.0) as u64));
        let Some(f) = best else { continue };
        let needs_audio = codec(f, "acodec") == "none";
        let size = match (size_of(f), needs_audio) {
            (Some(s), true) => Some(s + audio_size.unwrap_or(0)),
            (s, _) => s,
        };
        if seen_best.is_none() {
            seen_best = Some(size);
        }
        let label = match h {
            4320 => "8K (4320p)".to_string(),
            2160 => "4K (2160p)".to_string(),
            1440 => "2K (1440p)".to_string(),
            _ => format!("{h}p"),
        };
        out.push(MediaOption { id: h.to_string(), label, size });
    }
    if out.is_empty() {
        out.push(MediaOption { id: "best".into(), label: "Best quality".into(), size: size_of(v) });
    }
    if audio.is_some() || out.iter().any(|_| true) {
        out.push(MediaOption { id: "mp3".into(), label: "MP3 audio".into(), size: audio_size });
        out.push(MediaOption { id: "m4a".into(), label: "M4A audio (original sound, no re-encoding)".into(), size: audio_size });
    }
    out
}

/// The video's own title, made safe for a Windows file name.
pub fn file_title(title: &str) -> String {
    let t: String = title
        .chars()
        .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() { '_' } else { c })
        .collect();
    let t = t.trim().trim_end_matches('.').trim();
    let t: String = t.chars().take(150).collect();
    if t.is_empty() {
        "video".into()
    } else {
        t
    }
}

pub enum End {
    Done(PathBuf),
    Stopped,
}

/// The hidden folder a video is downloaded in until it is finished. Each
/// download has its own, so two videos with the same title never share their
/// unfinished pieces, and deleting a download removes every piece of it.
pub fn work_dir(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!(".druto-{}", id.split('-').next().unwrap_or(id)))
}

/// Downloads one video or song into `work` (see [`work_dir`]). Returns where the finished file is.
pub async fn download(job: &MediaJob, found: &Found, url: &str, fmt: &str, work: &Path, title: &str, referer: Option<&str>) -> Result<End, String> {
    let fresh = !work.exists();
    std::fs::create_dir_all(work).map_err(|e| format!("Could not create the folder {}: {e}", work.display()))?;
    if fresh {
        crate::winutil::hide(work);
    }
    let dir = work;
    let marker = work.join("druto.path");
    let size_file = work.join("druto.size");
    let _ = std::fs::remove_file(&marker);
    let mut c = tools::command(&found.ytdlp);
    c.args(["--ignore-config", "--newline", "--no-colors", "--progress", "--no-playlist", "--no-mtime", "--windows-filenames"]);
    c.args(["--retries", "15", "--fragment-retries", "15", "--concurrent-fragments", "4"]);
    c.arg("--progress-template").arg(
        "download:DRUTO|%(progress.status)s|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s",
    );
    c.arg("--print-to-file").arg("after_move:%(filepath)s").arg(&marker);
    c.arg("--print-to-file").arg("video:%(filesize,filesize_approx)s").arg(&size_file);
    c.arg("--ffmpeg-location").arg(&found.ffmpeg);
    c.arg("-P").arg(dir);
    let name = if title.trim().is_empty() { "%(title).150B".to_string() } else { file_title(title).replace('%', "%%") };
    c.arg("-o").arg(format!("{name}.%(ext)s"));
    c.args(format_args(fmt));
    c.args(&found.js_args);
    if let Some(r) = referer.filter(|r| r.starts_with("http") && !crate::model::is_media_page(url)) {
        c.arg("--referer").arg(r);
    }
    c.arg("--").arg(url);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = c.spawn().map_err(|e| format!("Could not run yt-dlp: {e}"))?;
    if let Some(j) = crate::winutil::ProcJob::new() {
        j.add(&child);
        *job.procs.lock() = Some(std::sync::Arc::new(j));
    }
    // Paused while yt-dlp was starting.
    if job.stop.load(Ordering::SeqCst) {
        job.halt();
    }
    let mut out = BufReader::new(child.stdout.take().ok_or("no output from yt-dlp")?).lines();
    let mut err = BufReader::new(child.stderr.take().ok_or("no output from yt-dlp")?).lines();

    let mut done_streams = 0u64; // bytes of streams already finished (video before sound)
    let mut cur_total;
    let mut expected = 0u64;
    let mut last_error = String::new();
    let mut last_path: Option<PathBuf> = None;
    let mut out_open = true;
    let mut err_open = true;
    let mut tick = tokio::time::interval(Duration::from_millis(300));
    while out_open || err_open {
        tokio::select! {
            l = out.next_line(), if out_open => match l {
                Ok(Some(line)) => {
                    if let Some(rest) = line.strip_prefix("DRUTO|") {
                        let f: Vec<&str> = rest.split('|').collect();
                        let num = |i: usize| f.get(i).and_then(|s| s.parse::<f64>().ok()).map(|x| x as u64);
                        let status = f.first().copied().unwrap_or("");
                        let got = num(1).unwrap_or(0);
                        let total = num(2).or_else(|| num(3)).unwrap_or(0);
                        if expected == 0 {
                            expected = std::fs::read_to_string(&size_file).ok().and_then(|s| s.trim().lines().last().and_then(|x| x.parse::<f64>().ok())).map(|x| x as u64).unwrap_or(0);
                        }
                        cur_total = total.max(got);
                        job.downloaded.store(done_streams + got, Ordering::Relaxed);
                        job.total.store(expected.max(done_streams + cur_total), Ordering::Relaxed);
                        job.speed.store(num(4).unwrap_or(0), Ordering::Relaxed);
                        if status == "finished" {
                            done_streams += cur_total;
                        }
                        job.set_phase(None);
                    } else {
                        note_line(job, &line, &mut last_path, fmt);
                    }
                }
                _ => out_open = false,
            },
            l = err.next_line(), if err_open => match l {
                Ok(Some(line)) => {
                    if let Some(e) = line.strip_prefix("ERROR:") {
                        last_error = e.trim().to_string();
                    }
                }
                _ => err_open = false,
            },
            _ = tick.tick() => {
                if job.stop.load(Ordering::SeqCst) {
                    job.halt();
                    let _ = child.start_kill();
                }
            }
        }
    }
    let status = child.wait().await.map_err(|e| e.to_string())?;
    // ffmpeg may still be finishing up inside the job: end it before touching the files.
    if let Some(j) = job.procs.lock().take() {
        j.kill();
    }
    let printed = std::fs::read_to_string(&marker).ok();
    let _ = std::fs::remove_file(&marker);
    let _ = std::fs::remove_file(&size_file);
    if job.stop.load(Ordering::SeqCst) {
        return Ok(End::Stopped);
    }
    if !status.success() {
        return Err(if last_error.is_empty() { format!("yt-dlp stopped with code {}", status.code().unwrap_or(-1)) } else { friendly_error(&last_error) });
    }
    let path = printed
        .and_then(|s| s.lines().rev().find(|l| !l.trim().is_empty()).map(|l| PathBuf::from(l.trim())))
        .filter(|p| p.is_file())
        .or(last_path.filter(|p| p.is_file()))
        .ok_or("yt-dlp finished but Druto could not find the file it made")?;
    Ok(End::Done(path))
}

/// Picks up what yt-dlp is doing from its log lines.
fn note_line(job: &MediaJob, line: &str, last_path: &mut Option<PathBuf>, fmt: &str) {
    let quoted = |s: &str| s.split('"').nth(1).map(PathBuf::from);
    if line.starts_with("[Merger]") {
        job.set_phase(Some("Joining video and sound".into()));
        if let Some(p) = quoted(line) {
            *last_path = Some(p);
        }
    } else if let Some(p) = line.strip_prefix("[ExtractAudio] Destination: ") {
        job.set_phase(Some(if fmt == "mp3" { "Making the MP3".into() } else { "Saving the sound".into() }));
        *last_path = Some(PathBuf::from(p.trim()));
    } else if line.starts_with("[EmbedThumbnail]") {
        job.set_phase(Some("Adding the cover picture".into()));
    } else if line.starts_with("[Metadata]") {
        job.set_phase(Some("Adding title and details".into()));
    } else if let Some(p) = line.strip_prefix("[download] Destination: ") {
        *last_path = Some(PathBuf::from(p.trim()));
    } else if let Some(p) = line.strip_prefix("[download] ").and_then(|r| r.strip_suffix(" has already been downloaded")) {
        *last_path = Some(PathBuf::from(p.trim()));
    } else if line.starts_with("[youtube]") || line.starts_with("[info]") || line.starts_with("[generic]") {
        job.set_phase(Some("Reading the video page".into()));
    }
}

/// Errors that a newer yt-dlp often fixes (the site changed something).
pub fn needs_update(e: &str) -> bool {
    let l = e.to_ascii_lowercase();
    ["unable to extract", "nsig", "signature", "http error 403", "requested format is not available", "unsupported url", "player response", "did not get any data"]
        .iter()
        .any(|k| l.contains(k))
}

pub fn friendly_error(raw: &str) -> String {
    let line = raw.lines().rev().find(|l| l.contains("ERROR")).unwrap_or(raw).trim();
    let msg = line.trim_start_matches("ERROR:").trim();
    // "[youtube] abc123: Video unavailable" → "Video unavailable"
    let msg = if msg.starts_with('[') { msg.split_once(": ").map_or(msg, |(_, rest)| rest) } else { msg };
    let l = msg.to_ascii_lowercase();
    if l.contains("sign in to confirm your age") || l.contains("age-restricted") {
        "This video is for adults only and needs a signed-in account, so it cannot be downloaded.".into()
    } else if l.contains("sign in to confirm you") || l.contains("not a bot") {
        "YouTube asked to confirm this is not a robot. Wait a few minutes and press Resume.".into()
    } else if l.contains("private video") {
        "This video is private.".into()
    } else if l.contains("video unavailable") || l.contains("this video is not available") {
        "This video is not available: removed, or blocked in your country.".into()
    } else if l.contains("unsupported url") {
        "Druto could not find a video on this page.".into()
    } else if l.contains("drm") {
        "This video is locked (DRM) by the site and cannot be downloaded.".into()
    } else if l.contains("is live") || l.contains("live event") {
        "This is a live stream that has not ended yet. Try again after it ends.".into()
    } else {
        let s: String = msg.chars().take(300).collect();
        if s.is_empty() {
            "yt-dlp could not download this video".into()
        } else {
            s
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_options_with_sizes() {
        let v: Value = serde_json::json!({
            "title": "t",
            "formats": [
                {"format_id":"sb0","ext":"mhtml","protocol":"mhtml","vcodec":"none","acodec":"none","height":90},
                {"format_id":"140","ext":"m4a","vcodec":"none","acodec":"mp4a.40.2","abr":129.0,"filesize":3000000},
                {"format_id":"251","ext":"webm","vcodec":"none","acodec":"opus","abr":135.0,"filesize":3100000},
                {"format_id":"137","ext":"mp4","vcodec":"avc1","acodec":"none","height":1080,"tbr":4000.0,"filesize":50000000},
                {"format_id":"248","ext":"webm","vcodec":"vp9","acodec":"none","height":1080,"tbr":3000.0,"filesize":40000000},
                {"format_id":"18","ext":"mp4","vcodec":"avc1","acodec":"mp4a","height":360,"tbr":500.0,"filesize_approx":9000000}
            ]
        });
        let o = options_from(&v);
        let ids: Vec<&str> = o.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, ["1080", "360", "mp3", "m4a"]);
        assert_eq!(o[0].size, Some(50_000_000 + 3_100_000)); // mp4 video + best sound
        assert_eq!(o[1].size, Some(9_000_000)); // already has sound
    }

    #[test]
    fn errors_read_well() {
        assert_eq!(friendly_error("ERROR: [youtube] abc: Private video. Sign in if you've been granted access"), "This video is private.");
        assert!(needs_update("ERROR: [youtube] x: Unable to extract uploader id"));
        assert_eq!(file_title("a/b: c?"), "a_b_ c_");
    }
}
