//! The in-memory symbol index.
//!
//! Layout (chosen for a small footprint on repos with millions of symbols):
//! * every string (symbol name, container, type) is interned once;
//! * symbols live in one chunked array (`Sym`, 24 bytes each) where each
//!   file owns a contiguous range; the owning file is found by binary search
//!   over the ranges (no per-symbol file id); per-name chains (`heads` +
//!   `Sym::next`) give O(k) lookup by name;
//! * replacing a file appends its new symbols and abandons the old range
//!   (liveness = "inside the file's current range"); the garbage is
//!   compacted away once it grows large.
//!
//! No file content and no syntax tree is kept.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::extract::FileSymbols;
use crate::symbols::{Bloom, Interner, SymKind};

pub const NONE: u32 = u32::MAX;

/// Interned ids (name, container, type) use 26 bits: up to 67M distinct
/// strings. The 6 spare bits of each of the three id words hold 18 bits of
/// column.
const ID_BITS: u32 = 26;
const ID_MASK: u32 = (1 << ID_BITS) - 1;
/// Number of distinct strings the index can hold.
pub const MAX_NAMES: usize = 1 << ID_BITS;
const LINE_BITS: u32 = 27;
const LINE_MAX: u32 = (1 << LINE_BITS) - 1;
const COL_MAX: u32 = (1 << 18) - 1;

/// One symbol: 20 bytes.
///
/// * `w[0]` name id | col bits 0..6
/// * `w[1]` line (27 bits) | kind (4 bits) | def (1 bit)
/// * `w[2]` container id | col bits 6..12
/// * `w[3]` type id | col bits 12..18
///
/// Lines past 134M and columns past 262143 are clamped (pathological files).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sym {
    w: [u32; 4],
    next: u32,
}

impl Sym {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: u32,
        line: u32,
        col: u32,
        kind: SymKind,
        def: bool,
        container: u32,
        ty: u32,
    ) -> Sym {
        debug_assert!(name <= ID_MASK && container <= ID_MASK && ty <= ID_MASK);
        let col = col.min(COL_MAX);
        Sym {
            w: [
                (name & ID_MASK) | (col & 63) << ID_BITS,
                line.min(LINE_MAX) | (kind as u32) << LINE_BITS | (def as u32) << 31,
                (container & ID_MASK) | (col >> 6 & 63) << ID_BITS,
                (ty & ID_MASK) | (col >> 12 & 63) << ID_BITS,
            ],
            next: NONE,
        }
    }
    #[inline]
    pub fn name(&self) -> u32 {
        self.w[0] & ID_MASK
    }
    #[inline]
    pub fn line(&self) -> u32 {
        self.w[1] & LINE_MAX
    }
    #[inline]
    pub fn col(&self) -> u32 {
        self.w[0] >> ID_BITS | (self.w[2] >> ID_BITS) << 6 | (self.w[3] >> ID_BITS) << 12
    }
    #[inline]
    pub fn kind(&self) -> SymKind {
        SymKind::from_u8((self.w[1] >> LINE_BITS & 0xF) as u8).unwrap_or(SymKind::Variable)
    }
    #[inline]
    pub fn def(&self) -> bool {
        self.w[1] >> 31 == 1
    }
    #[inline]
    pub fn container(&self) -> u32 {
        self.w[2] & ID_MASK
    }
    #[inline]
    pub fn ty(&self) -> u32 {
        self.w[3] & ID_MASK
    }
    /// Same symbol with renumbered strings (compaction).
    fn with_ids(&self, name: u32, container: u32, ty: u32) -> Sym {
        Sym::new(
            name,
            self.line(),
            self.col(),
            self.kind(),
            self.def(),
            container,
            ty,
        )
    }
    /// Serialized form (cache).
    pub(crate) fn raw(&self) -> [u32; 4] {
        self.w
    }
    /// From the serialized form; `None` if invalid for `names` strings.
    pub(crate) fn from_raw(w: [u32; 4], names: usize) -> Option<Sym> {
        SymKind::from_u8((w[1] >> LINE_BITS & 0xF) as u8)?;
        let s = Sym { w, next: NONE };
        let n = names as u32;
        (s.name() < n && s.container() < n && s.ty() < n).then_some(s)
    }
}

