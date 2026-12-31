//! Background indexing: cache load, full scan, incremental updates
//! (debounced), bounded parallel parsing and throttled cache writes.
//!
//! The indexer thread blocks on its command channel when there is nothing to
//! do: no polling, 0% CPU when idle.

use std::collections::{HashMap, HashSet};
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
use crate::scan::{self, Change, FileFilter, Found, Root, RuleCache, Walked};
use crate::storage::Storage;
use crate::symbols::Bloom;
use crate::uri::path_key;

/// Changes are collected until this long after the last one ...
pub const DEBOUNCE: Duration = Duration::from_millis(300);
/// ... but never longer than this after the first one (a build may touch
/// files for minutes).
pub const MAX_DELAY: Duration = Duration::from_secs(2);
pub const SAVE_INTERVAL: Duration = Duration::from_secs(30);
/// From this many changed paths on (branch switch), look at the whole
/// workspace instead of at every path.
const FULL_SCAN_PATHS: usize = 2000;
/// A file that exists but cannot be read (locked by a compiler, an editor or
/// a virus scanner) is tried again this often, 1 s, 2 s, 4 s, ... later.
const BUSY_RETRIES: u32 = 5;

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
    outcome: Outcome,
}

enum Outcome {
    Symbols(extract::FileSymbols, Bloom),
    /// Deleted, replaced by something else or too large by now.
    Gone,
    /// Exists but cannot be read right now.
    Busy,
    /// The parser crashed on it.
    Failed,
}

pub struct Indexer {
    shared: Arc<Shared>,
    rx: Receiver<Cmd>,
    out: Sender<Message>,
    /// Where the cache lives; `None`: run without one.
    storage: Option<Storage>,
    saved_gen: u64,
    last_save: Option<Instant>,
    pending: HashSet<PathBuf>,
    /// When to handle `pending`, at the latest at `limit`.
    deadline: Option<Instant>,
    limit: Option<Instant>,
    /// Files that could not be read, with the number of attempts.
    busy: HashMap<PathBuf, u32>,
}

