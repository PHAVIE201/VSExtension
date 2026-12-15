//! documentSymbol, workspace/symbol and references.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use lsp_types::{DocumentSymbol, Location, OneOf, Position, Range, WorkspaceSymbol};

use crate::docs::Analysis;
use crate::extract::FileSymbols;
use crate::hash::hash_bytes;
use crate::index::Index;
use crate::lexer::{self, KeywordSet, ScanOptions};
use crate::resolve::loc;
use crate::symbols::SymKind;
use crate::text::{lossy, utf16_len, LineIndex};
use crate::uri::path_to_uri;

pub const DOC_SYMBOL_LIMIT: usize = 20_000;

fn detail(k: SymKind) -> &'static str {
    match k {
        SymKind::Function => "function",
        SymKind::Variable => "variable",
        SymKind::Macro => "macro",
        SymKind::MacroFn => "macro()",
        SymKind::Struct => "struct",
        SymKind::Union => "union",
        SymKind::Enum => "enum",
        SymKind::Typedef => "typedef",
        SymKind::EnumConst => "enum constant",
        SymKind::Field => "field",
        SymKind::Class => "class",
        SymKind::Namespace => "namespace",
        SymKind::MacroDecl => "macro-declared",
        SymKind::Call => "call",
    }
}

/// Outline of a document, nested by source ranges.
#[allow(deprecated)]
pub fn document_symbols(an: &Analysis, ix: &Index, doc_key: Option<&str>) -> Vec<DocumentSymbol> {
    let buf = &an.buf;
    let li = &an.li;
    if let Some(fs) = &an.symbols {
        return nested(fs, buf, li);
    }
    // Huge document: flat list of the top-level symbols from the index.
    let Some(id) = doc_key.and_then(|k| ix.file_id(k)) else {
        return Vec::new();
    };
    let Some(f) = ix.file(id) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for s in ix.syms.range(f.sym_start, f.sym_len) {
        if matches!(
            s.kind(),
            SymKind::Field | SymKind::EnumConst | SymKind::Call
        ) || (s.kind() == SymKind::MacroDecl && !s.def())
        {
            continue;
        }
        let name = ix.name_str(s.name());
        let r = Range::new(
            Position::new(s.line(), s.col()),
            Position::new(s.line(), s.col() + utf16_len(name) as u32),
        );
        out.push(DocumentSymbol {
            name: lossy(name),
            detail: Some(detail(s.kind()).into()),
            kind: s.kind().lsp(),
            tags: None,
            deprecated: None,
            range: r,
            selection_range: r,
            children: None,
        });
        if out.len() >= DOC_SYMBOL_LIMIT {
            break;
        }
    }
    out
}