const CHUNK_BITS: u32 = 16;
const CHUNK_LEN: usize = 1 << CHUNK_BITS;

/// Symbols in fixed-size chunks: no reallocation spikes and at most one
/// partially filled chunk of slack, even with millions of entries.
#[derive(Default, Clone)]
pub struct SymStore {
    chunks: Vec<Vec<Sym>>,
    len: usize,
}

impl SymStore {
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn push(&mut self, s: Sym) {
        if self.chunks.last().is_none_or(|c| c.len() == CHUNK_LEN) {
            self.chunks.push(Vec::with_capacity(CHUNK_LEN));
        }
        if let Some(c) = self.chunks.last_mut() {
            c.push(s);
        }
        self.len += 1;
    }
    #[inline]
    pub fn get(&self, i: u32) -> Option<&Sym> {
        self.chunks
            .get((i >> CHUNK_BITS) as usize)?
            .get(i as usize & (CHUNK_LEN - 1))
    }
    #[inline]
    fn get_mut(&mut self, i: u32) -> Option<&mut Sym> {
        self.chunks
            .get_mut((i >> CHUNK_BITS) as usize)?
            .get_mut(i as usize & (CHUNK_LEN - 1))
    }
    pub fn range(&self, start: u32, len: u32) -> impl Iterator<Item = &Sym> + '_ {
        (start..start.saturating_add(len)).filter_map(move |i| self.get(i))
    }
    pub fn heap_bytes(&self) -> usize {
        self.chunks.iter().map(|c| c.capacity()).sum::<usize>() * std::mem::size_of::<Sym>()
            + self.chunks.capacity() * 24
    }
    pub fn shrink_to_fit(&mut self) {
        if let Some(c) = self.chunks.last_mut() {
            c.shrink_to_fit();
        }
        self.chunks.shrink_to_fit();
    }
}

#[derive(Debug, Clone)]
pub struct FileRec {
    pub path: String,
    pub key: String,
    pub mtime: u64,
    pub size: u64,
    pub sym_start: u32,
    pub sym_len: u32,
    pub bloom: Bloom,
    pub dir: u32,
    pub deprioritized: bool,
    /// Matches `preferPaths`. Not in the cache file: the setting can change
    /// without a new index.
    pub preferred: bool,
    pub live: bool,
    /// Number of `Call` symbols in the file's range.
    pub calls: u32,
}

impl FileRec {
    /// Order of the files when nothing else tells them apart, as seen from
    /// the directory `dir`: preferred, same directory, not a test folder.
    pub fn rank(&self, dir: Option<u32>) -> (bool, bool, bool) {
        (!self.preferred, Some(self.dir) != dir, self.deprioritized)
    }
}

#[derive(Default)]
pub struct Index {
    pub names: Interner,
    heads: Vec<u32>,
    pub syms: SymStore,
    pub files: Vec<FileRec>,
    by_key: HashMap<String, u32>,
    /// `(sym_start, file id)` of every symbol range ever handed out, sorted
    /// by start (ranges are only appended; stale ones point at a file whose
    /// current range differs, so their symbols read as dead).
    ranges: Vec<(u32, u32)>,
    pub dirs: Interner,
    dead: usize,
    live_files: usize,
    /// Live `Call` symbols (not counted as symbols in the statistics).
    live_calls: usize,
    /// Bumped on every change (used to decide when to write the cache).
    pub generation: u64,
}

