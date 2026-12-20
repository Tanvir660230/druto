use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// One byte range of the file. `end` is exclusive and may shrink when another
/// connection takes over the second half of this range.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Segment {
    pub start: u64,
    pub end: u64,
    pub done: u64,
    #[serde(skip)]
    pub busy: bool,
}

impl Segment {
    pub fn pos(&self) -> u64 {
        self.start + self.done
    }
    pub fn remaining(&self) -> u64 {
        self.end.saturating_sub(self.pos())
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Waiting,
    Running,
    Paused,
    Done,
    Failed,
}

/// What kind of download this is: a plain file, a video or song from a video
/// site (through yt-dlp), or a torrent.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    File,
    Media,
    Torrent,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TorrentFile {
    pub name: String,
    pub size: u64,
    pub done: u64,
    pub selected: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Download {
    pub id: String,
    pub url: String,
    #[serde(default)]
    pub kind: Kind,
    #[serde(default)]
    pub final_url: Option<String>,
    pub file_name: String,
    #[serde(default)]
    pub name_locked: bool,
    pub dir: String,
    #[serde(default)]
    pub dir_locked: bool,
    #[serde(default)]
    pub part_path: Option<String>,
    pub size: Option<u64>,
    pub downloaded: u64,
    pub status: Status,
    pub error: Option<String>,
    pub resumable: bool,
    pub segments: Vec<Segment>,
    pub validator: Option<String>,
    pub referer: Option<String>,
    /// The browser's cookies for this link. Saved encrypted (DPAPI), only until it finishes.
    #[serde(with = "crate::winutil::secret", default)]
    pub cookies: Option<String>,
    pub user_agent: Option<String>,
    pub connections: u32,
    pub checksum: Option<String>,
    pub verified: Option<bool>,
    pub category: String,
    pub added_at: i64,
    pub finished_at: Option<i64>,
    /// Started by the user directly ("Start download"), so it does not wait for the queue.
    pub immediate: bool,
    #[serde(default)]
    pub probed: bool,
    /// Video sites: "best", a height such as "1080", "mp3" or "m4a".
    #[serde(default)]
    pub media_format: Option<String>,
    /// Torrents: the info hash (hex), known once the torrent's details arrived.
    #[serde(default)]
    pub info_hash: Option<String>,
    #[serde(default)]
    pub torrent_files: Vec<TorrentFile>,
    /// Torrents: the files to download (all when empty).
    #[serde(default)]
    pub only_files: Vec<usize>,
    /// Network failures retried by themselves so far.
    #[serde(default)]
    pub auto_retries: u32,
    /// "Start now": runs even when the downloads-at-once limit is reached.
    #[serde(default)]
    pub forced: bool,
    /// Torrents: the folder chosen on the first start, kept so resuming finds the files.
    #[serde(default)]
    pub out_dir: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub dir: String,
    pub categorize: bool,
    pub connections: u32,
    pub max_parallel: u32,
    pub speed_limit_kb: u64,
    pub schedule_on: bool,
    pub schedule_start: String,
    pub schedule_stop: String,
    pub intercept: bool,
    pub ask_before: bool,
    pub port: u16,
    /// Keep sharing a finished torrent with other people while Druto is open.
    pub seed: bool,
    /// Show a Windows notification when a download finishes.
    pub notify: bool,
    /// What to do when the queue has nothing left: "nothing" or "shutdown".
    pub after_queue: String,
    /// Video quality picked by default for video sites: "best", "1080", "720"…
    pub video_quality: String,
    /// Try failed downloads again by themselves when the network was the problem.
    pub auto_retry: bool,
    /// Closing the window keeps Druto in the tray (true) or quits it (false).
    pub close_to_tray: bool,
    /// Look for a new version of Druto once a day.
    pub auto_update: bool,
    /// "en", "bn", or "" to follow Windows.
    pub language: String,
    /// Offer to download links copied anywhere on the PC.
    pub clipboard_watch: bool,
    /// The welcome screen was seen.
    pub onboarded: bool,
    /// The "Druto is still running in the tray" tip was shown.
    pub tray_tip_shown: bool,
    /// "system", "light" or "dark".
    pub theme: String,
}

impl Default for Settings {
    fn default() -> Self {
        let base = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Druto");
        Self {
            dir: base.to_string_lossy().to_string(),
            categorize: true,
            connections: 16,
            max_parallel: 3,
            speed_limit_kb: 0,
            schedule_on: false,
            schedule_start: "02:00".into(),
            schedule_stop: "08:00".into(),
            intercept: true,
            ask_before: true,
            port: 47913,
            seed: false,
            notify: true,
            after_queue: "nothing".into(),
            video_quality: "1080".into(),
            auto_retry: true,
            close_to_tray: true,
            auto_update: true,
            language: String::new(),
            clipboard_watch: false,
            onboarded: false,
            tray_tip_shown: false,
            theme: "system".into(),
        }
    }
}

pub fn category_of(name: &str) -> String {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let c = match ext.as_str() {
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "m4v" | "flv" | "wmv" | "3gp" | "ts" | "mpg" | "mpeg" => "Video",
        "mp3" | "m4a" | "aac" | "wav" | "flac" | "ogg" | "opus" | "wma" => "Music",
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "iso" | "tgz" | "zst" => "Compressed",
        "exe" | "msi" | "apk" | "dmg" | "deb" | "rpm" | "appx" | "msix" | "appimage" => "Programs",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "csv" | "epub" | "odt" | "rtf" => "Documents",
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "svg" | "bmp" | "heic" | "psd" | "ai" | "avif" => "Images",
        _ => "Other",
    };
    c.to_string()
}

/// A link Druto treats as a torrent: magnet links, .torrent files and bare info hashes.
pub fn is_torrent_source(s: &str) -> bool {
    let t = s.trim();
    let lower = t.to_ascii_lowercase();
    lower.starts_with("magnet:")
        || lower.split(['?', '#']).next().unwrap_or("").ends_with(".torrent")
        || (t.len() == 40 && t.chars().all(|c| c.is_ascii_hexdigit()))
}

/// A copied link worth offering to download (clipboard watch): torrents and
/// links to programs, archives, videos, music and books. Not web pages.
pub fn looks_downloadable(url: &str) -> bool {
    let u = url.trim();
    if u.to_ascii_lowercase().starts_with("magnet:") {
        return true;
    }
    if !(u.starts_with("http://") || u.starts_with("https://")) {
        return false;
    }
    let path = u.split(['?', '#']).next().unwrap_or("");
    let name = path.rsplit('/').next().unwrap_or("");
    if !name.contains('.') {
        return false;
    }
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(category_of(name).as_str(), "Video" | "Music" | "Compressed" | "Programs") || matches!(ext.as_str(), "pdf" | "epub" | "torrent")
}

/// Pages Druto hands to yt-dlp instead of downloading the page itself.
pub fn is_media_page(url: &str) -> bool {
    let Some(host) = host_of(url) else { return false };
    let lower = url.to_ascii_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or("");
    if path.ends_with(".m3u8") {
        return true;
    }
    const SITES: &[&str] = &[
        "youtube.com",
        "youtu.be",
        "facebook.com",
        "fb.watch",
        "instagram.com",
        "tiktok.com",
        "twitter.com",
        "x.com",
        "vimeo.com",
        "dailymotion.com",
        "dai.ly",
        "soundcloud.com",
        "twitch.tv",
        "reddit.com",
        "v.redd.it",
        "bilibili.com",
        "pinterest.com",
        "linkedin.com",
        "threads.net",
        "rumble.com",
        "streamable.com",
        "bandcamp.com",
        "mixcloud.com",
        "ok.ru",
        "vk.com",
        "likee.video",
        "snapchat.com",
    ];
    // Plain files on these sites (pictures, downloads) still go through the normal engine.
    let looks_like_file = [".jpg", ".jpeg", ".png", ".gif", ".webp", ".zip", ".pdf", ".exe", ".mp4", ".mp3"]
        .iter()
        .any(|e| path.ends_with(e));
    !looks_like_file && SITES.iter().any(|s| host == *s || host.ends_with(&format!(".{s}")))
}

pub fn host_of(url: &str) -> Option<String> {
    let rest = url.split("://").nth(1)?;
    let host = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    let host = host.split(':').next()?.to_ascii_lowercase();
    Some(host.trim_start_matches("www.").trim_start_matches("m.").to_string())
}

/// Streaming services that lock their videos (DRM). Druto does not try them.
pub fn is_protected(url: &str) -> bool {
    let Some(host) = host_of(url) else { return false };
    const LOCKED: &[&str] = &[
        "netflix.com",
        "primevideo.com",
        "amazonvideo.com",
        "hotstar.com",
        "disneyplus.com",
        "spotify.com",
        "chorki.com",
        "hoichoi.tv",
        "bongobd.com",
        "binge.buzz",
        "toffeelive.com",
        "hulu.com",
        "max.com",
        "tv.apple.com",
    ];
    LOCKED.iter().any(|s| host == *s || host.ends_with(&format!(".{s}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert!(is_torrent_source("magnet:?xt=urn:btih:abc"));
        assert!(is_torrent_source("https://x.org/a/file.torrent?x=1"));
        assert!(is_torrent_source("dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c"));
        assert!(!is_torrent_source("https://x.org/a.zip"));
        assert!(is_media_page("https://www.youtube.com/watch?v=jNQXAC9IVRw"));
        assert!(is_media_page("https://youtu.be/jNQXAC9IVRw"));
        assert!(is_media_page("https://m.facebook.com/watch/?v=1"));
        assert!(is_media_page("https://cdn.example.com/live/index.m3u8?t=1"));
        assert!(!is_media_page("https://example.com/video.mp4"));
        assert!(!is_media_page("https://x.com/pic.jpg"));
        assert!(!is_media_page("https://notyoutube.com/watch"));
        assert!(is_protected("https://www.netflix.com/watch/1"));
        assert!(!is_protected("https://www.youtube.com/watch?v=1"));
        assert!(!is_protected("https://www.apple.com/iphone"));
        assert!(looks_downloadable("https://example.com/files/setup.exe?token=1"));
        assert!(looks_downloadable("magnet:?xt=urn:btih:abc"));
        assert!(looks_downloadable("https://x.org/a/book.pdf"));
        assert!(!looks_downloadable("https://example.com/page.html"));
        assert!(!looks_downloadable("https://example.com/about"));
        assert!(!looks_downloadable("just some text.zip"));
    }
}
