//! A small log file for finding out what went wrong on someone else's PC.
//! %LOCALAPPDATA%\app.druto.downloader\logs\druto.log, rolled over at 2 MB
//! (one old copy kept). Never logs cookies or full links (they can hold tokens).

use parking_lot::Mutex;
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::OnceLock,
};

const MAX: u64 = 2 * 1024 * 1024;

struct Log {
    dir: PathBuf,
    file: Mutex<Option<File>>,
}

static LOG: OnceLock<Log> = OnceLock::new();

pub fn init(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let _ = LOG.set(Log { dir: dir.to_path_buf(), file: Mutex::new(open(dir)) });
    std::panic::set_hook(Box::new(|info| {
        let place = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown".into());
        let text = scrub(&format!("panic at {place}: {msg}\n{}", std::backtrace::Backtrace::force_capture()));
        write("PANIC", &text);
        if let Some(l) = LOG.get() {
            let report = format!(
                "Druto {} on {} {}\n{}\n{text}",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS,
                std::env::consts::ARCH,
                chrono::Local::now().to_rfc3339()
            );
            let _ = std::fs::write(l.dir.join("last-crash.txt"), report);
        }
    }));
}

fn open(dir: &Path) -> Option<File> {
    let path = dir.join("druto.log");
    if std::fs::metadata(&path).map(|m| m.len() > MAX).unwrap_or(false) {
        let _ = std::fs::rename(&path, dir.join("druto.old.log"));
    }
    OpenOptions::new().create(true).append(true).open(path).ok()
}

pub fn write(level: &str, msg: &str) {
    let Some(l) = LOG.get() else { return };
    let line = format!("{} {level:<5} {}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"), scrub(msg));
    let mut f = l.file.lock();
    if let Some(file) = f.as_mut() {
        let _ = file.write_all(line.as_bytes());
        if file.metadata().map(|m| m.len() > MAX).unwrap_or(false) {
            *f = None;
            *f = open(&l.dir);
        }
    }
}

pub fn dir() -> Option<PathBuf> {
    LOG.get().map(|l| l.dir.clone())
}

/// The report a panic left behind last time, taken once.
pub fn take_crash() -> Option<String> {
    let p = LOG.get()?.dir.join("last-crash.txt");
    let text = std::fs::read_to_string(&p).ok()?;
    let _ = std::fs::remove_file(&p);
    Some(text)
}

/// The site a link points to, without the path and query (which can hold tokens).
pub fn site(url: &str) -> String {
    crate::model::host_of(url).unwrap_or_else(|| if url.starts_with("magnet:") { "magnet".into() } else { "local file".into() })
}

/// Every link in a message cut down to its site, so error texts that quote a link
/// (with its tokens) never reach the log or a crash report.
pub fn scrub(msg: &str) -> String {
    const STARTS: [&str; 4] = ["https://", "http://", "ftp://", "magnet:"];
    // ASCII lower-casing keeps every byte offset, so positions found here fit `msg`.
    let lower = msg.to_ascii_lowercase();
    let mut out = String::with_capacity(msg.len());
    let mut at = 0;
    while let Some(i) = STARTS.iter().filter_map(|p| lower[at..].find(p)).min().map(|i| at + i) {
        let mut end = msg[i..].find(|c: char| c.is_whitespace() || "\"'<>`".contains(c)).map_or(msg.len(), |e| i + e);
        // Punctuation right after a link belongs to the sentence.
        while end > i && msg[..end].ends_with(['.', ',', ':', ';', ')', ']']) {
            end -= 1;
        }
        out.push_str(&msg[at..i]);
        let link = &msg[i..end];
        out.push_str(&crate::model::host_of(link).unwrap_or_else(|| "magnet".into()));
        at = end;
    }
    out.push_str(&msg[at..]);
    out
}

#[macro_export]
macro_rules! log_info {
    ($($t:tt)*) => { $crate::logx::write("INFO", &format!($($t)*)) };
}

#[macro_export]
macro_rules! log_warn {
    ($($t:tt)*) => { $crate::logx::write("WARN", &format!($($t)*)) };
}

#[cfg(test)]
mod tests {
    use super::scrub;

    #[test]
    fn logs_keep_sites_not_links() {
        assert_eq!(scrub("Could not read https://cdn.example.com/f.iso?token=abc: refused"), "Could not read cdn.example.com: refused");
        assert_eq!(scrub("from (HTTP://Files.Site.org/a/b), ok."), "from (files.site.org), ok.");
        assert_eq!(scrub("magnet:?xt=urn:btih:abc&dn=x failed"), "magnet failed");
        assert_eq!(scrub("ক্যাশ https://a.com/ক?x=১ শেষ"), "ক্যাশ a.com শেষ");
        assert_eq!(scrub("no links here"), "no links here");
    }
}