/// A file being added to the index.
pub struct NewFile<'a> {
    pub path: &'a str,
    pub key: &'a str,
    pub dir_key: &'a str,
    pub mtime: u64,
    pub size: u64,
    pub deprioritized: bool,
    pub preferred: bool,
    pub symbols: &'a FileSymbols,
    pub bloom: Bloom,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    pub files: usize,
    pub symbols: usize,
    pub calls: usize,
    pub names: usize,
    pub dead_symbols: usize,
    pub sym_bytes: usize,
    pub name_bytes: usize,
    pub file_bytes: usize,
    pub heap_bytes: usize,
}

impl Index {
    pub fn new() -> Self {
        Index {
            names: Interner::new(),
            dirs: Interner::new(),
            ..Default::default()
        }
    }

    pub fn file_id(&self, key: &str) -> Option<u32> {
        self.by_key.get(key).copied()
    }

    /// Mark the files for which `f` (called with their path) is true.
    pub fn set_preferred(&mut self, f: impl Fn(&Path) -> bool) {
        for rec in &mut self.files {
            rec.preferred = rec.live && f(Path::new(&rec.path));
        }
    }

    pub fn file(&self, id: u32) -> Option<&FileRec> {
        self.files.get(id as usize).filter(|f| f.live)
    }

    pub fn live_files(&self) -> impl Iterator<Item = (u32, &FileRec)> {
        self.files
            .iter()
            .enumerate()
            .filter(|(_, f)| f.live)
            .map(|(i, f)| (i as u32, f))
    }

    pub fn file_count(&self) -> usize {
        self.live_files
    }

    /// Live symbols, call sites excluded.
    pub fn symbol_count(&self) -> usize {
        (self.syms.len() - self.dead.min(self.syms.len())).saturating_sub(self.live_calls)
    }

    /// Id of the file whose range holds symbol `idx` (live or not).
    #[inline]
    fn owner(&self, idx: u32) -> Option<u32> {
        let i = self.ranges.partition_point(|r| r.0 <= idx);
        self.ranges.get(i.checked_sub(1)?).map(|r| r.1)
    }

    /// The live file that owns symbol `idx`.
    #[inline]
    pub fn file_of(&self, idx: u32) -> Option<&FileRec> {
        let f = self.files.get(self.owner(idx)? as usize)?;
        (f.live && idx >= f.sym_start && idx - f.sym_start < f.sym_len).then_some(f)
    }

    #[inline]
    pub fn is_live(&self, idx: u32) -> bool {
        self.file_of(idx).is_some()
    }

    /// Live symbols with this name (most recently added first).
    pub fn lookup(&self, name: &[u8]) -> Vec<u32> {
        match self.names.get(name) {
            Some(id) => self.lookup_id(id),
            None => Vec::new(),
        }
    }

    pub fn lookup_id(&self, id: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut cur = self.heads.get(id as usize).copied().unwrap_or(NONE);
        let mut guard = 0usize;
        while cur != NONE && guard <= self.syms.len() {
            if self.is_live(cur) {
                out.push(cur);
            }
            cur = self.syms.get(cur).map_or(NONE, |s| s.next);
            guard += 1;
        }
        out
    }

    /// Whether any live symbol (call sites excepted) has this name id.
    pub fn name_has_live(&self, id: u32) -> bool {
        let mut cur = self.heads.get(id as usize).copied().unwrap_or(NONE);
        let mut guard = 0usize;
        while cur != NONE && guard <= self.syms.len() {
            if self
                .syms
                .get(cur)
                .is_some_and(|s| s.kind() != SymKind::Call)
                && self.is_live(cur)
            {
                return true;
            }
            cur = self.syms.get(cur).map_or(NONE, |s| s.next);
            guard += 1;
        }
        false
    }

    pub fn name_str(&self, id: u32) -> &[u8] {
        self.names.resolve(id)
    }