#[allow(deprecated)]
fn nested(fs: &FileSymbols, buf: &[u8], li: &LineIndex) -> Vec<DocumentSymbol> {
    // Call sites and the secondary arguments of definition macros (the
    // group in `TEST(Group, Name)`) are not part of the outline.
    let mut order: Vec<usize> = (0..fs.syms.len())
        .filter(|&i| {
            let s = &fs.syms[i];
            s.kind != SymKind::Call && (s.kind != SymKind::MacroDecl || s.def)
        })
        .collect();
    order.sort_by_key(|&i| {
        (
            fs.syms[i].full_start,
            std::cmp::Reverse(fs.syms[i].full_end),
            fs.syms[i].start,
        )
    });
    order.truncate(DOC_SYMBOL_LIMIT);
    struct Item {
        sym: DocumentSymbol,
        start: u32,
        end: u32,
        children: Vec<Item>,
    }
    fn finish(it: Item) -> DocumentSymbol {
        let mut s = it.sym;
        if !it.children.is_empty() {
            s.children = Some(it.children.into_iter().map(finish).collect());
        }
        s
    }
    let mut roots: Vec<Item> = Vec::new();
    let mut stack: Vec<Item> = Vec::new();
    for i in order {
        let s = &fs.syms[i];
        let name = fs.name(s);
        let (sl, sc) = (s.line, s.col);
        let sel = Range::new(
            Position::new(sl, sc),
            Position::new(sl, sc + utf16_len(name) as u32),
        );
        let (a, b) = (
            s.full_start as usize,
            (s.full_end as usize).max(s.full_start as usize),
        );
        let (al, ac) = li.position(buf, a);
        let (bl, bc) = li.position(buf, b);
        let mut range = Range::new(Position::new(al, ac), Position::new(bl, bc));
        // selectionRange must be inside range.
        if (range.start.line, range.start.character) > (sel.start.line, sel.start.character) {
            range.start = sel.start;
        }
        if (range.end.line, range.end.character) < (sel.end.line, sel.end.character) {
            range.end = sel.end;
        }
        let item = Item {
            sym: DocumentSymbol {
                name: lossy(name),
                detail: Some(if s.kind == SymKind::MacroDecl {
                    lossy(fs.strings.resolve(s.container))
                } else {
                    detail(s.kind).into()
                }),
                kind: s.kind.lsp(),
                tags: None,
                deprecated: None,
                range,
                selection_range: sel,
                children: None,
            },
            start: s.full_start,
            end: s.full_end,
            children: Vec::new(),
        };
        // Pop items that do not strictly contain this one.
        while let Some(top) = stack.last() {
            let contains = top.start <= item.start
                && item.end <= top.end
                && (top.start, top.end) != (item.start, item.end);
            if contains {
                break;
            }
            let Some(done) = stack.pop() else { break };
            match stack.last_mut() {
                Some(p) => p.children.push(done),
                None => roots.push(done),
            }
        }
        stack.push(item);
    }
    while let Some(done) = stack.pop() {
        match stack.last_mut() {
            Some(p) => p.children.push(done),
            None => roots.push(done),
        }
    }
    roots.into_iter().map(finish).collect()
}

/// Score of `name` for workspace symbol query `q` (lower is better).
fn score(name: &[u8], q: &[u8]) -> Option<u8> {
    if q.is_empty() || name.len() < q.len() {
        return None;
    }
    if name == q {
        return Some(0);
    }
    if name.eq_ignore_ascii_case(q) {
        return Some(1);
    }
    if name[..q.len()].eq_ignore_ascii_case(q) {
        return Some(2);
    }
    if name.windows(q.len()).any(|w| w.eq_ignore_ascii_case(q)) {
        return Some(3);
    }
    // Fuzzy: characters of q in order.
    let mut it = name.iter();
    for &c in q {
        let c = c.to_ascii_lowercase();
        it.by_ref().find(|&&n| n.to_ascii_lowercase() == c)?;
    }
    Some(4)
}

pub fn workspace_symbols(
    ix: &Index,
    query: &str,
    max: usize,
    cancel: &AtomicBool,
) -> Vec<WorkspaceSymbol> {
    let q = query.trim().as_bytes();
    if q.is_empty() {
        return Vec::new();
    }
    // Best `max` names by (score, length, name).
    let mut best: Vec<(u8, usize, u32)> = Vec::new();
    let mut worst: Option<(u8, usize)> = None;
    for id in 1..ix.names.len() as u32 {
        if id % 65536 == 0 && cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let name = ix.name_str(id);
        let Some(sc) = score(name, q) else { continue };
        if best.len() >= max {
            if let Some(w) = worst {
                if (sc, name.len()) >= w {
                    continue;
                }
            }
        }
        if !ix.name_has_live(id) {
            continue;
        }
        best.push((sc, name.len(), id));
        if best.len() >= max * 2 {
            best.sort_unstable();
            best.truncate(max);
            worst = best.last().map(|b| (b.0, b.1));
        }
    }
    best.sort_unstable_by(|a, b| (a.0, a.1, ix.name_str(a.2)).cmp(&(b.0, b.1, ix.name_str(b.2))));
    let mut out = Vec::new();
    'outer: for (_, _, id) in best {
        let syms = ix.lookup_id(id);
        let has_def = |k: SymKind| {
            syms.iter()
                .filter_map(|&i| ix.syms.get(i))
                .any(|s| s.kind() == k && s.def())
        };
        for &i in &syms {
            let Some(s) = ix.syms.get(i) else { continue };
            if s.kind() == SymKind::Call || !s.def() && has_def(s.kind()) {
                continue; // prototypes/externs only when there is no definition
            }
            let Some(f) = ix.file_of(i) else { continue };
            let name = ix.name_str(s.name());
            let Some(l) = loc(
                &path_to_uri(Path::new(&f.path)),
                s.line(),
                s.col(),
                utf16_len(name) as u32,
            ) else {
                continue;
            };
            let container = ix.name_str(s.container());
            out.push(WorkspaceSymbol {
                name: lossy(name),
                kind: s.kind().lsp(),
                tags: None,
                container_name: Some(if container.is_empty() {
                    Path::new(&f.path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                } else {
                    lossy(container)
                }),
                location: OneOf::Left(l),
                data: None,
            });
            if out.len() >= max {
                break 'outer;
            }
        }
    }
    out
}

