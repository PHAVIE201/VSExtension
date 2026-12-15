//! The in-memory symbol index.
//!
//! Layout (chosen for a small footprint on repos with millions of symbols):
//! * every string (symbol name, container, type) is interned once;
//! * symbols live in one `Vec<Sym>` (28 bytes each) where each file owns a
//!   contiguous range; per-name chains (`heads` + `Sym::next`) give O(k)
//!   lookup by name;
//! * replacing a file appends its new symbols and abandons the old range
//!   (liveness = "inside the file's current range"); the garbage is
//!   compacted away once it grows large.
//!
//! No file content and no syntax tree is kept.

use std::collections::HashMap;
use std::path::Path;

use crate::extract::FileSymbols;
use crate::symbols::{Bloom, Interner, SymKind};

pub const NONE: u32 = u32::MAX;
const COL_BITS: u32 = 27;
const COL_MAX: u32 = (1 << COL_BITS) - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sym {
    pub name: u32,
    pub file: u32,
    pub line: u32,
    /// col (27 bits) | kind (4 bits) | def (1 bit)
    packed: u32,
    pub container: u32,
    pub ty: u32,
    next: u32,
}

impl Sym {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: u32,
        file: u32,
        line: u32,
        col: u32,
        kind: SymKind,
        def: bool,
        container: u32,
        ty: u32,
    ) -> Sym {
        let packed = (col.min(COL_MAX) << 5) | ((kind as u32) << 1) | def as u32;
        Sym {
            name,
            file,
            line,
            packed,
            container,
            ty,
            next: NONE,
        }
    }
    pub fn col(&self) -> u32 {
        self.packed >> 5
    }
    pub fn kind(&self) -> SymKind {
        SymKind::from_u8(((self.packed >> 1) & 0xF) as u8).unwrap_or(SymKind::Variable)
    }
    pub fn def(&self) -> bool {
        self.packed & 1 == 1
    }
    pub(crate) fn packed(&self) -> u32 {
        self.packed
    }
    pub(crate) fn from_packed(
        name: u32,
        file: u32,
        line: u32,
        packed: u32,
        container: u32,
        ty: u32,
    ) -> Option<Sym> {
        SymKind::from_u8(((packed >> 1) & 0xF) as u8)?;
        Some(Sym {
            name,
            file,
            line,
            packed,
            container,
            ty,
            next: NONE,
        })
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
    pub live: bool,
}

#[derive(Default)]
pub struct Index {
    pub names: Interner,
    heads: Vec<u32>,
    pub syms: SymStore,
    pub files: Vec<FileRec>,
    by_key: HashMap<String, u32>,
    pub dirs: Interner,
    dead: usize,
    live_files: usize,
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
    pub symbols: &'a FileSymbols,
    pub bloom: Bloom,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    pub files: usize,
    pub symbols: usize,
    pub names: usize,
    pub dead_symbols: usize,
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