    fn link(&mut self, idx: u32) {
        let Some(s) = self.syms.get_mut(idx) else {
            return;
        };
        let name = s.name() as usize;
        if self.heads.len() <= name {
            self.heads.resize(self.names.len().max(name + 1), NONE);
        }
        s.next = self.heads[name];
        self.heads[name] = idx;
    }

    /// Add or replace a file.
    pub fn add_file(&mut self, f: NewFile) -> u32 {
        let dir = self.dirs.intern(f.dir_key.as_bytes());
        let id = match self.by_key.get(f.key) {
            Some(&id) => {
                let old = &mut self.files[id as usize];
                if old.live {
                    self.dead += old.sym_len as usize;
                    self.live_calls -= old.calls as usize;
                } else {
                    self.live_files += 1;
                }
                id
            }
            None => {
                let id = self.files.len() as u32;
                self.files.push(FileRec {
                    path: String::new(),
                    key: f.key.to_string(),
                    mtime: 0,
                    size: 0,
                    sym_start: 0,
                    sym_len: 0,
                    bloom: Bloom::default(),
                    dir,
                    deprioritized: false,
                    preferred: false,
                    live: false,
                    calls: 0,
                });
                self.by_key.insert(f.key.to_string(), id);
                self.live_files += 1;
                id
            }
        };
        // Map the file's local strings to global ids.
        let local = &f.symbols.strings;
        let mut map = vec![NONE; local.len()];
        map[0] = 0;
        let mut full = false;
        // Global id of a local string; `None` once the id space is full.
        let mut gid = |names: &mut Interner, l: u32| -> Option<u32> {
            let slot = map.get_mut(l as usize)?;
            if *slot == NONE {
                let text = local.resolve(l);
                *slot = match names.get(text) {
                    Some(id) => id,
                    None if names.len() < MAX_NAMES => names.intern(text),
                    None => {
                        full = true;
                        return None;
                    }
                };
            }
            Some(*slot)
        };
        let start = self.syms.len() as u32;
        let mut calls = 0u32;
        for s in &f.symbols.syms {
            let Some(name) = gid(&mut self.names, s.name) else {
                continue;
            };
            let container = gid(&mut self.names, s.container).unwrap_or(0);
            let ty = gid(&mut self.names, s.ty).unwrap_or(0);
            calls += (s.kind == SymKind::Call) as u32;
            self.syms
                .push(Sym::new(name, s.line, s.col, s.kind, s.def, container, ty));
        }
        if full {
            crate::log_error!(
                "too many distinct names: some symbols of {} skipped",
                f.path
            );
        }
        let end = self.syms.len() as u32;
        if end > start {
            self.ranges.push((start, id));
        }
        if self.heads.len() < self.names.len() {
            self.heads.resize(self.names.len(), NONE);
        }
        for idx in start..end {
            self.link(idx);
        }
        let rec = &mut self.files[id as usize];
        rec.path = f.path.to_string();
        rec.mtime = f.mtime;
        rec.size = f.size;
        rec.sym_start = start;
        rec.sym_len = end - start;
        rec.bloom = f.bloom;
        rec.dir = dir;
        rec.deprioritized = f.deprioritized;
        rec.preferred = f.preferred;
        rec.live = true;
        rec.calls = calls;
        self.live_calls += calls as usize;
        self.generation += 1;
        id
    }

    pub fn remove_file(&mut self, key: &str) -> bool {
        let Some(id) = self.by_key.remove(key) else {
            return false;
        };
        let rec = &mut self.files[id as usize];
        if rec.live {
            self.dead += rec.sym_len as usize;
            self.live_files -= 1;
            self.live_calls -= rec.calls as usize;
        }
        rec.live = false;
        rec.sym_len = 0;
        rec.calls = 0;
        rec.bloom = Bloom::default();
        self.generation += 1;
        true
    }

