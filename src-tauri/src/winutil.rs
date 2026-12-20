//! Small wrappers over the Windows API: per-user registry values, job objects
//! (so helper programs never outlive the download that started them), the
//! clipboard, hidden folders, renames that never overwrite, and DPAPI.

use std::{
    io,
    path::{Path, PathBuf},
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/* ---------------- registry (writes go to the current user only) ---------------- */

#[cfg(windows)]
pub mod reg {
    use super::wide;
    use windows_sys::Win32::{
        Foundation::ERROR_SUCCESS,
        System::Registry::{
            RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ,
            RRF_RT_REG_SZ,
        },
    };

    /// Writes a text value under HKEY_CURRENT_USER. `name` None is the key's default value.
    pub fn set(key: &str, name: Option<&str>, value: &str) -> Result<(), String> {
        let k = wide(key);
        let n = name.map(wide);
        let v = wide(value);
        let r = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                k.as_ptr(),
                n.as_ref().map_or(std::ptr::null(), |n| n.as_ptr()),
                REG_SZ,
                v.as_ptr().cast(),
                (v.len() * 2) as u32,
            )
        };
        if r == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("Windows did not let Druto change its settings (error {r})"))
        }
    }

    pub fn get(key: &str, name: Option<&str>) -> Option<String> {
        get_in(HKEY_CURRENT_USER, key, name)
    }

    /// Reads a text value for this user, else for the whole PC (programs installed for everyone).
    pub fn get_any(key: &str, name: Option<&str>) -> Option<String> {
        get_in(HKEY_CURRENT_USER, key, name).or_else(|| get_in(HKEY_LOCAL_MACHINE, key, name))
    }

    fn get_in(root: HKEY, key: &str, name: Option<&str>) -> Option<String> {
        let k = wide(key);
        let n = name.map(wide);
        let mut buf = vec![0u16; 2048];
        let mut len = (buf.len() * 2) as u32;
        let r = unsafe {
            RegGetValueW(
                root,
                k.as_ptr(),
                n.as_ref().map_or(std::ptr::null(), |n| n.as_ptr()),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut len,
            )
        };
        if r != ERROR_SUCCESS {
            return None;
        }
        let chars = (len as usize / 2).saturating_sub(1);
        Some(String::from_utf16_lossy(&buf[..chars.min(buf.len())]))
    }

    pub fn delete_value(key: &str, name: &str) {
        let (k, n) = (wide(key), wide(name));
        unsafe {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), n.as_ptr());
        }
    }

    /// Deletes a key under HKEY_CURRENT_USER with everything in it.
    pub fn delete_tree(key: &str) {
        let k = wide(key);
        unsafe {
            RegDeleteTreeW(HKEY_CURRENT_USER, k.as_ptr());
        }
    }
}

/* ---------------- start with Windows ---------------- */

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "Druto";

#[cfg(windows)]
pub fn set_autostart(on: bool) -> Result<(), String> {
    if on {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        reg::set(RUN_KEY, Some(RUN_NAME), &format!("\"{}\" --minimized", exe.display()))
    } else {
        reg::delete_value(RUN_KEY, RUN_NAME);
        Ok(())
    }
}

#[cfg(windows)]
pub fn autostart_on() -> bool {
    let Some(v) = reg::get(RUN_KEY, Some(RUN_NAME)) else { return false };
    std::env::current_exe().map(|e| v.contains(&e.display().to_string())).unwrap_or(false)
}

#[cfg(not(windows))]
pub fn set_autostart(_on: bool) -> Result<(), String> {
    Err("Starting with the system is only available on Windows".into())
}

#[cfg(not(windows))]
pub fn autostart_on() -> bool {
    false
}

/* ---------------- job objects ---------------- */

/// A Windows job object: every process put in it, and everything those
/// processes start, ends when the job is closed or killed. yt-dlp starts ffmpeg,
/// so killing yt-dlp alone would leave ffmpeg running.
pub struct ProcJob {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

// The handle is only used through thread-safe kernel calls.
unsafe impl Send for ProcJob {}
unsafe impl Sync for ProcJob {}

#[cfg(windows)]
impl ProcJob {
    pub fn new() -> Option<Self> {
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            Some(Self { handle })
        }
    }

    /// Puts a started child process in the job.
    pub fn add(&self, child: &tokio::process::Child) {
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        if let Some(h) = child.raw_handle() {
            unsafe {
                AssignProcessToJobObject(self.handle, h as _);
            }
        }
    }

    /// Ends every process in the job at once.
    pub fn kill(&self) {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        unsafe {
            TerminateJobObject(self.handle, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for ProcJob {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

#[cfg(not(windows))]
impl ProcJob {
    pub fn new() -> Option<Self> {
        None
    }
    pub fn add(&self, _child: &tokio::process::Child) {}
    pub fn kill(&self) {}
}

/* ---------------- clipboard ---------------- */

/// Changes every time anything is copied, so the clipboard is read only when it changed.
#[cfg(windows)]
pub fn clipboard_seq() -> u32 {
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

#[cfg(windows)]
pub fn clipboard_text() -> Option<String> {
    use windows_sys::Win32::System::{
        DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard},
        Memory::{GlobalLock, GlobalUnlock},
    };
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 || OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let mut out = None;
        let h = GetClipboardData(CF_UNICODETEXT);
        if !h.is_null() {
            let p = GlobalLock(h) as *const u16;
            if !p.is_null() {
                let mut n = 0usize;
                // Links are short; anything longer is not a link to offer.
                while n < 8192 && *p.add(n) != 0 {
                    n += 1;
                }
                if n < 8192 {
                    out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)));
                }
                GlobalUnlock(h);
            }
        }
        CloseClipboard();
        out
    }
}

#[cfg(not(windows))]
pub fn clipboard_seq() -> u32 {
    0
}

#[cfg(not(windows))]
pub fn clipboard_text() -> Option<String> {
    None
}

/* ---------------- files ---------------- */

/// Hides a working folder from Explorer (best effort).
pub fn hide(p: &Path) {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
        SetFileAttributesW(wide_path(p).as_ptr(), FILE_ATTRIBUTE_HIDDEN);
    }
    #[cfg(not(windows))]
    let _ = p;
}

