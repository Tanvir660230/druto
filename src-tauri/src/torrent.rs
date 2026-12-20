//! Torrents (magnet links and .torrent files) through librqbit. Files of a
//! torrent with several files are kept together in a folder named after it.

use crate::model::TorrentFile;
use librqbit::{
    api::TorrentIdOrHash, AddTorrent, AddTorrentOptions, AddTorrentResponse, ListenerOptions, Session, SessionOptions,
    TorrentStatsState,
};
use parking_lot::Mutex;
use std::{
    num::NonZeroU32,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

/// What a torrent holds, known once its details arrive.
#[derive(Clone, Debug)]
pub struct Meta {
    pub info_hash: String,
    pub name: String,
    pub files: Vec<TorrentFile>,
    pub size: u64,
}

#[derive(Default)]
pub struct TJob {
    pub stop: AtomicBool,
    pub progress: AtomicU64,
    pub total: AtomicU64,
    pub speed: AtomicU64,
    pub peers: AtomicU32,
    pub phase: Mutex<Option<String>>,
    pub files_done: Mutex<Vec<u64>>,
    pub meta: Mutex<Option<Meta>>,
    /// The folder the torrent saves into, once chosen (kept for resuming).
    pub out: Mutex<Option<PathBuf>>,
}

impl TJob {
    fn set_phase(&self, p: Option<&str>) {
        *self.phase.lock() = p.map(|s| s.to_string());
    }
}

pub struct Torrents {
    data: PathBuf,
    session: tokio::sync::OnceCell<Arc<Session>>,
    /// Torrent files already fetched for a link (a magnet's details take a while to arrive).
    cache: Mutex<std::collections::HashMap<String, Vec<u8>>>,
}

pub enum End {
    Done(PathBuf),
    Stopped,
}

fn err(e: impl std::fmt::Display) -> String {
    let s = e.to_string();
    if s.is_empty() {
        "The torrent stopped with an error".into()
    } else {
        s
    }
}

impl Torrents {
    pub fn new(data: PathBuf) -> Self {
        Self { data, session: tokio::sync::OnceCell::new(), cache: Mutex::new(Default::default()) }
    }

    pub fn remember(&self, link: &str, bytes: &[u8]) {
        self.cache.lock().insert(link.to_string(), bytes.to_vec());
    }

    pub fn cached(&self, link: &str) -> Option<Vec<u8>> {
        self.cache.lock().get(link).cloned()
    }

    pub fn has_stored(&self, id: &str) -> bool {
        self.store(id).is_file()
    }

    fn store(&self, id: &str) -> PathBuf {
        self.data.join("torrents").join(format!("{id}.torrent"))
    }

    pub async fn session(&self, default_dir: &Path, limit_bps: u64) -> Result<Arc<Session>, String> {
        let data = self.data.clone();
        let dir = default_dir.to_path_buf();
        self.session
            .get_or_try_init(|| async move {
                let state = data.join("torrent-session");
                let _ = std::fs::create_dir_all(&state);
                let mut dht = librqbit::DhtSessionConfig::default();
                if let Some(p) = dht.persistence.as_mut() {
                    p.config_filename = Some(state.join("dht.json"));
                }
                // No session persistence: Druto's own list is the only record, so no torrent
                // can keep running in the background after it was removed here.
                let opts = SessionOptions {
                    dht: Some(dht),
                    listen: Some(ListenerOptions { enable_upnp_port_forwarding: true, ..Default::default() }),
                    client_name_and_version: Some(format!("Druto {}", env!("CARGO_PKG_VERSION"))),
                    ratelimits: librqbit::limits::LimitsConfig { download_bps: bps(limit_bps), upload_bps: None },
                    ..Default::default()
                };
                Session::new_with_opts(dir, opts).await.map_err(|e| format!("Could not start torrents: {e:#}"))
            })
            .await
            .cloned()
    }

    pub fn set_limit(&self, limit_bps: u64) {
        if let Some(s) = self.session.get() {
            s.ratelimits.set_download_bps(bps(limit_bps));
        }
    }

    /// Reads a torrent's details without downloading it: from the .torrent file,
    /// or for a magnet link from other people sharing it.
    pub async fn inspect(&self, session: &Arc<Session>, bytes_or_magnet: Source) -> Result<(Meta, Vec<u8>), String> {
        let magnet = match bytes_or_magnet {
            Source::Bytes(b) => return Ok((meta_from_bytes(&b)?, b)),
            Source::Magnet(m) => m,
        };
        if let Some(b) = self.cached(&magnet) {
            return Ok((meta_from_bytes(&b)?, b));
        }
        let r = session
            .add_torrent(AddTorrent::from_url(magnet.clone()), Some(AddTorrentOptions { list_only: true, ..Default::default() }))
            .await
            .map_err(|e| format!("Could not read the torrent: {e:#}"))?;
        let AddTorrentResponse::ListOnly(l) = r else { return Err("This torrent is already downloading".into()) };
        let bytes = l.torrent_bytes.to_vec();
        self.remember(&magnet, &bytes);
        Ok((meta_of(l.info_hash.as_string(), &l.info), bytes))
    }

    /// Downloads a torrent into `dir` (in a folder of its own when it holds several files).
    #[allow(clippy::too_many_arguments)]
    pub async fn run(
        &self,
        job: &TJob,
        session: &Arc<Session>,
        id: &str,
        src: Source,
        dir: &Path,
        saved_out: Option<&Path>,
        only_files: &[usize],
        seed: bool,
    ) -> Result<End, String> {
        // The .torrent is kept, so resuming never waits for other people again.
        let stored = self.store(id);
        let bytes = match std::fs::read(&stored) {
            Ok(b) => b,
            Err(_) => {
                job.set_phase(Some(if matches!(src, Source::Magnet(_)) { "Getting the torrent's details from other people" } else { "Reading the torrent" }));
                let inspect = self.inspect(session, src);
                let (meta, bytes) = tokio::select! {
                    r = inspect => r?,
                    _ = wait_stop(job) => return Ok(End::Stopped),
                };
                let _ = std::fs::create_dir_all(stored.parent().unwrap_or(Path::new(".")));
                let _ = std::fs::write(&stored, &bytes);
                *job.meta.lock() = Some(meta);
                bytes
            }
        };
        let meta = meta_from_bytes(&bytes)?;
        let real_files = meta.files.iter().filter(|f| !f.name.is_empty()).count();
        let out = match saved_out {
            Some(o) => o.to_path_buf(),
            None => fresh_out(dir, &meta),
        };
        *job.out.lock() = Some(out.clone());
        let target = if real_files > 1 {
            out.clone()
        } else {
            out.join(meta.files.iter().find(|f| !f.name.is_empty()).map(|f| f.name.clone()).unwrap_or_default())
        };
        *job.meta.lock() = Some(meta.clone());
        job.total.store(meta.size, Ordering::Relaxed);

        let hash = librqbit::dht::Id20::from_str(&meta.info_hash).map_err(err)?;
        let wanted: Option<Vec<usize>> = (!only_files.is_empty()).then(|| only_files.to_vec());
        let handle = match session.get(TorrentIdOrHash::Hash(hash)) {
            Some(h) => h,
            None => {
                job.set_phase(Some("Checking what is already on disk"));
                let opts = AddTorrentOptions {
                    output_folder: Some(out.to_string_lossy().to_string()),
                    overwrite: true,
                    only_files: wanted.clone(),
                    ..Default::default()
                };
                session
                    .add_torrent(AddTorrent::from_bytes(bytes), Some(opts))
                    .await
                    .map_err(|e| format!("Could not start the torrent: {e:#}"))?
                    .into_handle()
                    .ok_or("Could not start the torrent")?
            }
        };
        if let Some(w) = &wanted {
            if handle.only_files().as_ref() != Some(w) {
                let set = w.iter().copied().collect();
                let _ = session.update_only_files(&handle, &set).await;
            }
        }
        if matches!(handle.stats().state, TorrentStatsState::Paused) {
            session.unpause(&handle).await.map_err(|e| format!("Could not resume the torrent: {e:#}"))?;
        }

        loop {
            if job.stop.load(Ordering::SeqCst) {
                let _ = session.pause(&handle).await;
                return Ok(End::Stopped);
            }
            let s = handle.stats();
            job.progress.store(s.progress_bytes, Ordering::Relaxed);
            if s.total_bytes > 0 {
                job.total.store(s.total_bytes, Ordering::Relaxed);
            }
            *job.files_done.lock() = s.file_progress.clone();
            match s.state {
                TorrentStatsState::Initializing { .. } => job.set_phase(Some("Checking what is already on disk")),
                TorrentStatsState::Error => return Err(s.error.unwrap_or_else(|| "The torrent stopped with an error".into())),
                TorrentStatsState::Paused if !s.finished => {
                    // Something paused it outside Druto: carry on.
                    let _ = session.unpause(&handle).await;
                }
                _ => {
                    if let Some(live) = &s.live {
                        job.speed.store((live.download_speed.mbps * 1024.0 * 1024.0) as u64, Ordering::Relaxed);
                        let peers = live.snapshot.peer_stats.live;
                        job.peers.store(peers, Ordering::Relaxed);
                        job.set_phase(if peers == 0 { Some("Looking for people sharing this torrent") } else { None });
                    }
                }
            }
            if s.finished {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        if !seed {
            // Stop sharing and forget it; the files stay.
            let _ = session.delete(TorrentIdOrHash::Hash(hash), false).await;
        }
        Ok(End::Done(target))
    }

    /// Stops a torrent and forgets it, optionally deleting what it downloaded.
    pub async fn forget(&self, id: &str, info_hash: Option<&str>, delete_files: bool) {
        let _ = std::fs::remove_file(self.store(id));
        let (Some(s), Some(h)) = (self.session.get(), info_hash) else { return };
        if let Ok(hash) = librqbit::dht::Id20::from_str(h) {
            let _ = s.delete(TorrentIdOrHash::Hash(hash), delete_files).await;
        }
    }

    pub async fn set_files(&self, info_hash: &str, files: &[usize]) -> Result<(), String> {
        let Some(s) = self.session.get() else { return Ok(()) };
        let hash = librqbit::dht::Id20::from_str(info_hash).map_err(err)?;
        let Some(h) = s.get(TorrentIdOrHash::Hash(hash)) else { return Ok(()) };
        let set = files.iter().copied().collect();
        s.update_only_files(&h, &set).await.map_err(|e| format!("{e:#}"))
    }
}

#[derive(Clone)]
pub enum Source {
    Magnet(String),
    Bytes(Vec<u8>),
}

/// Reads a .torrent file's details on the spot, without asking anyone.
pub fn meta_from_bytes(bytes: &[u8]) -> Result<Meta, String> {
    let t = librqbit::torrent_from_bytes(bytes).map_err(|e| format!("This is not a valid .torrent file ({e})"))?;
    let info = t.info.data.validate().map_err(|e| format!("This .torrent file is damaged ({e})"))?;
    Ok(meta_of(t.info_hash.as_string(), &info))
}

fn meta_of<B: AsRef<[u8]>>(info_hash: String, info: &librqbit::ValidatedTorrentMetaV1Info<B>) -> Meta {
    let files: Vec<TorrentFile> = info
        .iter_file_details()
        .map(|fd| {
            let pad = fd.attrs().padding;
            TorrentFile {
                // Padding files only align pieces: never shown, never chosen.
                name: if pad { String::new() } else { fd.filename.to_pathbuf().to_string_lossy().to_string() },
                size: fd.len,
                done: 0,
                selected: !pad,
            }
        })
        .collect();
    let name = info.name().map(|n| n.to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| {
        files.iter().find(|f| !f.name.is_empty()).map(|f| f.name.clone()).unwrap_or_else(|| "Torrent".into())
    });
    let size = files.iter().filter(|f| !f.name.is_empty()).map(|f| f.size).sum();
    Meta { info_hash, name, files, size }
}

/// The folder a new torrent saves into: its own folder when it has several
/// files, else `dir` itself. When any of its files' names is already taken there,
/// it gets a fresh folder instead, so a file the user already has is never
/// checked against the torrent and overwritten.
pub fn fresh_out(dir: &Path, meta: &Meta) -> PathBuf {
    let names: Vec<&str> = meta.files.iter().filter(|f| !f.name.is_empty()).map(|f| f.name.as_str()).collect();
    let folder = crate::engine::sanitize(&meta.name);
    // One file: its folder is named without the file's extension ("debian-12/debian-12.iso").
    let folder = if names.len() <= 1 { crate::engine::split_ext(&folder).0 } else { folder };
    let folder = if folder.is_empty() { "Torrent".to_string() } else { folder };
    let free = |out: &Path| names.iter().all(|n| !out.join(n).exists());
    if names.len() <= 1 && free(dir) {
        return dir.to_path_buf();
    }
    (0..10_000)
        .map(|i| crate::winutil::numbered(dir, &folder, i))
        .find(|o| if names.len() > 1 { !o.exists() } else { !o.is_file() && free(o) })
        .unwrap_or_else(|| dir.join(folder))
}

/// Deletes the files a torrent downloaded into `out` (only its own files, never
/// anything else the user put there), then the folders it left empty.
pub fn delete_files(out: &Path, files: &[TorrentFile], whole_folder_is_ours: bool) {
    for f in files.iter().filter(|f| !f.name.is_empty()) {
        let p = out.join(&f.name);
        let _ = std::fs::remove_file(&p);
        // Empty sub-folders of the torrent.
        let mut d = p.parent().map(|x| x.to_path_buf());
        while let Some(dir) = d {
            if !dir.starts_with(out) || dir == out || std::fs::remove_dir(&dir).is_err() {
                break;
            }
            d = dir.parent().map(|x| x.to_path_buf());
        }
    }
    if whole_folder_is_ours {
        let _ = std::fs::remove_dir(out);
    }
}

fn bps(limit: u64) -> Option<NonZeroU32> {
    NonZeroU32::new(limit.min(u32::MAX as u64) as u32)
}

async fn wait_stop(job: &TJob) {
    while !job.stop.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    async fn watch(job: &TJob, until: u64, max: Duration) {
        let t0 = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let p = job.progress.load(Ordering::Relaxed);
            println!(
                "{:>5.1}s  {:>7.1} MB  {:>6.2} MB/s  peers {:>3}  {:?}",
                t0.elapsed().as_secs_f64(),
                p as f64 / 1048576.0,
                job.speed.load(Ordering::Relaxed) as f64 / 1048576.0,
                job.peers.load(Ordering::Relaxed),
                job.phase.lock().clone()
            );
            if p >= until || t0.elapsed() > max {
                job.stop.store(true, Ordering::SeqCst);
                return;
            }
        }
    }

    /// Real network: DRUTO_TORRENT=<url of a .torrent> cargo test real_torrent -- --ignored --nocapture
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore]
    async fn real_torrent() {
        let url = std::env::var("DRUTO_TORRENT").expect("set DRUTO_TORRENT");
        let base = std::env::temp_dir().join("druto-torrent-test");
        let _ = std::fs::remove_dir_all(&base);
        let out = base.join("out");
        let t = Torrents::new(base.join("data"));
        let session = t.session(&out, 0).await.unwrap();
        let bytes = reqwest::get(&url).await.unwrap().bytes().await.unwrap().to_vec();
        let meta = meta_from_bytes(&bytes).unwrap();
        println!("{} — {:.0} MB, {} file(s)", meta.name, meta.size as f64 / 1048576.0, meta.files.len());

        // A bare magnet link: the details have to come from other people.
        let t0 = Instant::now();
        let magnet = format!("magnet:?xt=urn:btih:{}", meta.info_hash);
        let (m2, _) = tokio::time::timeout(Duration::from_secs(120), t.inspect(&session, Source::Magnet(magnet)))
            .await
            .expect("magnet details timed out")
            .unwrap();
        assert_eq!(m2.info_hash, meta.info_hash);
        assert_eq!(m2.size, meta.size);
        println!("magnet details arrived in {:.1}s", t0.elapsed().as_secs_f64());

        // Download a part, pause.
        let job = TJob::default();
        let (r, _) = tokio::join!(
            t.run(&job, &session, "test", Source::Bytes(bytes.clone()), &out, None, &[], false),
            watch(&job, 60 * 1048576, Duration::from_secs(150))
        );
        assert!(matches!(r.unwrap(), End::Stopped));
        let first = job.progress.load(Ordering::Relaxed);
        assert!(first > 0, "nothing downloaded");
        println!("paused at {:.1} MB", first as f64 / 1048576.0);

        // Resume: it must carry on from there, not start over.
        let job2 = TJob::default();
        let (r, _) = tokio::join!(
            t.run(&job2, &session, "test", Source::Bytes(bytes.clone()), &out, None, &[], false),
            watch(&job2, first + 20 * 1048576, Duration::from_secs(90))
        );
        assert!(matches!(r.unwrap(), End::Stopped));
        let second = job2.progress.load(Ordering::Relaxed);
        println!("resumed to {:.1} MB", second as f64 / 1048576.0);
        assert!(second >= first);

        t.forget("test", Some(&meta.info_hash), true).await;
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod folder_tests {
    use super::*;

    fn meta(name: &str, files: &[&str]) -> Meta {
        Meta {
            info_hash: String::new(),
            name: name.into(),
            files: files.iter().map(|f| TorrentFile { name: f.to_string(), size: 1, done: 0, selected: true }).collect(),
            size: files.len() as u64,
        }
    }

    /// A user's own file with the same name as the torrent's is never touched.
    #[test]
    fn never_reuses_a_users_file() {
        let dir = std::env::temp_dir().join(format!("druto-tout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Album")).unwrap();
        std::fs::write(dir.join("x.iso"), "mine").unwrap();
        assert_eq!(fresh_out(&dir, &meta("y.iso", &["y.iso"])), dir, "free name: saved straight into the folder");
        assert_eq!(fresh_out(&dir, &meta("x.iso", &["x.iso"])), dir.join("x"), "taken name: a folder of its own");
        assert_eq!(fresh_out(&dir, &meta("Album", &["a.mp3", "b.mp3"])), dir.join("Album (1)"));
        // Deleting a torrent's files leaves everything else alone.
        let out = dir.join("Album (1)");
        std::fs::create_dir_all(out.join("cd1")).unwrap();
        std::fs::write(out.join("cd1").join("a.mp3"), "t").unwrap();
        std::fs::write(out.join("b.mp3"), "t").unwrap();
        std::fs::write(dir.join("Album").join("keep.txt"), "mine").unwrap();
        let files = meta("Album", &["cd1/a.mp3", "b.mp3"]).files;
        delete_files(&out, &files, true);
        assert!(!out.exists(), "the torrent's folder is gone");
        assert!(dir.join("Album").join("keep.txt").exists());
        assert!(dir.join("x.iso").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
