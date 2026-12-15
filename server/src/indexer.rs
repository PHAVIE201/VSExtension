//! Background indexing: cache load, full scan, incremental updates
//! (debounced), bounded parallel parsing and throttled cache writes.
//!
//! The indexer thread blocks on its command channel when there is nothing to
//! do: no polling, 0% CPU when idle.

use std::collections::HashSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use lsp_server::{Message, Notification, RequestId, Response};

use crate::cache;
use crate::config::Config;
use crate::extract::{self, ExtractOptions, Parsers};
use crate::index::{Index, NewFile};
use crate::lexer::KeywordSet;
use crate::scan::{mtime_of, FileFilter, Found, GitignoreCache, Root};
use crate::symbols::Bloom;
use crate::uri::{is_within_native, path_key};

pub const DEBOUNCE: Duration = Duration::from_millis(300);
pub const SAVE_INTERVAL: Duration = Duration::from_secs(30);

pub enum Cmd {
    Start,
    Changed(Vec<PathBuf>),
    Rebuild,
    ClearCache(RequestId),
    SetRoots(Vec<Root>),
    Shutdown,
}

#[derive(Debug, Default, Clone)]
pub struct StatusInfo {
    pub indexing: bool,
    pub done: usize,
    pub total: usize,
    pub last_index_ms: u128,
    pub last_index_files: usize,
    pub cache_load_ms: Option<u128>,
    pub cache_bytes: u64,
    pub skipped_large: usize,
    pub failed: usize,
}

pub struct Shared {
    pub index: RwLock<Index>,
    /// Set to stop the current scan (rebuild / shutdown).
    pub abort: AtomicBool,
    /// Set once on shutdown and never cleared: no new scan may start.
    pub stopping: AtomicBool,
    pub cfg: Config,
    pub opts: ExtractOptions,
    pub filter: RwLock<FileFilter>,
    pub status: Mutex<StatusInfo>,
}

impl Shared {
    pub fn new(cfg: Config, roots: Vec<Root>) -> Shared {
        let opts = ExtractOptions {
            keywords: KeywordSet::new(&cfg.extra_keywords, true),
            cpp_parser: cfg.cpp_parser,
            def_macros: cfg
                .definition_macros
                .iter()
                .map(|m| m.as_bytes().into())
                .collect(),
            macro_heuristic: cfg.macro_heuristic,
        };
        Shared {
            index: RwLock::new(Index::new()),
            abort: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            filter: RwLock::new(FileFilter::new(&cfg, roots)),
            opts,
            cfg,
            status: Mutex::new(StatusInfo::default()),
        }
    }

    /// Poison-tolerant lock helpers: a panic elsewhere must not take the
    /// whole server down.
    pub fn read(&self) -> RwLockReadGuard<'_, Index> {
        self.index.read().unwrap_or_else(|p| p.into_inner())
    }
    pub fn write(&self) -> RwLockWriteGuard<'_, Index> {
        self.index.write().unwrap_or_else(|p| p.into_inner())
    }
    /// Stop the current scan, and every later one.
    pub fn request_stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.abort.store(true, Ordering::SeqCst);
    }
    /// Clear `abort` before a new scan; false if the server is stopping.
    fn begin_scan(&self) -> bool {
        if self.stopping.load(Ordering::SeqCst) {
            self.abort.store(true, Ordering::SeqCst);
            return false;
        }
        self.abort.store(false, Ordering::SeqCst);
        true
    }
    pub fn filter(&self) -> RwLockReadGuard<'_, FileFilter> {
        self.filter.read().unwrap_or_else(|p| p.into_inner())
    }
    pub fn status(&self) -> StatusInfo {
        self.status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
    fn set_status(&self, f: impl FnOnce(&mut StatusInfo)) {
        f(&mut self.status.lock().unwrap_or_else(|p| p.into_inner()));
    }
}

/// Result of parsing one file on a worker thread.
struct Parsed {
    found: Found,
    symbols: Option<extract::FileSymbols>,
    bloom: Bloom,
}

pub struct Indexer {
    shared: Arc<Shared>,
    rx: Receiver<Cmd>,
    out: Sender<Message>,
    cache_path: Option<PathBuf>,
    saved_gen: u64,
    last_save: Option<Instant>,
    pending: HashSet<PathBuf>,
    deadline: Option<Instant>,
}

