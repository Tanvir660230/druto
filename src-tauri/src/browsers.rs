//! The browser side of Druto: which browsers have the extension (Druto sees
//! each one when its extension talks to the bridge), and adding the extension
//! by hand while it is not in the browser stores yet.

use parking_lot::Mutex;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// id, name, program as Windows registers it, the browser's extensions page.
const BROWSERS: [(&str, &str, &str, &str); 3] = [
    ("edge", "Edge", "msedge.exe", "edge://extensions/"),
    ("chrome", "Chrome", "chrome.exe", "chrome://extensions/"),
    ("firefox", "Firefox", "firefox.exe", ""),
];

/// The extension, built into the app so it can be added without downloading
/// anything. extension/config.js in the repository is the "full" build's.
const FILES: &[(&str, &[u8])] = &[
    ("manifest.json", include_bytes!("../../extension/manifest.json")),
    ("config.js", include_bytes!("../../extension/config.js")),
    ("background.js", include_bytes!("../../extension/background.js")),
    ("content.js", include_bytes!("../../extension/content.js")),
    ("content.css", include_bytes!("../../extension/content.css")),
    ("popup.html", include_bytes!("../../extension/popup.html")),
    ("popup.js", include_bytes!("../../extension/popup.js")),
    ("popup.css", include_bytes!("../../extension/popup.css")),
    ("icons/icon-16.png", include_bytes!("../../extension/icons/icon-16.png")),
    ("icons/icon-32.png", include_bytes!("../../extension/icons/icon-32.png")),
    ("icons/icon-48.png", include_bytes!("../../extension/icons/icon-48.png")),
    ("icons/icon-128.png", include_bytes!("../../extension/icons/icon-128.png")),
    ("_locales/en/messages.json", include_bytes!("../../extension/_locales/en/messages.json")),
    ("_locales/bn/messages.json", include_bytes!("../../extension/_locales/bn/messages.json")),
];

/// Which browser a request from the extension came from, by its User-Agent.
/// Brave and Vivaldi introduce themselves as Chrome, so they count as Chrome.
pub fn from_user_agent(ua: &str) -> &'static str {
    if ua.contains("Firefox/") {
        "firefox"
    } else if ua.contains("Edg/") {
        "edge"
    } else if ua.contains("OPR/") {
        "opera"
    } else {
        "chrome"
    }
}

/// When each browser's extension last talked to Druto (Unix ms), kept on disk.
pub struct Seen {
    path: PathBuf,
    map: Mutex<BTreeMap<String, i64>>,
    saved_at: Mutex<i64>,
}

impl Seen {
    pub fn load(path: PathBuf) -> Self {
        let map = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { path, map: Mutex::new(map), saved_at: Mutex::new(0) }
    }

    /// Notes a browser. True when it is the first time Druto sees it.
    pub fn record(&self, browser: &str, now: i64) -> bool {
        let mut map = self.map.lock();
        let first = map.insert(browser.to_string(), now).is_none();
        let mut saved = self.saved_at.lock();
        // "Last seen" needs no more than one write every few minutes.
        if first || now - *saved > 10 * 60_000 {
            *saved = now;
            if let Ok(b) = serde_json::to_vec(&*map) {
                let _ = std::fs::write(&self.path, b);
            }
        }
        first
    }

    fn get(&self, browser: &str) -> Option<i64> {
        self.map.lock().get(browser).copied()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    id: &'static str,
    name: &'static str,
    installed: bool,
    /// When its extension last talked to Druto; None if never.
    seen: Option<i64>,
    /// Druto can open its extensions page for adding the extension by hand.
    by_hand: bool,
}

pub fn status(seen: &Seen) -> Vec<Row> {
    BROWSERS
        .iter()
        .map(|&(id, name, exe, page)| Row { id, name, installed: exe_path(exe).is_some(), seen: seen.get(id), by_hand: !page.is_empty() })
        .collect()
}

/// Where Windows says a browser's program is (App Paths, for this user or the whole PC).
fn exe_path(exe: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let key = format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
        let p = PathBuf::from(crate::winutil::reg::get_any(&key, None)?.trim().trim_matches('"'));
        p.is_file().then_some(p)
    }
    #[cfg(not(windows))]
    {
        let _ = exe;
        None
    }
}

/// Writes the built-in extension to `dir`, changing only files that differ.
pub fn write_extension(dir: &Path) -> std::io::Result<()> {
    for (rel, bytes) in FILES {
        let p = dir.join(rel);
        if std::fs::read(&p).is_ok_and(|old| old == *bytes) {
            continue;
        }
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&p, bytes)?;
    }
    Ok(())
}

/// Opens the browser on its extensions page, ready for "Load unpacked".
pub fn open_extensions_page(id: &str) -> Result<(), String> {
    let &(_, name, exe, page) = BROWSERS.iter().find(|b| b.0 == id).ok_or("Unknown browser")?;
    if page.is_empty() {
        return Err(format!("{name} will get Druto from its add-ons store"));
    }
    let exe = exe_path(exe).ok_or(format!("{name} was not found on this PC"))?;
    std::process::Command::new(exe).arg(page).spawn().map(|_| ()).map_err(|e| format!("Could not open {name}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_extension_has_every_file() {
        fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(base, &p, out);
                } else {
                    out.push(p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"));
                }
            }
        }
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../extension");
        let mut on_disk = Vec::new();
        walk(&base, &base, &mut on_disk);
        on_disk.sort();
        let mut built_in: Vec<String> = FILES.iter().map(|f| f.0.to_string()).collect();
        built_in.sort();
        assert_eq!(on_disk, built_in, "list every file of extension/ in browsers::FILES");
    }

    #[test]
    fn tells_browsers_apart() {
        let chrome = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";
        assert_eq!(from_user_agent(chrome), "chrome");
        assert_eq!(from_user_agent(&format!("{chrome} Edg/140.0.0.0")), "edge");
        assert_eq!(from_user_agent(&format!("{chrome} OPR/120.0.0.0")), "opera");
        assert_eq!(from_user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:140.0) Gecko/20100101 Firefox/140.0"), "firefox");
    }

    #[test]
    fn writes_and_refreshes_the_extension() {
        let dir = std::env::temp_dir().join(format!("druto-ext-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write_extension(&dir).unwrap();
        assert_eq!(std::fs::read(dir.join("manifest.json")).unwrap(), FILES[0].1);
        std::fs::write(dir.join("popup.js"), b"old").unwrap();
        write_extension(&dir).unwrap();
        assert_ne!(std::fs::read(dir.join("popup.js")).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remembers_browsers() {
        let p = std::env::temp_dir().join(format!("druto-seen-test-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let s = Seen::load(p.clone());
        assert!(s.record("edge", 1000));
        assert!(!s.record("edge", 2000));
        assert_eq!(Seen::load(p.clone()).get("edge"), Some(1000), "saved on first sight");
        assert_eq!(s.get("edge"), Some(2000));
        let _ = std::fs::remove_file(&p);
    }
}