    /// Remove the files with these keys, and every file below a directory
    /// with one of these keys.
    pub fn remove_all(&mut self, gone: &HashSet<String>) -> usize {
        if gone.is_empty() {
            return 0;
        }
        let sep = std::path::MAIN_SEPARATOR;
        let keys: Vec<String> = self
            .by_key
            .keys()
            .filter(|k| {
                gone.contains(k.as_str())
                    || k.match_indices(sep).any(|(i, _)| gone.contains(&k[..i]))
            })
            .cloned()
            .collect();
        for k in &keys {
            self.remove_file(k);
        }
        keys.len()
    }

    pub fn clear(&mut self) {
        *self = Index {
            generation: self.generation + 1,
            ..Index::new()
        };
    }

    pub fn needs_compaction(&self) -> bool {
        self.dead > 200_000 && self.dead * 3 > self.syms.len()
            || self.files.len() > 1000 && self.files.len() > self.live_files * 2
    }

    /// Drop dead symbols, removed files and unused strings.
    pub fn compact(&mut self) {
        let mut names = Interner::new();
        let mut name_map = vec![NONE; self.names.len()];
        name_map[0] = 0;
        let mut syms = SymStore::default();
        let mut files = Vec::with_capacity(self.live_files);
        let mut by_key = HashMap::with_capacity(self.live_files);
        let mut ranges = Vec::with_capacity(self.live_files);
        let old_names = std::mem::take(&mut self.names);
        let mut remap = |id: u32, names: &mut Interner| -> u32 {
            let slot = &mut name_map[id as usize];
            if *slot == NONE {
                *slot = names.intern(old_names.resolve(id));
            }
            *slot
        };
        for f in std::mem::take(&mut self.files) {
            if !f.live {
                continue;
            }
            let new_id = files.len() as u32;
            let start = syms.len() as u32;
            for s in self.syms.range(f.sym_start, f.sym_len) {
                let name = remap(s.name(), &mut names);
                let container = remap(s.container(), &mut names);
                let ty = remap(s.ty(), &mut names);
                syms.push(s.with_ids(name, container, ty));
            }
            if syms.len() as u32 > start {
                ranges.push((start, new_id));
            }
            by_key.insert(f.key.clone(), new_id);
            files.push(FileRec {
                sym_start: start,
                sym_len: syms.len() as u32 - start,
                ..f
            });
        }
        self.names = names;
        self.syms = syms;
        self.files = files;
        self.by_key = by_key;
        self.ranges = ranges;
        self.dead = 0;
        self.relink();
    }

    /// Rebuild the per-name chains.
    pub(crate) fn relink(&mut self) {
        self.heads = vec![NONE; self.names.len()];
        for idx in 0..self.syms.len() as u32 {
            self.link(idx);
        }
    }

    /// Restore from cache parts.
    pub(crate) fn from_parts(
        names: Interner,
        dirs: Interner,
        syms: SymStore,
        files: Vec<FileRec>,
    ) -> Option<Index> {
        let mut files = files;
        let mut by_key = HashMap::with_capacity(files.len());
        let mut live_files = 0;
        let mut live_calls = 0usize;
        let mut covered = 0usize;
        let mut ranges = Vec::with_capacity(files.len());
        for (i, f) in files.iter().enumerate() {
            if (f.sym_start as usize + f.sym_len as usize) > syms.len() {
                return None;
            }
            if f.live {
                live_files += 1;
                covered += f.sym_len as usize;
                by_key.insert(f.key.clone(), i as u32);
                if f.sym_len > 0 {
                    ranges.push((f.sym_start, i as u32));
                }
            }
        }
        ranges.sort_unstable();
        for f in files.iter_mut() {
            f.calls = if f.live {
                syms.range(f.sym_start, f.sym_len)
                    .filter(|s| s.kind() == SymKind::Call)
                    .count() as u32
            } else {
                0
            };
            live_calls += f.calls as usize;
        }
        // Live ranges must not overlap.
        if ranges
            .windows(2)
            .any(|w| w[0].0 + files[w[0].1 as usize].sym_len > w[1].0)
        {
            return None;
        }
        let mut idx = Index {
            dead: syms.len().saturating_sub(covered),
            names,
            dirs,
            syms,
            files,
            by_key,
            ranges,
            live_files,
            live_calls,
            heads: Vec::new(),
            generation: 0,
        };
        idx.relink();
        Some(idx)
    }

