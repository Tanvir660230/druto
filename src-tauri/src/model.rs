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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Download {
    pub id: String,
    pub url: String,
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