    #[inline]
    pub fn is_live(&self, idx: u32) -> bool {
        let Some(s) = self.syms.get(idx) else {
            return false;
        };
        match self.files.get(s.file as usize) {
            Some(f) => f.live && idx >= f.sym_start && idx < f.sym_start + f.sym_len,
            None => false,
        }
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

    /// Whether any live symbol has this name id.
    pub fn name_has_live(&self, id: u32) -> bool {
        let mut cur = self.heads.get(id as usize).copied().unwrap_or(NONE);
        let mut guard = 0usize;
        while cur != NONE && guard <= self.syms.len() {
            if self.is_live(cur) {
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
        let name = s.name as usize;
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
                    live: false,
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
        let mut gid = |names: &mut Interner, l: u32| -> u32 {
            let slot = &mut map[l as usize];
            if *slot == NONE {
                *slot = names.intern(local.resolve(l));
            }
            *slot
        };
        let start = self.syms.len() as u32;
        for s in &f.symbols.syms {
            let name = gid(&mut self.names, s.name);
            let container = gid(&mut self.names, s.container);
            let ty = gid(&mut self.names, s.ty);
            self.syms.push(Sym::new(
                name, id, s.line, s.col, s.kind, s.def, container, ty,
            ));
        }
        let end = self.syms.len() as u32;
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
        rec.live = true;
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
        }
        rec.live = false;
        rec.sym_len = 0;
        rec.bloom = Bloom::default();
        self.generation += 1;
        true
    }

    /// Remove every file whose key starts with `prefix` + separator (a
    /// deleted directory).
    pub fn remove_prefix(&mut self, prefix: &str) -> usize {
        let keys: Vec<String> = self
            .by_key
            .keys()
            .filter(|k| crate::uri::is_within_native(k, prefix) && k.as_str() != prefix)
            .cloned()
            .collect();
        let n = keys.len();
        for k in keys {
            self.remove_file(&k);
        }
        n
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
                let mut n = *s;
                n.name = remap(s.name, &mut names);
                n.container = remap(s.container, &mut names);
                n.ty = remap(s.ty, &mut names);
                n.file = new_id;
                n.next = NONE;
                syms.push(n);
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
        let mut by_key = HashMap::with_capacity(files.len());
        let mut live_files = 0;
        let mut covered = 0usize;
        for (i, f) in files.iter().enumerate() {
            if (f.sym_start as usize + f.sym_len as usize) > syms.len() {
                return None;
            }
            if f.live {
                live_files += 1;
                covered += f.sym_len as usize;
                by_key.insert(f.key.clone(), i as u32);
            }
        }
        let n = names.len() as u32;
        for s in syms.chunks.iter().flatten() {
            if s.name >= n || s.container >= n || s.ty >= n || s.file as usize >= files.len() {
                return None;
            }
        }
        let mut idx = Index {
            dead: syms.len().saturating_sub(covered),
            names,
            dirs,
            syms,
            files,
            by_key,
            live_files,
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
            symbols: self.syms.len() - self.dead.min(self.syms.len()),
            names: self.names.len(),
            dead_symbols: self.dead,
            heap_bytes: self.syms.heap_bytes()
                + self.heads.capacity() * 4
                + self.names.heap_bytes()
                + self.dirs.heap_bytes()
                + files_bytes,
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
        let s = *ix.syms.get(ix.lookup(b"baz")[0]).unwrap();
        assert_eq!(ix.file(s.file).unwrap().key, "/d/a.c");
        add(&mut ix, "/d/b.c", "int foo;");
        assert_eq!(ix.lookup(b"foo").len(), 1);
    }

    #[test]
    fn remove_prefix_handles_dirs() {
        let mut ix = Index::new();
        if cfg!(windows) {
            return;
        }
        add(&mut ix, "/r/sub/a.c", "int a1;");
        add(&mut ix, "/r/sub/b.c", "int b1;");
        add(&mut ix, "/r/subx/c.c", "int c1;");
        assert_eq!(ix.remove_prefix("/r/sub"), 2);
        assert_eq!(ix.file_count(), 1);
    }

    #[test]
    fn packed_fields() {
        let s = Sym::new(1, 2, 3, 123456, SymKind::EnumConst, true, 4, 5);
        assert_eq!(
            (s.col(), s.kind(), s.def()),
            (123456, SymKind::EnumConst, true)
        );
        let s = Sym::new(1, 2, 3, u32::MAX, SymKind::Namespace, false, 4, 5);
        assert_eq!(
            (s.col(), s.kind(), s.def()),
            (COL_MAX, SymKind::Namespace, false)
        );
    }

    #[test]
    fn deprioritized_paths() {
        let f = vec!["test".to_string(), "samples".to_string()];
        assert!(is_deprioritized(Path::new("a/Test/x.c"), &f));
        assert!(!is_deprioritized(Path::new("a/testing/x.c"), &f));
        assert!(!is_deprioritized(Path::new("a/test"), &f));
    }
}
