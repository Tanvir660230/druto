//! Helper programs for video sites, fetched once on first use:
//! yt-dlp (reads the video sites), ffmpeg (joins video with sound, makes MP3)
//! and a JavaScript runtime (YouTube needs one to unlock its video links).
//! Copies already on the PC are used instead of downloading new ones.
//! Every download is checked against the SHA-256 its project publishes.

use futures_util::StreamExt;
use reqwest::Client;
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

struct Asset {
    url: &'static str,
    sums: &'static str,
    name: &'static str,
    label: &'static str,
}

const YTDLP: Asset = Asset {
    url: "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe",
    sums: "https://github.com/yt-dlp/yt-dlp/releases/latest/download/SHA2-256SUMS",
    name: "yt-dlp.exe",
    label: "yt-dlp",
};
const FFMPEG: Asset = Asset {
    url: "https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl-shared.zip",
    sums: "https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest/checksums.sha256",
    name: "ffmpeg-master-latest-win64-gpl-shared.zip",
    label: "ffmpeg",
};
const DENO: Asset = Asset {
    url: "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip",
    sums: "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip.sha256sum",
    name: "deno-x86_64-pc-windows-msvc.zip",
    label: "Deno (for YouTube)",
};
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

/// Runs a helper to the end inside a job object, so nothing it starts is left
/// behind when Druto stops waiting for it.
pub async fn output(mut c: tokio::process::Command, limit: Duration) -> Result<std::process::Output, String> {
    use tokio::io::AsyncReadExt;
    c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let job = crate::winutil::ProcJob::new();
    let mut child = c.spawn().map_err(|e| format!("Could not run a helper program: {e}"))?;
    if let Some(j) = &job {
        j.add(&child);
    }
    let mut so = child.stdout.take();
    let mut se = child.stderr.take();
    let run = async {
        let (mut a, mut b) = (Vec::new(), Vec::new());
        let read_out = async {
            if let Some(s) = so.as_mut() {
                let _ = s.read_to_end(&mut a).await;
            }
        };
        let read_err = async {
            if let Some(s) = se.as_mut() {
                let _ = s.read_to_end(&mut b).await;
            }
        };
        tokio::join!(read_out, read_err);
        let status = child.wait().await.map_err(|e| e.to_string())?;
        Ok::<_, String>(std::process::Output { status, stdout: a, stderr: b })
    };
    match tokio::time::timeout(limit, run).await {
        Ok(r) => r,
        Err(_) => {
            if let Some(j) = &job {
                j.kill();
            }
            Err("The site took too long to answer".into())
        }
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

    /// Whether everything needed for video sites is already here (nothing to download).
    pub fn ready(&self) -> bool {
        self.dir.join("yt-dlp.exe").is_file() && self.ffmpeg().is_some() && self.js_runtime().is_some()
    }

    /// Makes sure every helper is there, downloading what is missing.
    /// `report` gets short progress messages for the window.
    pub async fn ensure(&self, client: &Client, report: &(dyn Fn(String) + Send + Sync)) -> Result<Found, String> {
        let _one_at_a_time = self.lock.lock().await;
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("Could not create {}: {e}", self.dir.display()))?;

        let ytdlp = self.dir.join("yt-dlp.exe");
        if !ytdlp.is_file() {
            fetch(client, &YTDLP, &ytdlp, report).await?;
            touch(&self.dir.join("yt-dlp.checked"));
        } else {
            self.update_if_old(&ytdlp, report).await;
        }

        let ffmpeg = match self.ffmpeg() {
            Some(p) => p,
            None => {
                let zip = self.dir.join("ffmpeg.zip");
                fetch(client, &FFMPEG, &zip, report).await?;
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
                fetch(client, &DENO, &zip, report).await?;
                report("Unpacking Deno…".into());
                unzip(&zip, &self.dir).await?;
                let _ = std::fs::remove_file(&zip);
                self.js_runtime().ok_or("Deno could not be set up")?
            }
        };
        crate::log_info!("video tools ready: ffmpeg {}, js {:?}", ffmpeg.display(), js_args);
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

    /// Asks yt-dlp to replace itself with the newest version (it checks the
    /// signature of what it downloads). Best effort.
    pub async fn update(&self, ytdlp: &Path) {
        let mut c = command(ytdlp);
        c.arg("-U");
        match output(c, Duration::from_secs(90)).await {
            Ok(o) => crate::log_info!("yt-dlp -U: {}", String::from_utf8_lossy(&o.stdout).lines().last().unwrap_or("")),
            Err(e) => crate::log_warn!("yt-dlp -U failed: {e}"),
        }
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
    let mut c = command(&tar);
    c.arg("-xf").arg(zip).arg("-C").arg(into);
    let out = output(c, Duration::from_secs(300)).await.map_err(|e| format!("Could not unpack {}: {e}", zip.display()))?;
    if !out.status.success() {
        return Err(format!("Could not unpack {}: {}", zip.display(), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

/// The SHA-256 a checksum file gives for `name`. Reads both the usual
/// "hash  name" lines and PowerShell's "Hash : …" report (Deno uses that).
pub fn expected_hash(sums: &str, name: &str) -> Option<String> {
    let is_hash = |t: &str| t.len() == 64 && t.chars().all(|c| c.is_ascii_hexdigit());
    for line in sums.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(h), Some(n)) = (parts.next(), parts.next()) {
            if is_hash(h) && n.trim_start_matches('*').eq_ignore_ascii_case(name) {
                return Some(h.to_ascii_lowercase());
            }
        }
    }
    // A file for one asset only: its single hash.
    let all: Vec<&str> = sums.split(|c: char| !c.is_ascii_hexdigit()).filter(|t| is_hash(t)).collect();
    (all.len() == 1).then(|| all[0].to_ascii_lowercase())
}

async fn fetch(client: &Client, a: &Asset, dest: &Path, report: &(dyn Fn(String) + Send + Sync)) -> Result<(), String> {
    let label = a.label;
    report(format!("Getting {label}, needed once…"));
    crate::log_info!("downloading helper {label}");
    let sums = client
        .get(a.sums)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Could not download {label}: {e}"))?
        .text()
        .await
        .map_err(|e| format!("Could not download {label}: {e}"))?;
    let want = expected_hash(&sums, a.name).ok_or_else(|| format!("Could not check {label}: its checksum list has no entry for it"))?;

    let resp = client
        .get(a.url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Could not download {label}: {e}"))?;
    let total = resp.content_length();
    let tmp = dest.with_extension("download");
    let mut file = tokio::fs::File::create(&tmp).await.map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut got = 0u64;
    let mut last_pct = u64::MAX;
    let mut stream = resp.bytes_stream();
    use tokio::io::AsyncWriteExt;
    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(60), stream.next())
        .await
        .map_err(|_| format!("Downloading {label} stalled"))?
    {
        let chunk = chunk.map_err(|e| format!("Could not download {label}: {e}"))?;
        hasher.update(&chunk);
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
    let have = hex::encode(hasher.finalize());
    if total.is_some_and(|t| t != got) || have != want {
        let _ = std::fs::remove_file(&tmp);
        crate::log_warn!("{label}: checksum mismatch (got {have}, want {want}, {got} bytes)");
        return Err(format!("The {label} download did not match its published checksum, so Druto did not use it. Try again."));
    }
    std::fs::rename(&tmp, dest).map_err(|e| format!("Could not save {label}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_checksum_formats() {
        let sums = "4ecf269cf8d492df9a1e5c8b52658a2b531bb18cb7739045229707fa3d8c76b6  yt-dlp.exe\n\
                    1111111111111111111111111111111111111111111111111111111111111111  yt-dlp_x86.exe\n";
        assert_eq!(expected_hash(sums, "yt-dlp.exe").unwrap(), "4ecf269cf8d492df9a1e5c8b52658a2b531bb18cb7739045229707fa3d8c76b6");
        assert_eq!(expected_hash(sums, "missing.exe"), None);
        let deno = "Algorithm : SHA256\r\nHash      : EFDEB5D780FABA02B4AF2DDDAAAE6B360C188F97F0E43774DF56E0240B7AEADE\r\nPath      : C:\\a\\deno\\deno\\target\\release\\deno-x86_64-pc-windows-msvc.zip\r\n";
        assert_eq!(
            expected_hash(deno, "deno-x86_64-pc-windows-msvc.zip").unwrap(),
            "efdeb5d780faba02b4af2dddaaae6b360c188f97f0e43774df56e0240b7aeade"
        );
    }
}
