//! Open documents (incremental sync) and their on-demand analysis.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use lsp_types::{Position, TextDocumentContentChangeEvent};
use tree_sitter::Tree;

use crate::extract::{
    self, ExtractOptions, FileSymbols, Lang, Parsers, CHUNK_THRESHOLD, DOC_CHUNK_SIZE,
};
use crate::index::{FileRec, Index};
use crate::symbols::SymKind;
use crate::text::LineIndex;

/// Documents up to this size get live symbols extracted from their text.
pub const LIVE_SYMBOLS_LIMIT: usize = 8 * 1024 * 1024;
/// At most this many analyses are kept in memory.
const MAX_ANALYSES: usize = 4;
/// Most unsaved documents looked at by one request.
const MAX_LIVE: usize = 8;

/// An open document of the index whose symbols replace the indexed ones.
#[derive(Debug)]
pub struct LiveDoc {
    pub key: String,
    pub uri: String,
    pub analysis: Arc<Analysis>,
}

impl LiveDoc {
    pub fn is(&self, f: &FileRec) -> bool {
        self.key == f.key
    }

    /// Position of the symbol that was at `line` when it was indexed.
    pub fn relocate(&self, name: &[u8], kind: SymKind, def: bool, line: u32) -> Option<(u32, u32)> {
        let fs = self.analysis.symbols.as_ref()?;
        let id = fs.strings.get(name)?;
        fs.syms
            .iter()
            .filter(|s| s.name == id && s.kind == kind && s.def == def)
            .min_by_key(|s| s.line.abs_diff(line))
            .map(|s| (s.line, s.col))
    }
}

pub struct Doc {
    pub uri: String,
    pub path: Option<PathBuf>,
    pub key: Option<String>,
    pub text: Arc<String>,
    pub version: i32,
    /// Changes with every edit and every `didOpen` (versions start over).
    pub stamp: u64,
    /// Edited since it was opened or saved.
    pub dirty: bool,
    pub lang: Lang,
    analysis: Option<Arc<Analysis>>,
    last_used: u64,
}

impl std::fmt::Debug for Analysis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Analysis(version {})", self.version)
    }
}

/// Parsed view of a document version. `buf` is the neutralized text (same
/// length and line structure as the document).
pub struct Analysis {
    pub version: i32,
    /// `C` or `Cpp`.
    pub lang: Lang,
    pub buf: Vec<u8>,
    pub li: LineIndex,
    /// Whole-document tree (documents up to `CHUNK_THRESHOLD`).
    pub tree: Option<Tree>,
    /// Chunk starts for big documents.
    pub boundaries: Vec<usize>,
    /// Symbols of the live text (documents up to `LIVE_SYMBOLS_LIMIT` that
    /// can be parsed). `None`: the index is asked.
    pub symbols: Option<FileSymbols>,
    /// Made without symbols because the index has them.
    indexed: bool,
    pub includes: Vec<Range<usize>>,
}

impl Analysis {
    pub fn build(
        text: &str,
        version: i32,
        lang: Lang,
        indexed: bool,
        parsers: &mut Parsers,
        opts: &ExtractOptions,
    ) -> Analysis {
        let mut buf = text.as_bytes().to_vec();
        let cancel = AtomicBool::new(false);
        if buf.len() <= LIVE_SYMBOLS_LIMIT && !indexed {
            let e = extract::extract_with(&mut buf, lang, parsers, opts, &cancel, false, true);
            let li = LineIndex::new(&buf);
            return Analysis {
                version,
                lang: e.lang,
                li,
                tree: e.tree,
                boundaries: e.boundaries,
                // If the parser gave up, the index knows as much or more.
                symbols: (!e.incomplete).then_some(e.symbols),
                indexed,
                includes: e.includes,
                buf,
            };
        }
        let p = extract::prepare(&mut buf, lang, opts, DOC_CHUNK_SIZE, |_| {}, |_, _| {});
        let li = LineIndex::new(&buf);
        Analysis {
            version,
            lang: p.lang,
            li,
            tree: None,
            boundaries: p.boundaries,
            symbols: None,
            indexed,
            includes: p.includes,
            buf,
        }
    }

    /// A syntax tree covering `offset`: the whole-document tree, or a freshly
    /// parsed top-level chunk of a big document. Returns (tree, base offset).
    pub fn tree_at(
        &self,
        offset: usize,
        parsers: &mut Parsers,
        opts: &ExtractOptions,
    ) -> Option<(TreeRef<'_>, usize)> {
        if let Some(t) = &self.tree {
            return Some((TreeRef::Borrowed(t), 0));
        }
        if self.buf.len() <= CHUNK_THRESHOLD && self.boundaries.is_empty() {
            return None;
        }
        let i = self.boundaries.partition_point(|&b| b <= offset);
        let start = if i == 0 { 0 } else { self.boundaries[i - 1] };
        let end = self.boundaries.get(i).copied().unwrap_or(self.buf.len());
        let (tree, _) = parsers.parse(
            &self.buf[start..end],
            self.lang,
            opts,
            &AtomicBool::new(false),
        )?;
        Some((TreeRef::Owned(tree), start))
    }
}