impl Indexer {
    pub fn new(shared: Arc<Shared>, rx: Receiver<Cmd>, out: Sender<Message>) -> Indexer {
        let cache_path = shared
            .cfg
            .storage_path
            .as_deref()
            .and_then(|s| validate_storage(Path::new(s), &shared.filter().roots));
        Indexer {
            shared,
            rx,
            out,
            cache_path,
            saved_gen: 0,
            last_save: None,
            pending: HashSet::new(),
            deadline: None,
        }
    }

    pub fn spawn(self) -> std::io::Result<std::thread::JoinHandle<()>> {
        std::thread::Builder::new()
            .name("indexer".into())
            .spawn(move || self.run())
    }

    fn notify(&self, state: &str, done: usize, total: usize) {
        let (files, symbols) = {
            let ix = self.shared.read();
            (ix.file_count(), ix.symbol_count())
        };
        let last_index_ms = self.shared.status().last_index_ms as u64;
        let n = Notification::new(
            "cNavLite/status".into(),
            serde_json::json!({
                "state": state,
                "done": done,
                "total": total,
                "files": files,
                "symbols": symbols,
                "lastIndexMs": last_index_ms,
            }),
        );
        let _ = self.out.send(Message::Notification(n));
    }

    fn dirty(&self) -> bool {
        self.cache_path.is_some() && self.shared.read().generation != self.saved_gen
    }