/// Renames `from` to `to` only when `to` does not exist yet; never replaces a file.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
        // No MOVEFILE_REPLACE_EXISTING: Windows refuses when the target exists.
        // MOVEFILE_COPY_ALLOWED (2) lets it move across drives too.
        let ok = unsafe { MoveFileExW(wide_path(from).as_ptr(), wide_path(to).as_ptr(), 2) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        if to.exists() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        std::fs::rename(from, to)
    }
}

/// A name in `dir` like "name (1).ext" that no file or folder uses yet.
pub fn numbered(dir: &Path, name: &str, i: u32) -> PathBuf {
    if i == 0 {
        return dir.join(name);
    }
    let (stem, ext) = crate::engine::split_ext(name);
    dir.join(format!("{stem} ({i}){ext}"))
}

/// Moves a finished file or folder into `dir` under `name`, or "name (1)", "name (2)"…
/// when that name is taken. Returns where it ended up.
pub fn move_unique(from: &Path, dir: &Path, name: &str) -> io::Result<PathBuf> {
    for i in 0..10_000 {
        let to = numbered(dir, name, i);
        if to.exists() {
            continue;
        }
        match rename_new(from, &to) {
            Ok(()) => return Ok(to),
            // Someone took the name a moment ago: try the next one.
            Err(e) if to.exists() || e.kind() == io::ErrorKind::AlreadyExists || e.raw_os_error() == Some(183) || e.raw_os_error() == Some(80) => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("no free file name"))
}

/* ---------------- DPAPI ---------------- */

/// Encrypts text so only this Windows user on this PC can read it back.
#[cfg(windows)]
pub fn protect(plain: &str) -> Option<Vec<u8>> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{CryptProtectData, CRYPT_INTEGER_BLOB},
    };
    let input = CRYPT_INTEGER_BLOB { cbData: plain.len() as u32, pbData: plain.as_ptr().cast_mut() };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    let desc = wide("Druto");
    unsafe {
        // 1 = CRYPTPROTECT_UI_FORBIDDEN
        if CryptProtectData(&input, desc.as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), 1, &mut out) == 0 {
            return None;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Some(v)
    }
}

#[cfg(windows)]
pub fn unprotect(data: &[u8]) -> Option<String> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB},
    };
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    unsafe {
        if CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), 1, &mut out) == 0 {
            return None;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        String::from_utf8(v).ok()
    }
}

#[cfg(not(windows))]
pub fn protect(plain: &str) -> Option<Vec<u8>> {
    Some(plain.as_bytes().to_vec())
}

#[cfg(not(windows))]
pub fn unprotect(data: &[u8]) -> Option<String> {
    String::from_utf8(data.to_vec()).ok()
}

/// Serde helper: cookies are stored encrypted (DPAPI) and read back in plain
/// text. Older files with plain cookies still load.
pub mod secret {
    use serde::{Deserialize, Deserializer, Serializer};

    const TAG: &str = "dpapi:";

    pub fn serialize<S: Serializer>(v: &Option<String>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(plain) if !plain.is_empty() => match super::protect(plain) {
                Some(enc) => s.serialize_some(&format!("{TAG}{}", hex::encode(enc))),
                // Never write cookies in plain text: drop them instead (the download may ask for a fresh link).
                None => s.serialize_none(),
            },
            _ => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
        let raw: Option<String> = Option::deserialize(d)?;
        Ok(raw.and_then(|r| match r.strip_prefix(TAG) {
            Some(h) => hex::decode(h).ok().and_then(|b| super::unprotect(&b)),
            None => Some(r),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_round_trip() {
        let enc = protect("session=abc; other=1").unwrap();
        assert!(!String::from_utf8_lossy(&enc).contains("session=abc"));
        assert_eq!(unprotect(&enc).as_deref(), Some("session=abc; other=1"));
    }

    #[test]
    fn cookies_never_saved_in_plain_text() {
        #[derive(serde::Serialize, serde::Deserialize)]
        struct T {
            #[serde(with = "secret", default)]
            c: Option<String>,
        }
        let json = serde_json::to_string(&T { c: Some("sid=secret123".into()) }).unwrap();
        assert!(!json.contains("secret123"), "{json}");
        let back: T = serde_json::from_str(&json).unwrap();
        assert_eq!(back.c.as_deref(), Some("sid=secret123"));
        let old: T = serde_json::from_str(r#"{"c":"plain=1"}"#).unwrap();
        assert_eq!(old.c.as_deref(), Some("plain=1"));
    }

    #[test]
    fn moves_never_overwrite() {
        let dir = std::env::temp_dir().join(format!("druto-mv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "first").unwrap();
        let src = dir.join("incoming.tmp");
        std::fs::write(&src, "second").unwrap();
        let to = move_unique(&src, &dir, "a.txt").unwrap();
        assert_eq!(to.file_name().unwrap(), "a (1).txt");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "first");
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "second");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