impl Indexer {
    pub fn new(shared: Arc<Shared>, rx: Receiver<Cmd>, out: Sender<Message>) -> Indexer {
        let storage = open_storage(&shared.cfg, &shared.filter().roots);
        Indexer {
            shared,
            rx,
            out,
            storage,
            saved_gen: 0,
            last_save: None,
            pending: HashSet::new(),
            deadline: None,
            limit: None,
            busy: HashMap::new(),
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
        self.storage.is_some() && self.shared.read().generation != self.saved_gen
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
                Err(_) => {
                    crate::log_error!("indexer: internal error (recovered)");
                    // Never leave the status bar at "indexing".
                    self.shared.set_status(|s| s.indexing = false);
                    let files = self.shared.read().file_count();
                    self.notify("ready", files, files);
                }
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
                    self.limit = None;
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
                self.schedule(paths, DEBOUNCE);
            }
            Some(Cmd::Rebuild) => {
                if !self.shared.begin_scan() {
                    return true;
                }
                self.pending.clear();
                self.busy.clear();
                self.deadline = None;
                self.limit = None;
                self.shared.write().clear();
                self.full_scan();
            }
            Some(Cmd::ClearCache(id)) => {
                let msg = match &self.storage {
                    Some(st) => {
                        st.remove_leftovers();
                        match st.clear() {
                            Ok(()) => {
                                self.saved_gen = self.shared.read().generation;
                                format!("Cache removed: {}", st.display())
                            }
                            Err(e) => format!("Cannot remove the cache: {e}"),
                        }
                    }
                    None => "No cache in use".to_string(),
                };
                let _ = self.out.send(Message::Response(Response::new_ok(id, msg)));
            }
            Some(Cmd::SetRoots(roots)) => {
                // The storage directory may be inside a new folder.
                self.storage = open_storage(&self.shared.cfg, &roots);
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

    /// Handle `paths` after `delay` without further changes.
    fn schedule(&mut self, paths: impl IntoIterator<Item = PathBuf>, delay: Duration) {
        self.pending.extend(paths);
        let now = Instant::now();
        let limit = *self.limit.get_or_insert(now + delay.max(MAX_DELAY));
        self.deadline = Some((now + delay).min(limit));
    }

    fn load_cache(&mut self) {
        let Some(storage) = &self.storage else {
            return;
        };
        storage.remove_leftovers();
        let path = storage.cache_file();
        let t = Instant::now();
        match cache::load(&path, self.shared.cfg.fingerprint()) {
            Ok((mut ix, _)) => {
                ix.generation = 1;
                let filter = self.shared.filter();
                ix.set_preferred(|p| filter.is_preferred(p));
                drop(filter);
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
            Err(e) if scan::is_missing(&e) => {}
            Err(e) => {
                crate::log_info!("cache not used ({e}); indexing from scratch");
                if let Err(e) = storage.clear() {
                    crate::log_info!("cannot remove the old cache: {e}");
                }
            }
        }
    }

    fn save(&mut self) {
        let Some(storage) = &self.storage else {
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
        let r = storage.replace(|f| cache::save(f, &ix, &header));
        drop(ix);
        self.last_save = Some(Instant::now());
        // After an error: no retry in a loop, wait for the next change.
        self.saved_gen = gen;
        match r {
            Ok(bytes) => {
                self.shared.set_status(|s| s.cache_bytes = bytes);
                crate::log_info!(
                    "cache written ({} KB) in {} ms",
                    bytes / 1024,
                    t.elapsed().as_millis()
                );
            }
            Err(e) => crate::log_error!("cannot write cache {}: {e}", storage.display()),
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
        let walked = self.shared.filter().walk(&self.shared.abort);
        if self.shared.abort.load(Ordering::SeqCst) {
            self.finish(t, 0);
            return;
        }
        let (work, removed) = self.compare(walked, None);
        self.shared.write().remove_all(&removed);
        crate::log_info!(
            "scan: {} files to parse, {} removed",
            work.len(),
            removed.len()
        );
        let n = work.len();
        self.index_files(work);
        self.finish(t, n);
    }

    /// Compare what is on the disk with the index: files to parse and keys
    /// to remove. `scope`: only the directory with this key was walked.
    fn compare(&self, walked: Walked, scope: Option<&str>) -> (Vec<Found>, HashSet<String>) {
        let ix = self.shared.read();
        let seen: HashSet<&str> = walked.files.iter().map(|f| f.key.as_str()).collect();
        let removed = ix
            .live_files()
            .map(|(_, f)| f.key.as_str())
            .filter(|k| scope.is_none_or(|s| crate::uri::is_within_native(k, s)))
            .filter(|k| !seen.contains(k) && !walked.unknown(k))
            .map(str::to_string)
            .collect();
        drop(seen);
        let mut work = walked.files;
        work.retain(|f| !is_current(&ix, f));
        (work, removed)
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
        if paths.len() >= FULL_SCAN_PATHS {
            return self.full_scan();
        }
        let shared = self.shared.clone();
        let mut rules = RuleCache::default();
        let mut work = Vec::new();
        let mut gone = HashSet::new();
        let mut busy = Vec::new();
        let filter = shared.filter();
        for p in paths {
            match filter.check(&p, &mut rules) {
                Change::File(f) => {
                    if is_current(&shared.read(), &f) {
                        self.busy.remove(&p);
                    } else {
                        work.push(f);
                    }
                }
                Change::Remove => {
                    self.busy.remove(&p);
                    gone.insert(path_key(&p));
                }
                Change::Dir => {
                    let walked = filter.walk_dir(&p, &shared.abort, &mut rules);
                    if shared.abort.load(Ordering::SeqCst) {
                        return; // a full scan follows, or the end
                    }
                    let (w, r) = self.compare(walked, Some(&path_key(&p)));
                    work.extend(w);
                    gone.extend(r);
                }
                Change::Rules => {
                    drop(filter);
                    crate::log_info!("{} changed: checking all files", p.display());
                    return self.full_scan();
                }
                Change::Busy => busy.push(p),
            }
        }
        drop(filter);
        if !gone.is_empty() {
            shared.write().remove_all(&gone);
        }
        // A file may have been found twice (itself and its new directory).
        work.sort_by(|a, b| a.key.cmp(&b.key));
        work.dedup_by(|a, b| a.key == b.key);
        if !work.is_empty() {
            crate::log_info!("updating {} file(s)", work.len());
            self.index_files(work);
        }
        for p in busy {
            self.try_again(p);
        }
        let files = {
            let mut ix = shared.write();
            if ix.needs_compaction() {
                ix.compact();
            }
            ix.file_count()
        };
        shared.set_status(|s| s.indexing = false);
        self.notify("ready", files, files);
    }

    /// `path` exists but could not be read: keep what the index knows about
    /// it and try again later, a few times.
    fn try_again(&mut self, path: PathBuf) {
        let n = self.busy.entry(path.clone()).or_insert(0);
        *n += 1;
        if *n > BUSY_RETRIES {
            self.busy.remove(&path);
            crate::log_info!("cannot read {}: giving up", path.display());
            self.shared.set_status(|s| s.failed += 1);
            return;
        }
        let delay = Duration::from_secs(1 << (*n - 1));
        // Not before other changes, but at most this much later.
        if self.deadline.is_some() {
            self.pending.insert(path);
        } else {
            self.schedule([path], delay);
        }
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
        let shared = self.shared.clone();
        shared.set_status(|s| {
            s.indexing = true;
            s.done = 0;
            s.total = total;
        });
        let run = |emit: &mut dyn FnMut(Parsed) -> bool| {
            let mut parsers = Parsers::new();
            while !shared.abort.load(Ordering::Relaxed) {
                let Some(f) = work.get(next.fetch_add(1, Ordering::Relaxed)) else {
                    break;
                };
                let parsed = parse_caught(f, &mut parsers, &shared);
                if !parsed.is_some_and(&mut *emit) {
                    break;
                }
            }
        };
        let mut started = 0;
        std::thread::scope(|scope| {
            for k in 0..threads {
                let tx = tx.clone();
                let run = &run;
                let ok = std::thread::Builder::new()
                    .name(format!("parse-{k}"))
                    .spawn_scoped(scope, move || run(&mut |p| tx.send(p).is_ok()));
                match ok {
                    Ok(_) => started += 1,
                    Err(e) => crate::log_error!("cannot start a thread: {e}"),
                }
            }
            drop(tx);
            let mut done = 0usize;
            let mut batch: Vec<Parsed> = Vec::new();
            let mut last_flush = Instant::now();
            let mut last_notify = Instant::now();
            let mut take = |p: Parsed| {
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
                true
            };
            if started == 0 {
                run(&mut take); // no threads left in the system
            }
            for p in rx.iter() {
                take(p);
            }
            self.merge(&mut batch);
            self.shared.set_status(|s| s.done = done);
        });
    }

    fn merge(&mut self, batch: &mut Vec<Parsed>) {
        if batch.is_empty() {
            return;
        }
        let mut failed = 0;
        let mut busy = Vec::new();
        let shared = self.shared.clone();
        let mut ix = shared.write();
        for p in batch.drain(..) {
            let f = p.found;
            let (symbols, bloom) = match p.outcome {
                Outcome::Symbols(s, b) => (s, b),
                Outcome::Busy => {
                    busy.push(f.path);
                    continue;
                }
                Outcome::Gone => {
                    ix.remove_file(&f.key);
                    continue;
                }
                Outcome::Failed => {
                    failed += 1;
                    ix.remove_file(&f.key);
                    continue;
                }
            };
            self.busy.remove(&f.path);
            let dir_key = f.path.parent().map(path_key).unwrap_or_default();
            ix.add_file(NewFile {
                path: &f.path.to_string_lossy(),
                key: &f.key,
                dir_key: &dir_key,
                mtime: f.mtime,
                size: f.size,
                deprioritized: f.deprioritized,
                preferred: f.preferred,
                symbols: &symbols,
                // Re-allocate on this thread: long-lived data must not pin
                // pages of the (short-lived) parse threads' heaps.
                bloom: bloom.clone(),
            });
        }
        drop(ix);
        if failed > 0 {
            self.shared.set_status(|s| s.failed += failed);
        }
        for p in busy {
            self.try_again(p);
        }
    }
}

/// Whether the index already holds this state of the file.
fn is_current(ix: &Index, f: &Found) -> bool {
    ix.file_id(&f.key)
        .and_then(|id| ix.file(id))
        .is_some_and(|r| {
            r.mtime == f.mtime
                && r.size == f.size
                && r.deprioritized == f.deprioritized
                && r.path == f.path.to_string_lossy()
        })
}

/// Parse one file; `None` when the scan was aborted meanwhile (what was
/// found so far must not pass for the content of the file).
fn parse_caught(f: &Found, parsers: &mut Parsers, shared: &Shared) -> Option<Parsed> {
    let outcome =
        catch_unwind(AssertUnwindSafe(|| parse_one(f, parsers, shared))).unwrap_or_else(|_| {
            crate::log_error!(
                "internal error while parsing {} (file skipped)",
                f.path.display()
            );
            *parsers = Parsers::new();
            Some(Outcome::Failed)
        })?;
    Some(Parsed {
        found: f.clone(),
        outcome,
    })
}

fn parse_one(f: &Found, parsers: &mut Parsers, shared: &Shared) -> Option<Outcome> {
    let max = shared.cfg.max_file_size().min(u32::MAX as u64 - 1);
    // Checked again: never read through a symlink.
    let content = std::fs::symlink_metadata(&f.path).and_then(|m| {
        if m.file_type().is_file() {
            scan::read_text(&f.path, max)
        } else {
            Err(std::io::ErrorKind::NotFound.into())
        }
    });
    let mut buf = match content {
        Ok(b) => b,
        Err(e) => {
            crate::log_info!("cannot read {}: {e}", f.path.display());
            let gone = scan::is_missing(&e) || e.kind() == std::io::ErrorKind::FileTooLarge;
            return Some(if gone { Outcome::Gone } else { Outcome::Busy });
        }
    };
    let lang = extract::lang_for_path(&f.path.to_string_lossy());
    let e = extract::extract(&mut buf, lang, parsers, &shared.opts, &shared.abort, true);
    if e.incomplete {
        if shared.abort.load(Ordering::SeqCst) {
            return None;
        }
        crate::log_info!(
            "{}: parse timed out, only macros and parsed parts indexed",
            f.path.display()
        );
    }
    Some(Outcome::Symbols(e.symbols, e.bloom))
}

/// The storage directory given by the client, unless it is unusable or
/// inside a workspace folder.
fn open_storage(cfg: &Config, roots: &[Root]) -> Option<Storage> {
    let dir = cfg.storage_path.as_deref().filter(|d| !d.is_empty())?;
    let roots: Vec<PathBuf> = roots.iter().map(|r| r.path.clone()).collect();
    match Storage::open(Path::new(dir), &roots) {
        Ok(s) => Some(s),
        Err(e) => {
            crate::log_error!("no cache in {dir}: {e}");
            None
        }
    }
}