    pub fn shrink(&mut self) {
        self.syms.shrink_to_fit();
        self.heads.shrink_to_fit();
        self.files.shrink_to_fit();
        self.names.shrink_to_fit();
        self.by_key.shrink_to_fit();
        self.ranges.shrink_to_fit();
    }

    pub fn stats(&self) -> Stats {
        let files_bytes: usize = self
            .files
            .iter()
            .map(|f| {
                std::mem::size_of::<FileRec>()
                    + f.path.capacity()
                    + f.key.capacity() * 2
                    + f.bloom.bits.len() * 8
                    + 48
            })
            .sum();
        Stats {
            files: self.live_files,
            symbols: (self.syms.len() - self.dead.min(self.syms.len()))
                .saturating_sub(self.live_calls),
            calls: self.live_calls,
            names: self.names.len(),
            dead_symbols: self.dead,
            heap_bytes: self.syms.heap_bytes()
                + self.heads.capacity() * 4
                + self.names.heap_bytes()
                + self.dirs.heap_bytes()
                + files_bytes,
            sym_bytes: self.syms.heap_bytes(),
            name_bytes: self.heads.capacity() * 4 + self.names.heap_bytes(),
            file_bytes: files_bytes + self.dirs.heap_bytes(),
        }
    }
}

/// Lowercased path components check for "deprioritized" folders.
pub fn is_deprioritized(rel: &Path, folders: &[String]) -> bool {
    if folders.is_empty() {
        return false;
    }
    let comps: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    // Only directories count, not the file name.
    let dirs = &comps[..comps.len().saturating_sub(1)];
    dirs.iter().any(|c| folders.iter().any(|f| f == c))
}

#[cfg(test)]
pub mod tests_support {
    use crate::extract::{extract, ExtractOptions, FileSymbols, Lang, Parsers};
    use std::sync::atomic::AtomicBool;

