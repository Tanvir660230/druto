//! Helper programs for video sites, fetched once on first use:
//! yt-dlp (reads the video sites), ffmpeg (joins video with sound, makes MP3)
//! and a JavaScript runtime (YouTube needs one to unlock its video links).
//! Copies already on the PC are used instead of downloading new ones.

use futures_util::StreamExt;
use reqwest::Client;
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const YTDLP_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";
const FFMPEG_URL: &str = "https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl-shared.zip";
const DENO_URL: &str = "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip";
/// yt-dlp must keep up with the video sites: look for a new version this often.
const UPDATE_EVERY: Duration = Duration::from_secs(2 * 24 * 3600);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct Tools {
    pub dir: PathBuf,
    lock: tokio::sync::Mutex<()>,
}

/// Where each helper is, ready to pass to yt-dlp.
#[derive(Clone, Debug)]
pub struct Found {
    pub ytdlp: PathBuf,
    pub ffmpeg: PathBuf,
    /// Extra yt-dlp arguments that point it at a JavaScript runtime.
    pub js_args: Vec<String>,
}

pub fn command(program: &Path) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(program);
    c.env("PYTHONIOENCODING", "utf-8").env("PYTHONUTF8", "1").kill_on_drop(true);
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

/// Stops a program and everything it started (yt-dlp starts ffmpeg).
pub fn kill_tree(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
}

fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

impl Tools {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, lock: tokio::sync::Mutex::new(()) }
    }

    /// Makes sure every helper is there, downloading what is missing.
    /// `report` gets short progress messages for the window.
    pub async fn ensure(&self, client: &Client, report: &(dyn Fn(String) + Send + Sync)) -> Result<Found, String> {
        let _one_at_a_time = self.lock.lock().await;
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("Could not create {}: {e}", self.dir.display()))?;

        let ytdlp = self.dir.join("yt-dlp.exe");
        if !ytdlp.is_file() {
            fetch(client, YTDLP_URL, &ytdlp, "yt-dlp", report).await?;
            touch(&self.dir.join("yt-dlp.checked"));
        } else {
            self.update_if_old(&ytdlp, report).await;
        }

        let ffmpeg = match self.ffmpeg() {
            Some(p) => p,
            None => {
                let zip = self.dir.join("ffmpeg.zip");
                fetch(client, FFMPEG_URL, &zip, "ffmpeg", report).await?;
                report("Unpacking ffmpeg…".into());
                let tmp = self.dir.join("ffmpeg-unpack");
                let _ = std::fs::remove_dir_all(&tmp);
                unzip(&zip, &tmp).await?;
                let bin = find_file(&tmp, "ffmpeg.exe", 4)
                    .and_then(|p| p.parent().map(|x| x.to_path_buf()))
                    .ok_or("ffmpeg.exe was not in the download")?;
                let dest = self.dir.join("ffmpeg");
                let _ = std::fs::remove_dir_all(&dest);
                std::fs::rename(&bin, &dest).map_err(|e| format!("Could not set up ffmpeg: {e}"))?;
                let _ = std::fs::remove_dir_all(&tmp);
                let _ = std::fs::remove_file(&zip);
                dest
            }
        };

        let js_args = match self.js_runtime() {
            Some(args) => args,
            None => {
                let zip = self.dir.join("deno.zip");
                fetch(client, DENO_URL, &zip, "Deno (for YouTube)", report).await?;
                report("Unpacking Deno…".into());
                unzip(&zip, &self.dir).await?;
                let _ = std::fs::remove_file(&zip);
                self.js_runtime().ok_or("Deno could not be set up")?
            }
        };
        Ok(Found { ytdlp, ffmpeg, js_args })
    }

    /// Our own copy first, then one already installed on the PC.
    fn ffmpeg(&self) -> Option<PathBuf> {
        let own = self.dir.join("ffmpeg");
        if own.join("ffmpeg.exe").is_file() {
            return Some(own);
        }
        on_path("ffmpeg.exe").filter(|_| on_path("ffprobe.exe").is_some())
    }

    /// yt-dlp finds Deno by itself next to yt-dlp.exe or on PATH; Node must be named.
    fn js_runtime(&self) -> Option<Vec<String>> {
        if self.dir.join("deno.exe").is_file() || on_path("deno.exe").is_some() {
            return Some(vec![]);
        }
        on_path("node.exe").map(|p| vec!["--js-runtimes".into(), format!("node:{}", p.display())])
    }

    async fn update_if_old(&self, ytdlp: &Path, report: &(dyn Fn(String) + Send + Sync)) {
        let stamp = self.dir.join("yt-dlp.checked");
        let age = std::fs::metadata(&stamp)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok());
        if age.is_some_and(|a| a < UPDATE_EVERY) {
            return;
        }
        report("Updating yt-dlp…".into());
        self.update(ytdlp).await;
        touch(&stamp);
    }

    /// Asks yt-dlp to replace itself with the newest version. Best effort.
    pub async fn update(&self, ytdlp: &Path) {
        let run = command(ytdlp).arg("-U").output();
        let _ = tokio::time::timeout(Duration::from_secs(90), run).await;
    }
}

fn touch(p: &Path) {
    let _ = std::fs::write(p, chrono::Utc::now().to_rfc3339());
}

fn find_file(dir: &Path, name: &str, depth: u32) -> Option<PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_file() && p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name)) {
            return Some(p);
        }
        if p.is_dir() && depth > 0 {
            if let Some(f) = find_file(&p, name, depth - 1) {
                return Some(f);
            }
        }
    }
    None
}

async fn unzip(zip: &Path, into: &Path) -> Result<(), String> {
    std::fs::create_dir_all(into).map_err(|e| e.to_string())?;
    // Windows 10 and 11 come with a tar that reads zip files.
    let tar = std::env::var_os("SystemRoot")
        .map(|r| PathBuf::from(r).join("System32").join("tar.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("tar.exe"));
    let out = command(&tar)
        .arg("-xf")
        .arg(zip)
        .arg("-C")
        .arg(into)
        .output()
        .await
        .map_err(|e| format!("Could not unpack {}: {e}", zip.display()))?;
    if !out.status.success() {
        return Err(format!("Could not unpack {}: {}", zip.display(), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

async fn fetch(client: &Client, url: &str, dest: &Path, label: &str, report: &(dyn Fn(String) + Send + Sync)) -> Result<(), String> {
    report(format!("Getting {label}, needed once…"));
    let resp = client
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Could not download {label}: {e}"))?;
    let total = resp.content_length();
    let tmp = dest.with_extension("download");
    let mut file = tokio::fs::File::create(&tmp).await.map_err(|e| e.to_string())?;
    let mut got = 0u64;
    let mut last_pct = u64::MAX;
    let mut stream = resp.bytes_stream();
    use tokio::io::AsyncWriteExt;
    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(60), stream.next())
        .await
        .map_err(|_| format!("Downloading {label} stalled"))?
    {
        let chunk = chunk.map_err(|e| format!("Could not download {label}: {e}"))?;
        file.write_all(&chunk).await.map_err(|e| format!("Could not save {label}: {e}"))?;
        got += chunk.len() as u64;
        if let Some(t) = total.filter(|t| *t > 0) {
            let pct = got * 100 / t;
            if pct != last_pct {
                last_pct = pct;
                report(format!("Getting {label}, needed once: {pct}%"));
            }
        }
    }
    file.flush().await.map_err(|e| e.to_string())?;
    drop(file);
    if total.is_some_and(|t| t != got) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("The {label} download was cut short. Try again."));
    }
    std::fs::rename(&tmp, dest).map_err(|e| format!("Could not save {label}: {e}"))
}