pub enum TreeRef<'a> {
    Borrowed(&'a Tree),
    Owned(Tree),
}

impl TreeRef<'_> {
    pub fn get(&self) -> &Tree {
        match self {
            TreeRef::Borrowed(t) => t,
            TreeRef::Owned(t) => t,
        }
    }
}

/// Byte offset of an LSP position in a UTF-8 string, on a char boundary.
pub fn offset_at(text: &str, pos: Position) -> usize {
    let b = text.as_bytes();
    let mut line = 0u32;
    let mut i = 0usize;
    while line < pos.line {
        match memchr::memchr2(b'\n', b'\r', &b[i..]) {
            None => return b.len(),
            Some(p) => {
                let at = i + p;
                i = if b[at] == b'\r' && at + 1 < b.len() && b[at + 1] == b'\n' {
                    at + 2
                } else {
                    at + 1
                };
                line += 1;
            }
        }
    }
    let end = memchr::memchr2(b'\n', b'\r', &b[i..]).map_or(b.len(), |p| i + p);
    let mut units = 0u32;
    for (k, ch) in text[i..end].char_indices() {
        if units >= pos.character {
            return i + k;
        }
        units += ch.len_utf16() as u32;
        if units > pos.character {
            return i + k; // inside a surrogate pair
        }
    }
    end
}

impl Doc {
    pub fn new(uri: String, text: String, version: i32) -> Doc {
        let path = crate::uri::uri_to_path(&uri);
        let key = path.as_deref().map(crate::uri::path_key);
        let lang = extract::lang_for_path(&uri);
        Doc {
            uri,
            path,
            key,
            text: Arc::new(text),
            version,
            stamp: 0,
            dirty: false,
            lang,
            analysis: None,
            last_used: 0,
        }
    }

    pub fn apply(&mut self, change: TextDocumentContentChangeEvent) {
        let text = Arc::make_mut(&mut self.text);
        match change.range {
            None => *text = change.text,
            Some(r) => {
                let s = offset_at(text, r.start);
                let e = offset_at(text, r.end).max(s);
                text.replace_range(s..e, &change.text);
            }
        }
        self.analysis = None;
    }

    /// Whether what the index has is the text as it is now; `None`: the
    /// index does not have the document.
    fn is_indexed(&self, ix: &Index) -> Option<bool> {
        let f = ix.file(ix.file_id(self.key.as_deref()?)?)?;
        Some(!self.dirty && f.size == self.text.len() as u64)
    }

    pub fn offset(&self, pos: Position) -> usize {
        offset_at(&self.text, pos)
    }
}

#[derive(Default)]
pub struct Docs {
    pub docs: HashMap<String, Doc>,
    tick: u64,
}

impl Docs {
    pub fn get(&self, uri: &str) -> Option<&Doc> {
        self.docs.get(uri)
    }

    pub fn by_key(&self, key: &str) -> Option<&Doc> {
        self.docs.values().find(|d| d.key.as_deref() == Some(key))
    }

    pub fn open(&mut self, uri: String, text: String, version: i32) {
        self.tick += 1;
        let mut doc = Doc::new(uri.clone(), text, version);
        doc.stamp = self.tick;
        self.docs.insert(uri, doc);
    }

    pub fn saved(&mut self, uri: &str) {
        if let Some(d) = self.docs.get_mut(uri) {
            d.dirty = false;
        }
    }

    pub fn close(&mut self, uri: &str) {
        self.docs.remove(uri);
    }

    pub fn change(
        &mut self,
        uri: &str,
        version: i32,
        changes: Vec<TextDocumentContentChangeEvent>,
    ) {
        self.tick += 1;
        if let Some(d) = self.docs.get_mut(uri) {
            for c in changes {
                d.apply(c);
            }
            d.version = version;
            d.stamp = self.tick;
            d.dirty = true;
        }
    }