    fn run(mut self) {
        loop {
            let timeout = if let Some(d) = self.deadline {
                Some(d.saturating_duration_since(Instant::now()))
            } else if self.dirty() {
                Some(match self.last_save {
                    Some(t) => (t + SAVE_INTERVAL).saturating_duration_since(Instant::now()),
                    None => Duration::ZERO,
                })
            } else {
                None
            };
            let cmd = match timeout {
                None => match self.rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => break,
                },
                Some(t) => match self.rx.recv_timeout(t) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
            };
            let r = catch_unwind(AssertUnwindSafe(|| self.handle(cmd)));
            match r {
                Ok(true) => {}
                Ok(false) => break,
                Err(_) => crate::log_error!("indexer: internal error (recovered)"),
            }
        }
        if self.dirty() {
            self.save();
        }
    }

    /// Returns false to stop.
    fn handle(&mut self, cmd: Option<Cmd>) -> bool {
        match cmd {
            None => {
                if self.deadline.is_some_and(|d| d <= Instant::now()) {
                    self.deadline = None;
                    let paths: Vec<PathBuf> = self.pending.drain().collect();
                    self.update_paths(paths);
                } else if self.deadline.is_none() && self.dirty() {
                    self.save();
                }
            }
            Some(Cmd::Start) => {
                self.load_cache();
                self.full_scan();
            }
            Some(Cmd::Changed(paths)) => {
                self.pending.extend(paths);
                self.deadline = Some(Instant::now() + DEBOUNCE);
            }
            Some(Cmd::Rebuild) => {
                if !self.shared.begin_scan() {
                    return true;
                }
                self.pending.clear();
                self.deadline = None;
                self.shared.write().clear();
                self.full_scan();
            }
            Some(Cmd::ClearCache(id)) => {
                let msg = match &self.cache_path {
                    Some(p) => {
                        let _ = std::fs::remove_file(p);
                        cache::cleanup_tmp(p);
                        self.saved_gen = self.shared.read().generation;
                        format!("Cache removed: {}", p.display())
                    }
                    None => "No cache in use".to_string(),
                };
                let _ = self.out.send(Message::Response(Response::new_ok(id, msg)));
            }
            Some(Cmd::SetRoots(roots)) => {
                {
                    let mut f = self
                        .shared
                        .filter
                        .write()
                        .unwrap_or_else(|p| p.into_inner());
                    *f = FileFilter::new(&self.shared.cfg, roots);
                }
                self.full_scan();
            }
            Some(Cmd::Shutdown) => return false,
        }
        true
    }

    fn load_cache(&mut self) {
        let Some(path) = self.cache_path.clone() else {
            return;
        };
        cache::cleanup_tmp(&path);
        if !path.exists() {
            return;
        }
        let t = Instant::now();
        match cache::load(&path, self.shared.cfg.fingerprint()) {
            Ok((mut ix, _)) => {
                ix.generation = 1;
                let files = ix.file_count();
                *self.shared.write() = ix;
                self.saved_gen = 1;
                self.last_save = Some(Instant::now());
                let ms = t.elapsed().as_millis();
                let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                self.shared.set_status(|s| {
                    s.cache_load_ms = Some(ms);
                    s.cache_bytes = bytes;
                });
                crate::log_info!("cache loaded: {files} files in {ms} ms");
                self.notify("ready", files, files);
            }
            Err(e) => {
                crate::log_info!("cache not used ({e}); indexing from scratch");
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    fn save(&mut self) {
        let Some(path) = self.cache_path.clone() else {
            return;
        };
        let t = Instant::now();
        let roots: Vec<String> = self
            .shared
            .filter()
            .roots
            .iter()
            .map(|r| r.path.to_string_lossy().into_owned())
            .collect();
        let header = cache::Header {
            fingerprint: self.shared.cfg.fingerprint(),
            roots,
        };
        let ix = self.shared.read();
        let gen = ix.generation;
        let r = cache::save(&path, &ix, &header);
        drop(ix);
        self.last_save = Some(Instant::now());
        match r {
            Ok(bytes) => {
                self.saved_gen = gen;
                self.shared.set_status(|s| s.cache_bytes = bytes);
                crate::log_info!(
                    "cache written ({} KB) in {} ms",
                    bytes / 1024,
                    t.elapsed().as_millis()
                );
            }
            Err(e) => {
                // Do not retry in a loop: wait for the next change.
                self.saved_gen = gen;
                crate::log_error!("cannot write cache {}: {e}", path.display());
            }
        }
    }

    fn full_scan(&mut self) {
        if !self.shared.begin_scan() {
            return;
        }
        let t = Instant::now();
        self.shared.set_status(|s| {
            s.indexing = true;
            s.done = 0;
            s.total = 0;
        });
        self.notify("indexing", 0, 0);
        let found = self.shared.filter().walk(&self.shared.abort);
        if self.shared.abort.load(Ordering::SeqCst) {
            self.finish(t, 0);
            return;
        }
        let mut work = Vec::new();
        let removed: Vec<String> = {
            let ix = self.shared.read();
            let mut seen = HashSet::with_capacity(found.len());
            for f in found {
                seen.insert(f.key.clone());
                let same = ix
                    .file_id(&f.key)
                    .and_then(|id| ix.file(id))
                    .is_some_and(|r| {
                        r.mtime == f.mtime
                            && r.size == f.size
                            && r.deprioritized == f.deprioritized
                            && r.path == f.path.to_string_lossy()
                    });
                if !same {
                    work.push(f);
                }
            }
            ix.live_files()
                .filter(|(_, f)| !seen.contains(&f.key))
                .map(|(_, f)| f.key.clone())
                .collect()
        };
        if !removed.is_empty() {
            let mut ix = self.shared.write();
            for k in &removed {
                ix.remove_file(k);
            }
        }
        crate::log_info!(
            "scan: {} files to parse, {} removed",
            work.len(),
            removed.len()
        );
        let n = work.len();
        self.index_files(work);
        self.finish(t, n);
    }

    fn finish(&mut self, t: Instant, parsed: usize) {
        {
            let mut ix = self.shared.write();
            if ix.needs_compaction() {
                ix.compact();
            }
            ix.shrink();
        }
        let ms = t.elapsed().as_millis();
        self.shared.set_status(|s| {
            s.indexing = false;
            s.last_index_ms = ms;
            s.last_index_files = parsed;
        });
        let files = self.shared.read().file_count();
        crate::log_info!("index ready: {files} files ({parsed} parsed in {ms} ms)");
        self.notify("ready", files, files);
    }

    /// Incremental update for changed/created/deleted paths.
    fn update_paths(&mut self, paths: Vec<PathBuf>) {
        let mut gi = GitignoreCache::default();
        let mut work = Vec::new();
        {
            let filter = self.shared.filter();
            for p in paths {
                let key = path_key(&p);
                if filter.root_of(&key).is_none() {
                    continue;
                }
                let md = std::fs::symlink_metadata(&p);
                let exists_file = md.as_ref().is_ok_and(|m| m.file_type().is_file());
                if !exists_file {
                    let mut ix = self.shared.write();
                    ix.remove_file(&key);
                    if md.is_err() {
                        ix.remove_prefix(&key); // a deleted directory
                    }
                    continue;
                }
                let Some(root) = filter.accepts(&p) else {
                    self.shared.write().remove_file(&key);
                    continue;
                };
                if !path_inside_root(&p, &root.path) || gi.is_ignored(&root.path, &p) {
                    self.shared.write().remove_file(&key);
                    continue;
                }
                let Ok(md) = md else { continue };
                let size = md.len();
                if size > filter.max_size {
                    crate::log_info!("skipping {} (larger than maxFileSizeMB)", p.display());
                    self.shared.write().remove_file(&key);
                    continue;
                }
                let mtime = mtime_of(&md);
                let unchanged = {
                    let ix = self.shared.read();
                    ix.file_id(&key)
                        .and_then(|id| ix.file(id))
                        .is_some_and(|r| r.mtime == mtime && r.size == size)
                };
                if !unchanged {
                    let deprioritized = filter.is_deprioritized(root, &p);
                    work.push(Found {
                        path: p,
                        key,
                        mtime,
                        size,
                        deprioritized,
                    });
                }
            }
        }
        if !work.is_empty() {
            crate::log_info!("updating {} file(s)", work.len());
            self.index_files(work);
        }
        let files = {
            let mut ix = self.shared.write();
            if ix.needs_compaction() {
                ix.compact();
            }
            ix.file_count()
        };
        self.shared.set_status(|s| s.indexing = false);
        self.notify("ready", files, files);
    }

    /// Parse files on a bounded pool and merge results into the index.
    fn index_files(&mut self, mut work: Vec<Found>) {
        if work.is_empty() {
            return;
        }
        // Biggest files first: better load balance across threads.
        work.sort_by_key(|f| std::cmp::Reverse(f.size));
        let total = work.len();
        let threads = self.shared.cfg.threads.min(total).max(1);
        let next = AtomicUsize::new(0);
        let (tx, rx) = crossbeam_channel::bounded::<Parsed>(threads * 4);
        let shared = &self.shared;
        let work_ref = &work;
        self.shared.set_status(|s| {
            s.indexing = true;
            s.done = 0;
            s.total = total;
        });
        std::thread::scope(|scope| {
            for k in 0..threads {
                let tx = tx.clone();
                let next = &next;
                let _ = std::thread::Builder::new()
                    .name(format!("parse-{k}"))
                    .spawn_scoped(scope, move || {
                        let mut parsers = Parsers::new();
                        loop {
                            if shared.abort.load(Ordering::Relaxed) {
                                break;
                            }
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some(f) = work_ref.get(i) else { break };
                            let r = catch_unwind(AssertUnwindSafe(|| {
                                parse_one(f, &mut parsers, shared)
                            }));
                            let parsed = match r {
                                Ok(p) => p,
                                Err(_) => {
                                    crate::log_error!(
                                        "internal error while parsing {} (file skipped)",
                                        f.path.display()
                                    );
                                    parsers = Parsers::new();
                                    Parsed {
                                        found: f.clone(),
                                        symbols: None,
                                        bloom: Bloom::default(),
                                    }
                                }
                            };
                            if tx.send(parsed).is_err() {
                                break;
                            }
                        }
                    });
            }
            drop(tx);
            let mut done = 0usize;
            let mut batch: Vec<Parsed> = Vec::new();
            let mut last_flush = Instant::now();
            let mut last_notify = Instant::now();
            for p in rx.iter() {
                done += 1;
                batch.push(p);
                if batch.len() >= 64 || last_flush.elapsed() >= Duration::from_millis(100) {
                    self.merge(&mut batch);
                    last_flush = Instant::now();
                }
                if last_notify.elapsed() >= Duration::from_millis(200) {
                    self.shared.set_status(|s| s.done = done);
                    self.notify("indexing", done, total);
                    last_notify = Instant::now();
                }
            }
            self.merge(&mut batch);
            self.shared.set_status(|s| s.done = done);
        });
    }

    fn merge(&self, batch: &mut Vec<Parsed>) {
        if batch.is_empty() {
            return;
        }
        let mut failed = 0;
        let mut ix = self.shared.write();
        for p in batch.drain(..) {
            let Some(symbols) = p.symbols else {
                failed += 1;
                ix.remove_file(&p.found.key);
                continue;
            };
            let path = p.found.path.to_string_lossy();
            let dir_key = p.found.path.parent().map(path_key).unwrap_or_default();
            ix.add_file(NewFile {
                path: &path,
                key: &p.found.key,
                dir_key: &dir_key,
                mtime: p.found.mtime,
                size: p.found.size,
                deprioritized: p.found.deprioritized,
                symbols: &symbols,
                // Re-allocate on this thread: long-lived data must not pin
                // pages of the (short-lived) parse threads' heaps.
                bloom: p.bloom.clone(),
            });
        }
        drop(ix);
        if failed > 0 {
            self.shared.set_status(|s| s.failed += failed);
        }
    }
}

fn parse_one(f: &Found, parsers: &mut Parsers, shared: &Shared) -> Parsed {
    let fail = || Parsed {
        found: f.clone(),
        symbols: None,
        bloom: Bloom::default(),
    };
    let max = shared.cfg.max_file_size();
    // Re-check: never read symlinks or oversized files.
    match std::fs::symlink_metadata(&f.path) {
        Ok(m) if m.file_type().is_file() && m.len() <= max => {}
        Ok(_) => return fail(),
        Err(e) => {
            crate::log_debug!("{}: {e}", f.path.display());
            return fail();
        }
    }
    let mut buf = match std::fs::read(&f.path) {
        Ok(b) => b,
        Err(e) => {
            crate::log_info!("cannot read {}: {e}", f.path.display());
            return fail();
        }
    };
    if buf.len() as u64 > max || buf.len() >= u32::MAX as usize {
        return fail();
    }
    let lang = extract::lang_for_path(&f.path.to_string_lossy());
    let e = extract::extract(&mut buf, lang, parsers, &shared.opts, &shared.abort, true);
    if e.incomplete && !shared.abort.load(Ordering::Relaxed) {
        crate::log_info!(
            "{}: parse timed out, only macros and parsed parts indexed",
            f.path.display()
        );
    }
    Parsed {
        found: f.clone(),
        symbols: Some(e.symbols),
        bloom: e.bloom,
    }
}

/// Canonical check that `path` really lives inside `root` (no symlinked
/// parent directory leading outside).
pub fn path_inside_root(path: &Path, root: &Path) -> bool {
    match (canonical_key(path), canonical_key(root)) {
        (Some(pk), Some(rk)) => is_within_native(&pk, &rk),
        _ => false,
    }
}

/// Key of the real (symlink-free) path, if it exists.
pub fn canonical_key(path: &Path) -> Option<String> {
    let p = std::fs::canonicalize(path).ok()?;
    Some(path_key(&PathBuf::from(crate::uri::strip_verbatim(
        &p.to_string_lossy(),
    ))))
}

/// The cache directory must not be inside a workspace folder (we never
/// write into the repository). Creates it if needed.
pub fn validate_storage(storage: &Path, roots: &[Root]) -> Option<PathBuf> {
    if storage.as_os_str().is_empty() || !storage.is_absolute() {
        return None;
    }
    let sk = path_key(storage);
    if roots.iter().any(|r| is_within_native(&sk, &r.key)) {
        crate::log_error!(
            "storage path {} is inside the workspace; disk cache disabled",
            storage.display()
        );
        return None;
    }
    if let Err(e) = std::fs::create_dir_all(storage) {
        crate::log_error!(
            "cannot create storage directory {}: {e}; disk cache disabled",
            storage.display()
        );
        return None;
    }
    // Same check after resolving symlinks.
    if let Ok(c) = std::fs::canonicalize(storage) {
        let ck = path_key(&PathBuf::from(crate::uri::strip_verbatim(
            &c.to_string_lossy(),
        )));
        for r in roots {
            if let Ok(rc) = std::fs::canonicalize(&r.path) {
                let rk = path_key(&PathBuf::from(crate::uri::strip_verbatim(
                    &rc.to_string_lossy(),
                )));
                if is_within_native(&ck, &rk) {
                    crate::log_error!(
                        "storage path resolves inside the workspace; disk cache disabled"
                    );
                    return None;
                }
            }
        }
    }
    Some(cache::cache_path(storage))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_inside_workspace_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let roots = vec![Root::new(d.path().to_path_buf())];
        assert!(validate_storage(&d.path().join("storage"), &roots).is_none());
        assert!(
            !d.path().join("storage").exists(),
            "must not create anything in the workspace"
        );
        let s = tempfile::tempdir().unwrap();
        assert!(validate_storage(&s.path().join("ws"), &roots).is_some());
        assert!(validate_storage(Path::new("relative/dir"), &roots).is_none());
    }
}