/// Identifier occurrences of `name` in `text` (comments/strings skipped).
pub fn occurrences(
    text: &[u8],
    name: &[u8],
    keywords: &KeywordSet,
    range: Option<std::ops::Range<usize>>,
) -> Vec<(u32, u32)> {
    let h = hash_bytes(name);
    let mut hits = Vec::new();
    lexer::scan(
        text,
        &ScanOptions {
            keywords,
            chunk_size: 0,
        },
        |id, ih, start, _| {
            if ih == h && id == name && range.as_ref().is_none_or(|r| r.contains(&start)) {
                hits.push(start);
            }
        },
    );
    if hits.is_empty() {
        return Vec::new();
    }
    let li = LineIndex::new(text);
    hits.into_iter().map(|s| li.position(text, s)).collect()
}

/// Whether `path` may be read: a regular file (not a symlink), not larger
/// than `max`, whose real path is inside one of the (canonical) `roots`.
/// Checked right before every read: the file may have changed since it was
/// indexed.
pub fn file_readable(path: &Path, roots: &[String], max: u64) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_file() && m.len() <= max => {}
        _ => return false,
    }
    crate::indexer::canonical_key(path)
        .is_some_and(|k| roots.iter().any(|r| crate::uri::is_within_native(&k, r)))
}

/// Canonical keys of the workspace folders.
pub fn canonical_roots(roots: &[std::path::PathBuf]) -> Vec<String> {
    roots
        .iter()
        .filter_map(|r| crate::indexer::canonical_key(r))
        .collect()
}

/// Input for a references search, prepared on the main thread.
pub struct RefJob {
    pub name: Vec<u8>,
    pub include_declaration: bool,
    pub max: usize,
    /// (uri, text) of the open document, searched first.
    pub current: Option<(String, std::sync::Arc<String>)>,
    /// Restrict the search to this byte range of the current document
    /// (local variable) and skip all other files.
    pub local_range: Option<std::ops::Range<usize>>,
    pub current_key: Option<String>,
    pub current_dir: Option<String>,
    /// Other open documents (key -> (uri, text)): searched in their live state.
    pub open: Vec<(String, String, std::sync::Arc<String>)>,
    /// Workspace folders: files are only read when really inside one.
    pub roots: Vec<std::path::PathBuf>,
}