    /// Open documents, other than `except`, that contain one of `words` and
    /// whose text is not (or may not be) what was indexed: unsaved changes,
    /// also those the editor restored from an earlier session. `outside`:
    /// include documents that are not in the index at all.
    pub fn live(
        &mut self,
        ix: &Index,
        except: Option<&str>,
        words: &[&[u8]],
        outside: bool,
        parsers: &mut Parsers,
        opts: &ExtractOptions,
    ) -> Vec<LiveDoc> {
        let mut uris: Vec<String> = self
            .docs
            .values()
            .filter(|d| Some(d.uri.as_str()) != except && d.text.len() <= LIVE_SYMBOLS_LIMIT)
            .filter(|d| d.is_indexed(ix).map_or(outside, |same| !same))
            .filter(|d| {
                let text = d.text.as_bytes();
                words
                    .iter()
                    .any(|w| memchr::memmem::find(text, w).is_some())
            })
            .map(|d| d.uri.clone())
            .collect();
        uris.sort();
        uris.truncate(MAX_LIVE);
        uris.into_iter()
            .filter_map(|uri| {
                let analysis = self.analysis(&uri, false, parsers, opts)?;
                let key = self.get(&uri)?.key.clone().unwrap_or_default();
                Some(LiveDoc { key, uri, analysis })
            })
            .collect()
    }

    /// Whether the symbols of a document should come from the index: it is
    /// big (all of its text takes 0.3 s per MB) and just as it was indexed.
    pub fn use_index(&self, uri: &str, ix: &Index) -> bool {
        self.get(uri)
            .is_some_and(|d| d.text.len() > CHUNK_THRESHOLD && d.is_indexed(ix) == Some(true))
    }

    /// Analysis of the current version of a document (cached). `indexed`:
    /// see `use_index`.
    pub fn analysis(
        &mut self,
        uri: &str,
        indexed: bool,
        parsers: &mut Parsers,
        opts: &ExtractOptions,
    ) -> Option<Arc<Analysis>> {
        self.tick += 1;
        let tick = self.tick;
        let d = self.docs.get_mut(uri)?;
        d.last_used = tick;
        if let Some(a) = &d.analysis {
            if a.version == d.version && (!a.indexed || indexed) {
                return Some(a.clone());
            }
        }
        let a = Arc::new(Analysis::build(
            &d.text, d.version, d.lang, indexed, parsers, opts,
        ));
        d.analysis = Some(a.clone());
        // Keep only the most recently used analyses.
        let mut with: Vec<(u64, String)> = self
            .docs
            .values()
            .filter(|d| d.analysis.is_some())
            .map(|d| (d.last_used, d.uri.clone()))
            .collect();
        if with.len() > MAX_ANALYSES {
            with.sort();
            for (_, u) in &with[..with.len() - MAX_ANALYSES] {
                if let Some(d) = self.docs.get_mut(u) {
                    d.analysis = None;
                }
            }
        }
        Some(a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::Range as LRange;

    fn ch(sl: u32, sc: u32, el: u32, ec: u32, t: &str) -> TextDocumentContentChangeEvent {
        TextDocumentContentChangeEvent {
            range: Some(LRange::new(Position::new(sl, sc), Position::new(el, ec))),
            range_length: None,
            text: t.into(),
        }
    }

    #[test]
    fn incremental_edits() {
        let mut d = Doc::new("file:///x/a.c".into(), "int a;\r\nint 😀b;\n".into(), 1);
        d.apply(ch(0, 4, 0, 5, "alpha"));
        assert_eq!(d.text.as_str(), "int alpha;\r\nint 😀b;\n");
        // after the emoji: 4 + 2 units
        d.apply(ch(1, 6, 1, 7, "beta"));
        assert_eq!(d.text.as_str(), "int alpha;\r\nint 😀beta;\n");
        d.apply(ch(2, 0, 2, 0, "int c;"));
        assert_eq!(d.text.as_str(), "int alpha;\r\nint 😀beta;\nint c;");
        d.apply(TextDocumentContentChangeEvent {
            range: None,
            range_length: None,
            text: "x".into(),
        });
        assert_eq!(d.text.as_str(), "x");
        // Out of range positions clamp.
        d.apply(ch(5, 5, 9, 9, "y"));
        assert_eq!(d.text.as_str(), "xy");
    }

    #[test]
    fn offsets() {
        assert_eq!(offset_at("ab\ncd", Position::new(1, 1)), 4);
        assert_eq!(offset_at("ab\ncd", Position::new(0, 9)), 2);
        assert_eq!(offset_at("😀x", Position::new(0, 1)), 0);
        assert_eq!(offset_at("😀x", Position::new(0, 2)), 4);
    }

    #[test]
    fn analysis_cache_is_bounded() {
        let mut docs = Docs::default();
        let mut p = Parsers::new();
        let o = ExtractOptions::default();
        for i in 0..6 {
            let u = format!("file:///d{i}.c");
            docs.open(u.clone(), "int x;".into(), 1);
            assert!(docs.analysis(&u, false, &mut p, &o).unwrap().tree.is_some());
        }
        assert_eq!(
            docs.docs.values().filter(|d| d.analysis.is_some()).count(),
            MAX_ANALYSES
        );
    }
}