    pub fn fs(src: &str) -> FileSymbols {
        let mut b = src.as_bytes().to_vec();
        extract(
            &mut b,
            Lang::C,
            &mut Parsers::new(),
            &ExtractOptions::default(),
            &AtomicBool::new(false),
            false,
        )
        .symbols
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::tests_support::fs;

    fn add(ix: &mut Index, key: &str, src: &str) -> u32 {
        let s = fs(src);
        ix.add_file(NewFile {
            path: key,
            key,
            dir_key: "/d",
            mtime: 1,
            size: 2,
            deprioritized: false,
            preferred: false,
            symbols: &s,
            bloom: Bloom::default(),
        })
    }

    #[test]
    fn add_replace_remove_compact() {
        let mut ix = Index::new();
        add(&mut ix, "/d/a.c", "int foo; void bar(void) {}");
        add(&mut ix, "/d/b.c", "int foo;");
        assert_eq!(ix.lookup(b"foo").len(), 2);
        add(&mut ix, "/d/a.c", "int baz;");
        assert_eq!(ix.lookup(b"foo").len(), 1);
        assert_eq!(ix.lookup(b"bar").len(), 0);
        assert_eq!(ix.lookup(b"baz").len(), 1);
        assert!(ix.remove_file("/d/b.c"));
        assert_eq!(ix.lookup(b"foo").len(), 0);
        assert_eq!(ix.file_count(), 1);
        ix.compact();
        assert_eq!(ix.syms.len(), 1);
        assert_eq!(ix.lookup(b"baz").len(), 1);
        assert_eq!(ix.names.get(b"foo"), None);
        assert_eq!(ix.file_of(ix.lookup(b"baz")[0]).unwrap().key, "/d/a.c");
        add(&mut ix, "/d/b.c", "int foo;");
        assert_eq!(ix.lookup(b"foo").len(), 1);
    }

    #[test]
    fn remove_all_handles_files_and_dirs() {
        let native = |p: &str| p.replace('/', std::path::MAIN_SEPARATOR_STR);
        let mut ix = Index::new();
        for (k, name) in [
            ("/r/sub/a.c", "a1"),
            ("/r/sub/deep/b.c", "b1"),
            ("/r/subx/c.c", "c1"),
            ("/r/d.c", "d1"),
            ("/r/e.c", "e1"),
        ] {
            add(&mut ix, &native(k), &format!("int {name};"));
        }
        let gone = |v: &[&str]| v.iter().map(|k| native(k)).collect::<HashSet<_>>();
        assert_eq!(ix.remove_all(&gone(&["/r/sub", "/r/d.c", "/r/none"])), 3);
        assert_eq!(ix.file_count(), 2);
        assert_eq!(ix.lookup(b"c1").len(), 1);
        assert_eq!(ix.lookup(b"b1").len(), 0);
        assert_eq!(ix.remove_all(&HashSet::new()), 0);
    }

    #[test]
    fn packed_fields() {
        let s = Sym::new(1, 3, 123456, SymKind::EnumConst, true, 4, 5);
        assert_eq!(
            (
                s.name(),
                s.line(),
                s.col(),
                s.kind(),
                s.def(),
                s.container(),
                s.ty()
            ),
            (1, 3, 123456, SymKind::EnumConst, true, 4, 5)
        );
        let max = ID_MASK;
        let s = Sym::new(max, u32::MAX, u32::MAX, SymKind::Namespace, false, max, max);
        assert_eq!(
            (
                s.name(),
                s.line(),
                s.col(),
                s.kind(),
                s.def(),
                s.container(),
                s.ty()
            ),
            (max, LINE_MAX, COL_MAX, SymKind::Namespace, false, max, max)
        );
        for col in [0, 1, 63, 64, 4095, 4096, 200_000, COL_MAX] {
            let s = Sym::new(7, 9, col, SymKind::Macro, true, 0, 0);
            assert_eq!((s.col(), s.name(), s.line()), (col, 7, 9));
            assert_eq!(Sym::from_raw(s.raw(), 8), Some(s));
            assert_eq!(Sym::from_raw(s.raw(), 7), None);
        }
        assert_eq!(std::mem::size_of::<Sym>(), 20);
    }

    #[test]
    fn file_of_follows_replacements() {
        let mut ix = Index::new();
        add(&mut ix, "/d/a.c", "int a1; int a2;");
        add(&mut ix, "/d/empty.c", "");
        add(&mut ix, "/d/b.c", "int b1;");
        add(&mut ix, "/d/a.c", "int a3;");
        let key = |n: &[u8]| -> Vec<String> {
            ix.lookup(n)
                .iter()
                .map(|&i| ix.file_of(i).unwrap().key.clone())
                .collect()
        };
        assert_eq!(key(b"a1"), Vec::<String>::new());
        assert_eq!(key(b"a3"), vec!["/d/a.c".to_string()]);
        assert_eq!(key(b"b1"), vec!["/d/b.c".to_string()]);
        for i in 0..ix.syms.len() as u32 {
            assert_eq!(ix.is_live(i), i >= 2, "symbol {i}");
        }
        assert!(ix.file_of(ix.syms.len() as u32).is_none());
    }

    #[test]
    fn deprioritized_paths() {
        let f = vec!["test".to_string(), "samples".to_string()];
        assert!(is_deprioritized(Path::new("a/Test/x.c"), &f));
        assert!(!is_deprioritized(Path::new("a/testing/x.c"), &f));
        assert!(!is_deprioritized(Path::new("a/test"), &f));
    }
}