pub fn references(
    job: RefJob,
    ix_lock: &std::sync::RwLock<Index>,
    keywords: &KeywordSet,
    max_file_size: u64,
    cancel: &AtomicBool,
) -> Vec<Location> {
    let mut out: Vec<Location> = Vec::new();
    if let Some((uri, text)) = &job.current {
        for (l, c) in occurrences(
            text.as_bytes(),
            &job.name,
            keywords,
            job.local_range.clone(),
        ) {
            out.extend(loc(uri, l, c, utf16_len(&job.name) as u32));
        }
    }
    if job.local_range.is_some() {
        out.truncate(job.max);
        return out;
    }
    // Candidate files (bloom filter), best first.
    let h = hash_bytes(&job.name);
    let (mut files, decls) = {
        let ix = match ix_lock.read() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let dir_id = job
            .current_dir
            .as_deref()
            .and_then(|d| ix.dirs.get(d.as_bytes()));
        let files: Vec<(bool, bool, String, String)> = ix
            .live_files()
            .filter(|(_, f)| {
                Some(f.key.as_str()) != job.current_key.as_deref() && f.bloom.may_contain(h)
            })
            .map(|(_, f)| {
                (
                    Some(f.dir) != dir_id,
                    f.deprioritized,
                    f.path.clone(),
                    f.key.clone(),
                )
            })
            .collect();
        // Declaration sites, to honour includeDeclaration = false.
        let decls: std::collections::HashSet<(String, u32, u32)> = if job.include_declaration {
            Default::default()
        } else {
            ix.lookup(&job.name)
                .into_iter()
                .filter_map(|i| Some((ix.syms.get(i)?, ix.file_of(i)?)))
                .filter(|(s, _)| s.kind() != SymKind::Call)
                .map(|(s, f)| (f.key.clone(), s.line(), s.col()))
                .collect()
        };
        (files, decls)
    };
    files.sort();
    let roots = canonical_roots(&job.roots);
    if !job.include_declaration {
        if let Some(k) = &job.current_key {
            out.retain(|l| {
                !decls.contains(&(k.clone(), l.range.start.line, l.range.start.character))
            });
        }
    }
    for (_, _, path, key) in files {
        if out.len() >= job.max || cancel.load(Ordering::Relaxed) {
            break;
        }
        let open = job.open.iter().find(|o| o.0 == key);
        let owned;
        let (bytes, uri): (&[u8], String) = match open {
            Some((_, uri, t)) => (t.as_bytes(), uri.clone()),
            None => {
                if !file_readable(Path::new(&path), &roots, max_file_size) {
                    continue;
                }
                owned = match std::fs::read(&path) {
                    Ok(b) => b,
                    Err(_) => continue,
                };
                (&owned[..], path_to_uri(Path::new(&path)))
            }
        };
        for (l, c) in occurrences(bytes, &job.name, keywords, None) {
            if !job.include_declaration && decls.contains(&(key.clone(), l, c)) {
                continue;
            }
            out.extend(loc(&uri, l, c, utf16_len(&job.name) as u32));
            if out.len() >= job.max {
                break;
            }
        }
    }
    out.truncate(job.max);
    out
}

/// C/C++ keywords and directive names: never looked up by the fallback.
const KEYWORDS: &[&str] = &[
    "alignas",
    "alignof",
    "asm",
    "auto",
    "bool",
    "break",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "constexpr",
    "const_cast",
    "continue",
    "decltype",
    "default",
    "define",
    "defined",
    "delete",
    "do",
    "double",
    "dynamic_cast",
    "elif",
    "else",
    "endif",
    "enum",
    "error",
    "explicit",
    "export",
    "extern",
    "false",
    "float",
    "for",
    "friend",
    "goto",
    "if",
    "ifdef",
    "ifndef",
    "include",
    "inline",
    "int",
    "long",
    "mutable",
    "namespace",
    "new",
    "noexcept",
    "nullptr",
    "operator",
    "pragma",
    "private",
    "protected",
    "public",
    "register",
    "reinterpret_cast",
    "restrict",
    "return",
    "short",
    "signed",
    "sizeof",
    "static",
    "static_assert",
    "static_cast",
    "struct",
    "switch",
    "template",
    "this",
    "throw",
    "true",
    "try",
    "typedef",
    "typeid",
    "typename",
    "undef",
    "union",
    "unsigned",
    "using",
    "virtual",
    "void",
    "volatile",
    "while",
    "_Bool",
    "_Complex",
    "_Static_assert",
    "_Alignas",
    "_Alignof",
    "_Noreturn",
    "_Thread_local",
    "_Generic",
    "_Atomic",
];

pub fn is_keyword(name: &[u8]) -> bool {
    KEYWORDS.iter().any(|k| k.as_bytes() == name)
}

/// Whether an identifier of code (not of a comment or a string) starts at
/// byte `at` of `text`.
pub fn is_code_identifier(text: &[u8], at: usize, keywords: &KeywordSet) -> bool {
    let mut found = false;
    lexer::scan(
        text,
        &ScanOptions {
            keywords,
            chunk_size: 0,
        },
        |_, _, start, _| found |= start == at,
    );
    found
}

/// Fallback when Go to Definition finds nothing: top-level occurrences of
/// the name (brace depth 0), lines that start with a definition macro first.
pub struct FallbackJob {
    pub name: Vec<u8>,
    /// (uri, text) of the open document, searched first.
    pub current: Option<(String, std::sync::Arc<String>)>,
    pub current_key: Option<String>,
    pub current_dir: Option<String>,
    pub open: Vec<(String, String, std::sync::Arc<String>)>,
    pub roots: Vec<std::path::PathBuf>,
    pub def_macros: Vec<Box<[u8]>>,
}

pub const FALLBACK_MAX_RESULTS: usize = 20;
/// Work limits of one fallback search.
const FALLBACK_MAX_FILES: usize = 200;
/// Stop when this many files had no top-level occurrence at all (a name
/// used everywhere inside functions, defined by the build system).
const FALLBACK_GIVE_UP_FILES: usize = 64;
const FALLBACK_BUDGET: std::time::Duration = std::time::Duration::from_millis(20);

/// Top-level occurrences of `name` in `text`: (line, column, class) where
/// class 0 = the line starts with a definition macro, 1 = other code,
/// 2 = preprocessor line.
fn top_level_hits(
    text: &[u8],
    name: &[u8],
    keywords: &KeywordSet,
    def_macros: &[Box<[u8]>],
) -> Vec<(u32, u32, u8)> {
    let h = hash_bytes(name);
    let mut hits = Vec::new();
    lexer::scan(
        text,
        &ScanOptions {
            keywords,
            chunk_size: 0,
        },
        |id, ih, start, depth| {
            if depth == 0 && ih == h && id == name {
                hits.push(start);
            }
        },
    );
    if hits.is_empty() {
        return Vec::new();
    }
    let li = LineIndex::new(text);
    hits.into_iter()
        .map(|s| {
            let (l, c) = li.position(text, s);
            let ls = li.line_start(l as usize);
            let line = &text[ls..li.line_end(text, l as usize)];
            let t = line.trim_ascii_start();
            let first: &[u8] = &t[..t
                .iter()
                .position(|&b| !crate::text::is_ident_char(b))
                .unwrap_or(t.len())];
            let class = if t.starts_with(b"#") {
                2
            } else if def_macros.iter().any(|m| &**m == first) {
                0
            } else {
                1
            };
            (l, c, class)
        })
        .collect()
}

pub fn fallback_definitions(
    job: FallbackJob,
    ix_lock: &std::sync::RwLock<Index>,
    keywords: &KeywordSet,
    max_file_size: u64,
    cancel: &AtomicBool,
) -> Vec<Location> {
    let name = &job.name;
    if name.is_empty() || !crate::text::is_ident_start(name[0]) || is_keyword(name) {
        return Vec::new();
    }
    let started = std::time::Instant::now();
    let len = utf16_len(name) as u32;
    // (class, file order, line, col, uri)
    let mut found: Vec<(u8, usize, u32, u32, String)> = Vec::new();
    if let Some((uri, text)) = &job.current {
        for (l, c, k) in top_level_hits(text.as_bytes(), name, keywords, &job.def_macros) {
            found.push((k, 0, l, c, uri.clone()));
        }
    }
    let h = hash_bytes(name);
    let mut files: Vec<(bool, bool, String, String)> = {
        let ix = match ix_lock.read() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let dir_id = job
            .current_dir
            .as_deref()
            .and_then(|d| ix.dirs.get(d.as_bytes()));
        ix.live_files()
            .filter(|(_, f)| {
                Some(f.key.as_str()) != job.current_key.as_deref() && f.bloom.may_contain(h)
            })
            .map(|(_, f)| {
                (
                    Some(f.dir) != dir_id,
                    f.deprioritized,
                    f.path.clone(),
                    f.key.clone(),
                )
            })
            .collect()
    };
    files.sort();
    let roots = canonical_roots(&job.roots);
    for (order, (_, _, path, key)) in files.into_iter().enumerate() {
        let best_found = found.iter().filter(|f| f.0 == 0).count();
        if best_found >= FALLBACK_MAX_RESULTS
            || order >= FALLBACK_MAX_FILES
            || (order >= FALLBACK_GIVE_UP_FILES && found.is_empty())
            || started.elapsed() > FALLBACK_BUDGET
            || cancel.load(Ordering::Relaxed)
        {
            break;
        }
        let owned;
        let (bytes, uri): (&[u8], String) = match job.open.iter().find(|o| o.0 == key) {
            Some((_, uri, t)) => (t.as_bytes(), uri.clone()),
            None => {
                if !file_readable(Path::new(&path), &roots, max_file_size) {
                    continue;
                }
                owned = match std::fs::read(&path) {
                    Ok(b) => b,
                    Err(_) => continue,
                };
                (&owned[..], path_to_uri(Path::new(&path)))
            }
        };
        for (l, c, k) in top_level_hits(bytes, name, keywords, &job.def_macros) {
            found.push((k, order + 1, l, c, uri.clone()));
        }
    }
    found.sort_by_key(|a| (a.0, a.1, a.2, a.3));
    found
        .into_iter()
        .take(FALLBACK_MAX_RESULTS)
        .filter_map(|(_, _, l, c, uri)| loc(&uri, l, c, len))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_hits_are_top_level_and_classified() {
        let kw = KeywordSet::default();
        let m: Vec<Box<[u8]>> = vec![b"DECLARE_IT"[..].into()];
        let t = b"DECLARE_IT(Foo);\nint x = Foo;\nvoid f(void) { Foo(); }\n#ifdef Foo\n#endif\n";
        assert_eq!(
            top_level_hits(t, b"Foo", &kw, &m),
            vec![(0, 11, 0), (1, 8, 1), (3, 7, 2)]
        );
        assert!(is_keyword(b"return") && !is_keyword(b"Foo"));
        let t = b"int a; /* b */ char *s = \"c\"; d;";
        let at = |w: &[u8]| t.windows(w.len()).position(|x| x == w).unwrap();
        assert!(is_code_identifier(t, at(b"a"), &kw));
        assert!(is_code_identifier(t, at(b"d;"), &kw));
        assert!(!is_code_identifier(t, at(b"b "), &kw));
        assert!(!is_code_identifier(t, at(b"c\""), &kw));
    }

    #[test]
    fn scoring() {
        assert_eq!(score(b"Can_Init", b"Can_Init"), Some(0));
        assert_eq!(score(b"CAN_INIT", b"can_init"), Some(1));
        assert_eq!(score(b"Can_InitController", b"can_init"), Some(2));
        assert_eq!(score(b"xCan_Init", b"can_init"), Some(3));
        assert_eq!(score(b"Can_Initialize", b"cinz"), Some(4));
        assert_eq!(score(b"Lin_Init", b"can"), None);
    }

    #[test]
    fn occurrences_skip_comments() {
        let kw = KeywordSet::default();
        let t = b"int foo; // foo\n/* foo */ x = foo + \"foo\" + foo_bar;";
        assert_eq!(occurrences(t, b"foo", &kw, None), vec![(0, 4), (1, 14)]);
    }
}
