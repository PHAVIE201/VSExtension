//! Symbol extraction: tree-sitter for declarations, the lexer for macros.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tree_sitter::{Node, ParseOptions, Parser, Tree};

use crate::compact::{self, Compact};
use crate::dialect::{self, FnHead};
use crate::hash::BuildIdHasher;
use crate::lexer::{self, KeywordSet, MacroDef};
use crate::symbols::{Bloom, Interner, SymKind};
use crate::text::LineIndex;

/// Files larger than this are parsed in top-level chunks.
pub const CHUNK_THRESHOLD: usize = 2 * 1024 * 1024;
/// Target chunk size for huge files.
pub const CHUNK_SIZE: usize = 512 * 1024;
/// The same for open documents, where requests parse one chunk again.
pub const DOC_CHUNK_SIZE: usize = 16 * 1024;
/// A single tree-sitter parse may not take longer than this. (Text that is no
/// code at all can take the parser quadratic time or worse.)
const PARSE_TIMEOUT: Duration = Duration::from_secs(30);
/// The same for open documents, which requests wait for.
const DOC_PARSE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_DEPTH: usize = 256;
/// Limit on nested struct/union/enum bodies (they recurse through several
/// functions and restart `depth`): a stack overflow cannot be caught.
const MAX_NEST: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    C,
    Cpp,
    /// `.h` and `.inc`: C++ if the file uses it, else C.
    Header,
}

pub fn lang_for_path(path: &str) -> Lang {
    let ext = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" | "ipp" | "tpp" | "inl" => {
            Lang::Cpp
        }
        "h" | "inc" => Lang::Header,
        _ => Lang::C,
    }
}

/// A symbol found in one file. Strings are ids in the file's own interner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSym {
    pub name: u32,
    pub kind: SymKind,
    pub def: bool,
    pub line: u32,
    pub col: u32,
    /// Struct/union/class/enum that contains a field / enum constant /
    /// method (0 = none).
    pub container: u32,
    /// Type name of a variable / field / typedef / function return value or
    /// a macro's type hint (0 = unknown).
    pub ty: u32,
    /// Byte offset of the name and of the whole construct.
    pub start: u32,
    pub full_start: u32,
    pub full_end: u32,
    /// Declared inside a function body.
    pub local: bool,
}

#[derive(Debug, Default)]
pub struct FileSymbols {
    pub strings: Interner,
    pub syms: Vec<RawSym>,
}

impl FileSymbols {
    pub fn name(&self, s: &RawSym) -> &[u8] {
        self.strings.resolve(s.name)
    }
}

/// Most call sites kept per (caller, callee) pair in one function.
pub const MAX_SITES_PER_CALLEE: u8 = 4;

#[derive(Debug, Clone)]
pub struct ExtractOptions {
    pub keywords: KeywordSet,
    pub cpp_parser: bool,
    /// Names of definition-like macros (`TEST`, `TEST_GROUP`, ...).
    pub def_macros: Vec<Box<[u8]>>,
    /// Treat any top-level `IDENT(a, b) { ... }` as a definition macro.
    pub macro_heuristic: bool,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        ExtractOptions {
            keywords: KeywordSet::default(),
            cpp_parser: true,
            def_macros: crate::config::DEFAULT_DEFINITION_MACROS
                .iter()
                .map(|m| m.as_bytes().into())
                .collect(),
            macro_heuristic: true,
        }
    }
}

impl ExtractOptions {
    pub fn is_def_macro(&self, name: &[u8]) -> bool {
        self.def_macros.iter().any(|m| &**m == name)
    }
}

/// tree-sitter parsers, one set per thread.
pub struct Parsers {
    timeout: Duration,
    c: Parser,
    #[cfg(feature = "cpp")]
    cpp: Option<Parser>,
}

impl Default for Parsers {
    fn default() -> Self {
        Self::new()
    }
}

impl Parsers {
    pub fn new() -> Self {
        let mut c = Parser::new();
        // A grammar/ABI mismatch is a build problem; there is nothing to
        // recover at runtime, parsing then simply yields no tree.
        let _ = c.set_language(&tree_sitter_c::LANGUAGE.into());
        Parsers {
            timeout: PARSE_TIMEOUT,
            c,
            #[cfg(feature = "cpp")]
            cpp: None,
        }
    }

    pub fn for_documents() -> Self {
        Parsers {
            timeout: DOC_PARSE_TIMEOUT,
            ..Self::new()
        }
    }

    fn get(&mut self, lang: Lang, opts: &ExtractOptions) -> (&mut Parser, bool) {
        #[cfg(feature = "cpp")]
        if lang == Lang::Cpp && opts.cpp_parser {
            let p = self.cpp.get_or_insert_with(|| {
                let mut p = Parser::new();
                let _ = p.set_language(&tree_sitter_cpp::LANGUAGE.into());
                p
            });
            return (p, true);
        }
        let _ = (lang, opts);
        (&mut self.c, false)
    }

    /// Parse `text` (already neutralized). `None` on timeout/cancel.
    pub fn parse(
        &mut self,
        text: &[u8],
        lang: Lang,
        opts: &ExtractOptions,
        cancel: &AtomicBool,
    ) -> Option<(Tree, bool)> {
        let timeout = self.timeout;
        let (p, cpp) = self.get(lang, opts);
        let started = Instant::now();
        let mut progress = |_: &tree_sitter::ParseState| -> bool {
            cancel.load(Ordering::Relaxed) || started.elapsed() > timeout
        };
        let len = text.len();
        let mut input = |i: usize, _| -> &[u8] {
            if i < len {
                &text[i..]
            } else {
                &[]
            }
        };
        let tree = p.parse_with_options(
            &mut input,
            None,
            Some(ParseOptions::new().progress_callback(&mut progress)),
        );
        p.reset();
        tree.map(|t| (t, cpp))
    }
}

/// Result of extracting one file.
pub struct Extracted {
    /// Language the file was parsed as: `C` or `Cpp`.
    pub lang: Lang,
    pub symbols: FileSymbols,
    pub bloom: Bloom,
    /// Syntax tree of the whole file (only when requested and the file was
    /// parsed in one piece).
    pub tree: Option<Tree>,
    /// Chunk start offsets (empty unless the file was chunked).
    pub boundaries: Vec<usize>,
    /// `#include` path ranges.
    pub includes: Vec<Range<usize>>,
    /// Some chunk could not be parsed (timeout / cancel): only macros and
    /// the other chunks are present.
    pub incomplete: bool,
}

/// What the lexical passes found in a file.
pub struct Prepared {
    /// `C` or `Cpp`.
    pub lang: Lang,
    pub includes: Vec<Range<usize>>,
    pub boundaries: Vec<usize>,
    pub functions: Vec<FnHead>,
}

/// Make `buf` digestible for tree-sitter, in place: no byte moves, only
/// ASCII characters other than line breaks are overwritten. `on_ident` gets
/// the hash of every identifier and `on_macros` every `#define`, both of the
/// original text. `chunk_size`: distance of the boundaries in huge files.
pub fn prepare(
    buf: &mut [u8],
    lang: Lang,
    opts: &ExtractOptions,
    chunk_size: usize,
    mut on_ident: impl FnMut(u64),
    on_macros: impl FnOnce(&[u8], &[MacroDef]),
) -> Prepared {
    let chunk_size = if buf.len() > CHUNK_THRESHOLD {
        chunk_size
    } else {
        0
    };
    let scan = lexer::scan(buf, &opts.keywords, |_, h, _, _| on_ident(h));
    on_macros(buf, &scan.macros);
    lexer::apply_edits(buf, &scan.edits);
    let lang = match lang {
        Lang::Header if scan.cpp && opts.cpp_parser => Lang::Cpp,
        Lang::Header => Lang::C,
        _ => lang,
    };
    let d = dialect::analyze(buf, lang == Lang::Cpp, chunk_size);
    lexer::apply_edits(buf, &d.edits);
    Prepared {
        lang,
        includes: scan.includes,
        boundaries: d.boundaries,
        functions: d.functions,
    }
}

/// Neutralize `buf` in place and extract its symbols.
pub fn extract(
    buf: &mut [u8],
    lang: Lang,
    parsers: &mut Parsers,
    opts: &ExtractOptions,
    cancel: &AtomicBool,
    want_bloom: bool,
) -> Extracted {
    extract_with(buf, lang, parsers, opts, cancel, want_bloom, false)
}

/// Like [`extract`], optionally keeping the syntax tree.
pub fn extract_with(
    buf: &mut [u8],
    lang: Lang,
    parsers: &mut Parsers,
    opts: &ExtractOptions,
    cancel: &AtomicBool,
    want_bloom: bool,
    keep_tree: bool,
) -> Extracted {
    let mut ids: hashbrown::HashSet<u64, BuildIdHasher> =
        hashbrown::HashSet::with_hasher(BuildIdHasher);
    let li = LineIndex::new(buf);
    let mut out = FileSymbols::default();
    let scan = prepare(
        buf,
        lang,
        opts,
        if keep_tree {
            DOC_CHUNK_SIZE
        } else {
            CHUNK_SIZE
        },
        |h| {
            if want_bloom {
                ids.insert(h);
            }
        },
        |raw, macros| add_macros(&mut out, raw, &li, macros),
    );
    let lang = scan.lang;
    let bloom = Bloom::from_hashes(ids.iter());
    drop(ids);

    let mut incomplete = false;
    let mut kept = None;
    let mut starts = vec![0usize];
    starts.extend(scan.boundaries.iter().copied());
    for (k, &s) in starts.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            incomplete = true;
            break;
        }
        let e = starts.get(k + 1).copied().unwrap_or(buf.len());
        let chunk = &buf[s..e];
        let short = (!keep_tree).then(|| {
            let first = scan.functions.partition_point(|f| f.end <= s);
            let functions = (lang != Lang::Cpp).then(|| &scan.functions[first..]);
            compact::compact(chunk, functions, s)
        });
        let chunk = short.as_ref().map_or(chunk, |c| &c.text);
        match parsers.parse(chunk, lang, opts, cancel) {
            Some((tree, cpp)) => {
                let mut w = Walker {
                    src: chunk,
                    base: s,
                    short: short.as_ref(),
                    full: buf,
                    li: &li,
                    out: &mut out,
                    cpp,
                    nest: 0,
                    local: false,
                    opts,
                };
                w.top(tree.root_node(), 0, 0);
                if keep_tree && starts.len() == 1 {
                    kept = Some(tree);
                }
            }
            None => incomplete = true,
        }
    }
    if !incomplete {
        add_lost_functions(&mut out, buf, &li, &scan.functions);
    }
    Extracted {
        lang,
        symbols: out,
        bloom,
        incomplete,
        tree: kept,
        boundaries: scan.boundaries,
        includes: scan.includes,
    }
}

/// First byte of the type hint of a macro whose value is (a member of) its
/// k-th argument: `#0`. No identifier starts with it.
pub const PARAM_HINT: u8 = b'#';

fn add_macros(out: &mut FileSymbols, raw: &[u8], li: &LineIndex, macros: &[MacroDef]) {
    let mut chain = Vec::new();
    for m in macros {
        let name = out.strings.intern(&raw[m.name.clone()]);
        let ty = match (&m.ty, m.param) {
            // The argument decides (`resolve::Resolver::call_types`).
            (Some(_), Some(k)) => out.strings.intern(&[PARAM_HINT, b'0' + k]),
            (Some(r), None) => out.strings.intern(&raw[r.clone()]),
            (None, _) => 0,
        };
        // The members in the place of the container: together with the type
        // they would be one more string for every register macro.
        chain.clear();
        for f in &m.fields {
            chain.push(b'.');
            chain.extend_from_slice(&raw[f.clone()]);
        }
        let members = out.strings.intern(&chain);
        let (line, col) = li.position(raw, m.name.start);
        out.syms.push(RawSym {
            name,
            kind: if m.function_like {
                SymKind::MacroFn
            } else {
                SymKind::Macro
            },
            def: true,
            line,
            col,
            container: members,
            ty,
            start: m.name.start as u32,
            full_start: li.line_start(line as usize) as u32,
            full_end: li.line_end(raw, line as usize) as u32,
            local: false,
        });
    }
}

/// Functions whose body the parser could not make sense of: the header found
/// by the lexical pass is enough for a symbol.
fn add_lost_functions(out: &mut FileSymbols, buf: &[u8], li: &LineIndex, heads: &[FnHead]) {
    if heads.is_empty() {
        return;
    }
    let mut lost: hashbrown::HashSet<u32, BuildIdHasher> =
        heads.iter().map(|h| h.name.start as u32).collect();
    for s in &out.syms {
        if s.def && matches!(s.kind, SymKind::Function | SymKind::MacroDecl) {
            lost.remove(&s.start);
        }
    }
    if lost.is_empty() {
        return;
    }
    // The parser may have taken the header for a prototype.
    out.syms
        .retain(|s| s.kind == SymKind::Call || !lost.contains(&s.start));
    for h in heads {
        let start = h.name.start as u32;
        if !lost.contains(&start) {
            continue;
        }
        let name = match &h.text {
            Some(t) => out.strings.intern(t),
            None => out.strings.intern(&buf[h.name.clone()]),
        };
        let (line, col) = li.position(buf, h.name.start);
        out.syms.push(RawSym {
            name,
            kind: SymKind::Function,
            def: true,
            line,
            col,
            container: 0,
            ty: 0,
            start,
            full_start: h.start as u32,
            full_end: h.end as u32,
            local: false,
        });
    }
}

struct Walker<'a> {
    src: &'a [u8],
    base: usize,
    /// `src` is the short form of the text at `base`.
    short: Option<&'a Compact>,
    full: &'a [u8],
    li: &'a LineIndex,
    out: &'a mut FileSymbols,
    cpp: bool,
    nest: usize,
    /// Inside a function body.
    local: bool,
    opts: &'a ExtractOptions,
}

fn named_children<'t>(n: Node<'t>) -> impl Iterator<Item = Node<'t>> {
    (0..n.named_child_count()).filter_map(move |i| n.named_child(i))
}

/// The same for nodes with very many children.
fn all_named_children<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    n.named_children(&mut n.walk()).collect()
}

/// What a node in a function body means for the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum InBody {
    #[default]
    Other,
    /// What contains statements.
    Block,
    Declaration,
    Type,
    Call,
}

/// `InBody` for every kind id of the grammar of `node` (comparing the names
/// at every node is slow).
fn kinds_in_bodies(node: Node, cpp: bool) -> &'static [InBody] {
    static KINDS: [OnceLock<Vec<InBody>>; 2] = [OnceLock::new(), OnceLock::new()];
    KINDS[cpp as usize].get_or_init(|| {
        let grammar = node.language();
        (0..grammar.node_kind_count())
            .map(|id| match grammar.node_kind_for_id(id as u16) {
                Some("type_definition" | "declaration") => InBody::Declaration,
                Some(
                    "struct_specifier" | "union_specifier" | "enum_specifier" | "class_specifier",
                ) => InBody::Type,
                Some("call_expression") => InBody::Call,
                Some("compound_statement" | "case_statement") => InBody::Block,
                Some(kind) if kind.starts_with("preproc_") => InBody::Block,
                _ => InBody::Other,
            })
            .collect()
    })
}

/// The call that a statement (or what is left of it) consists of.
pub(crate) fn call_in<'t>(stmt: Node<'t>) -> Option<Node<'t>> {
    let call = match stmt.kind() {
        "expression_statement" => named_children(stmt).next()?,
        _ => stmt,
    };
    (call.kind() == "call_expression").then_some(call)
}

fn fields<'t>(n: Node<'t>, field: &'static str) -> Vec<Node<'t>> {
    let mut c = n.walk();
    n.children_by_field_name(field, &mut c).collect()
}

/// The identifier a declarator declares, and whether it declares a function.
pub fn declarator_name(mut n: Node) -> Option<(Node, bool, Option<Node>)> {
    let mut is_fn = false;
    let mut scope = None;
    for _ in 0..64 {
        match n.kind() {
            "identifier" | "field_identifier" | "type_identifier" | "primitive_type" => {
                return Some((n, is_fn, scope));
            }
            // The declarator next to the name decides: `void (*fp)(int)` is a
            // pointer, `int *f(void)` and `int (f)(void)` are functions.
            "function_declarator" => {
                is_fn = true;
                n = n.child_by_field_name("declarator")?;
            }
            "qualified_identifier" => {
                scope = n.child_by_field_name("scope");
                n = n.child_by_field_name("name")?;
            }
            "template_function" | "template_type" => n = n.child_by_field_name("name")?,
            "pointer_declarator"
            | "array_declarator"
            | "init_declarator"
            | "attributed_declarator"
            | "reference_declarator"
            | "parenthesized_declarator" => {
                is_fn &= n.kind() == "parenthesized_declarator";
                n = match n.child_by_field_name("declarator") {
                    Some(d) => d,
                    None => named_children(n).find(|c| {
                        c.kind().contains("declarator") || c.kind().ends_with("identifier")
                    })?,
                };
            }
            _ => return None,
        }
    }
    None
}

impl<'a> Walker<'a> {
    fn text(&self, n: Node) -> &'a [u8] {
        let r = n.byte_range();
        &self.src[r.start.min(self.src.len())..r.end.min(self.src.len())]
    }

    fn intern(&mut self, b: &[u8]) -> u32 {
        self.out.strings.intern(b)
    }

    fn emit(
        &mut self,
        name: Node,
        kind: SymKind,
        def: bool,
        container: u32,
        ty: u32,
        full: Node,
    ) -> u32 {
        let (fs, fe) = (full.start_byte(), full.end_byte());
        self.emit_span(name, kind, def, container, ty, fs, fe)
    }

    /// Like `emit`, with the construct given as a byte range of the chunk.
    #[allow(clippy::too_many_arguments)]
    fn emit_span(
        &mut self,
        name: Node,
        kind: SymKind,
        def: bool,
        container: u32,
        ty: u32,
        full_start: usize,
        full_end: usize,
    ) -> u32 {
        let text = self.text(name);
        if text.is_empty() || !crate::text::is_ident_start(text[0]) {
            return 0;
        }
        let name_id = self.intern(text);
        let origin = |at: usize| self.base + self.short.map_or(at, |c| c.origin(at));
        let origin_end = |at: usize| self.base + self.short.map_or(at, |c| c.origin_end(at));
        let start = origin(name.start_byte());
        let (line, col) = self.li.position(self.full, start);
        self.out.syms.push(RawSym {
            name: name_id,
            kind,
            def,
            line,
            col,
            container,
            ty,
            start: start as u32,
            full_start: origin(full_start) as u32,
            full_end: origin_end(full_end) as u32,
            local: self.local,
        });
        name_id
    }

    /// Name of a type node (struct tag, typedef name, ...), interned.
    fn type_name(&mut self, t: Node) -> u32 {
        match t.kind() {
            "struct_specifier" | "union_specifier" | "enum_specifier" | "class_specifier" => {
                match t.child_by_field_name("name") {
                    Some(n) => self.type_name(n),
                    None => 0,
                }
            }
            "type_identifier" => {
                let b = self.text(t);
                self.intern(b)
            }
            "qualified_identifier" | "template_type" => match t.child_by_field_name("name") {
                Some(n) => self.type_name(n),
                None => 0,
            },
            _ => 0,
        }
    }

    fn top(&mut self, node: Node, container: u32, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let kids = all_named_children(node);
        for (i, child) in kids.iter().copied().enumerate() {
            match child.kind() {
                "function_definition" => {
                    if container != 0 || !self.macro_function_def(child) {
                        self.function_def(child, container)
                    }
                }
                // Without `;` only the call may be left.
                "expression_statement" | "call_expression" => {
                    let body = kids[i + 1..]
                        .iter()
                        .copied()
                        .chain(node.next_named_sibling().filter(|_| node.is_error()))
                        .find(|n| n.kind() != "comment")
                        .filter(|n| n.kind() == "compound_statement");
                    self.macro_statement(child, body);
                }
                "declaration" | "field_declaration" => self.declaration(child, container),
                "type_definition" | "alias_declaration" => self.typedef(child, container),
                "struct_specifier" | "union_specifier" | "enum_specifier" | "class_specifier" => {
                    self.type_spec(child, None, container, true);
                }
                "namespace_definition" => {
                    let ns = match child.child_by_field_name("name") {
                        Some(n)
                            if n.kind() == "namespace_identifier" || n.kind() == "identifier" =>
                        {
                            self.emit(n, SymKind::Namespace, true, 0, 0, child)
                        }
                        _ => 0,
                    };
                    let _ = ns;
                    if let Some(b) = child.child_by_field_name("body") {
                        self.top(b, container, depth + 1);
                    }
                }
                "function_declarator" if node.kind() == "ERROR" => {
                    // Broken function header: still record the function.
                    let def = kids
                        .get(i + 1)
                        .is_some_and(|n| n.kind() == "compound_statement");
                    if let Some((name, true, _)) = declarator_name(child) {
                        self.emit(name, SymKind::Function, def, container, 0, child);
                    }
                }
                "preproc_if"
                | "preproc_ifdef"
                | "preproc_else"
                | "preproc_elif"
                | "preproc_elifdef"
                | "linkage_specification"
                | "declaration_list"
                | "ERROR"
                | "template_declaration"
                | "export_declaration" => self.top(child, container, depth + 1),
                _ => {}
            }
        }
    }

    fn function_def(&mut self, node: Node, container: u32) {
        let ty = node
            .child_by_field_name("type")
            .map(|t| self.type_name(t))
            .unwrap_or(0);
        let decl = node.child_by_field_name("declarator");
        let found = decl.and_then(declarator_name).or_else(|| {
            // Header split by unknown macros: look for a function declarator.
            named_children(node)
                .filter(|c| c.kind() != "compound_statement")
                .find_map(|c| find_function_declarator(c, 0))
                .and_then(declarator_name)
        });
        if let Some((name, _, scope)) = found {
            if name.kind() == "primitive_type" {
                return;
            }
            let cont = match scope {
                Some(s) => self.type_name_any(s),
                None => container,
            };
            let id = self.emit(name, SymKind::Function, true, cont, ty, node);
            if let Some(body) = node.child_by_field_name("body") {
                self.calls(body, id);
            }
        }
    }

    /// Record what a function body contributes to the index: the calls
    /// `f(...)` (callee is a plain identifier) as `Call` symbols of `caller`
    /// (calls through pointers or fields are ignored), and the types declared
    /// inside (enum constants, fields, typedefs).
    fn calls(&mut self, body: Node, caller: u32) {
        if caller == 0 {
            return;
        }
        let kinds = kinds_in_bodies(body, self.cpp);
        let mut seen: Vec<(u32, u8)> = Vec::new();
        // The nodes around the current one (`Node::parent` starts at the root
        // every time).
        let mut around: Vec<InBody> = Vec::new();
        let mut cur = body.walk();
        let mut steps = 0usize;
        'walk: loop {
            let n = cur.node();
            steps += 1;
            let what = kinds.get(n.kind_id() as usize).copied().unwrap_or_default();
            let types = match what {
                InBody::Declaration => true,
                // `enum { A, B };` without a declarator.
                InBody::Type => around.last() == Some(&InBody::Block),
                _ => false,
            };
            if types && self.nest < MAX_NEST {
                self.nest += 1;
                self.local = true;
                self.local_types(n);
                self.local = false;
                self.nest -= 1;
            } else if what == InBody::Call {
                if let Some(f) = n.child_by_field_name("function") {
                    if f.kind() == "identifier" {
                        let callee = self.intern(self.text(f));
                        let slot = match seen.iter_mut().find(|e| e.0 == callee) {
                            Some(e) => e,
                            None => {
                                seen.push((callee, 0));
                                let last = seen.len() - 1;
                                &mut seen[last]
                            }
                        };
                        if slot.1 < MAX_SITES_PER_CALLEE {
                            slot.1 += 1;
                            self.emit(f, SymKind::Call, false, caller, 0, f);
                        }
                    }
                }
            }
            if steps < 1_000_000 && cur.goto_first_child() {
                around.push(what);
                continue;
            }
            loop {
                if cur.node() == body {
                    break 'walk;
                }
                if cur.goto_next_sibling() {
                    continue 'walk;
                }
                if !cur.goto_parent() {
                    break 'walk;
                }
                around.pop();
            }
        }
    }

    /// `enum { A, B };`, `typedef struct { ... } T;` or
    /// `static const struct { ... } table[] = ...;` in a function body. The
    /// variables themselves are local and not indexed.
    fn local_types(&mut self, node: Node) {
        let t = match node.kind() {
            "type_definition" => return self.typedef(node, 0),
            "declaration" => node.child_by_field_name("type"),
            _ => Some(node),
        };
        let Some(t) = t else { return };
        if t.child_by_field_name("body").is_none() {
            return;
        }
        let first = node
            .child_by_field_name("declarator")
            .and_then(declarator_name)
            .map(|(n, _, _)| self.text(n).to_vec());
        self.type_spec(t, first.as_deref(), 0, false);
    }

    fn is_def_macro_name(&self, name: &[u8]) -> bool {
        self.opts.is_def_macro(name)
    }

    /// Emit the identifier arguments of a definition-like macro invocation
    /// as `MacroDecl` symbols (the last one is the "definition", the others
    /// are references such as the group of a test). Returns the id of the
    /// "definition". Trailing arguments that the body uses are parameters,
    /// unless the macro is one of `definitionMacros`:
    /// `TASK_FUNCTION(task, args) { use(args); }`.
    fn macro_args(
        &mut self,
        mac: u32,
        args: &[Node],
        body: Option<Node>,
        full: Range<usize>,
    ) -> u32 {
        let mut args = args;
        while let ([_, .., last], Some(b)) = (args, body) {
            if !self.uses(b, self.text(*last)) {
                break;
            }
            args = &args[..args.len() - 1];
        }
        let mut last = 0;
        for (k, a) in args.iter().enumerate() {
            let primary = k + 1 == args.len();
            last = self.emit_span(
                *a,
                SymKind::MacroDecl,
                primary,
                mac,
                0,
                full.start,
                full.end,
            );
        }
        last
    }

    /// Whether `body` uses `name` as a variable. A call does not count:
    /// `TEST(Group, Can_Init) { Can_Init(); }`.
    fn uses(&self, body: Node, name: &[u8]) -> bool {
        let start = body.start_byte();
        let mut used = false;
        for p in memchr::memmem::find_iter(self.text(body), name).take(100) {
            let r = start + p..start + p + name.len();
            let Some(n) = body
                .descendant_for_byte_range(r.start, r.end)
                .filter(|n| n.byte_range() == r && n.kind() == "identifier")
            else {
                continue;
            };
            if n.parent().is_some_and(|c| {
                c.kind() == "call_expression" && c.child_by_field_name("function") == Some(n)
            }) {
                return false;
            }
            used = true;
        }
        used
    }

    /// Top-level `MACRO(a, b);` or `MACRO(a, b) { ... }` (tree-sitter-c sees
    /// a call statement, optionally followed by a block).
    fn macro_statement(&mut self, stmt: Node, body: Option<Node>) {
        let Some(call) = call_in(stmt) else {
            return;
        };
        let (Some(f), Some(arglist)) = (
            call.child_by_field_name("function"),
            call.child_by_field_name("arguments"),
        ) else {
            return;
        };
        if f.kind() != "identifier" {
            return;
        }
        let all: Vec<Node> = named_children(arglist)
            .filter(|a| a.kind() != "comment")
            .collect();
        let args: Vec<Node> = all
            .iter()
            .copied()
            .filter(|a| a.kind() == "identifier")
            .collect();
        if args.is_empty() {
            return;
        }
        let name = self.text(f);
        let listed = self.is_def_macro_name(name);
        let heuristic = self.opts.macro_heuristic && body.is_some() && args.len() == all.len();
        if !listed && !heuristic {
            return;
        }
        let mac = self.intern(name);
        let end = body.map_or(stmt.end_byte(), |b| b.end_byte());
        let primary = self.macro_args(mac, &args, body.filter(|_| !listed), stmt.start_byte()..end);
        if let Some(b) = body {
            self.calls(b, primary);
        }
    }

    /// Definition macros that tree-sitter reads as a function definition:
    /// `MACRO(a) { ... }` (C: type `MACRO`, parenthesized declarator `a`) and
    /// `MACRO(a, b) { ... }` (C++: function `MACRO` without return type whose
    /// parameters are bare type names). Returns false when `node` is not one.
    fn macro_function_def(&mut self, node: Node) -> bool {
        let Some(decl) = node.child_by_field_name("declarator") else {
            return false;
        };
        let ty = node.child_by_field_name("type");
        let (mac, args): (Node, Vec<Node>) = match (ty, decl.kind()) {
            (Some(t), "parenthesized_declarator") if t.kind() == "type_identifier" => {
                match named_children(decl).next() {
                    Some(a) if a.kind() == "identifier" && decl.named_child_count() == 1 => {
                        (t, vec![a])
                    }
                    _ => return false,
                }
            }
            (None, "function_declarator") => {
                let Some(f) = decl.child_by_field_name("declarator") else {
                    return false;
                };
                let Some(params) = decl.child_by_field_name("parameters") else {
                    return false;
                };
                if f.kind() != "identifier" {
                    return false;
                }
                let mut args = Vec::new();
                for p in named_children(params) {
                    let bare = p.kind() == "parameter_declaration"
                        && p.child_by_field_name("declarator").is_none()
                        && p.named_child_count() == 1;
                    match p.child_by_field_name("type") {
                        Some(t) if bare && t.kind() == "type_identifier" => args.push(t),
                        _ => return false,
                    }
                }
                if args.is_empty() {
                    return false;
                }
                (f, args)
            }
            _ => return false,
        };
        let name = self.text(mac);
        let listed = self.is_def_macro_name(name);
        if !listed && !self.opts.macro_heuristic {
            return false;
        }
        let mac_id = self.intern(name);
        let body = node.child_by_field_name("body");
        let primary = self.macro_args(mac_id, &args, body.filter(|_| !listed), node.byte_range());
        if let Some(b) = body {
            self.calls(b, primary);
        }
        true
    }

    fn type_name_any(&mut self, n: Node) -> u32 {
        match n.kind() {
            "namespace_identifier" | "type_identifier" | "identifier" => {
                let b = self.text(n);
                self.intern(b)
            }
            _ => self.type_name(n),
        }
    }

    fn declaration(&mut self, node: Node, container: u32) {
        let mut is_extern = false;
        for c in named_children(node) {
            if c.kind() == "storage_class_specifier" && self.text(c) == b"extern" {
                is_extern = true;
            }
        }
        let decls = fields(node, "declarator");
        let ty_node = node.child_by_field_name("type");
        let hint = decls
            .first()
            .and_then(|d| declarator_name(*d))
            .map(|(n, _, _)| self.text(n).to_vec());
        let field_ctx = node.kind() == "field_declaration";
        let ty = match ty_node {
            Some(t) if field_ctx => {
                self.field_type(t, container, hint.as_deref(), decls.is_empty())
            }
            Some(t) => {
                let anon = hint.clone();
                self.type_spec(t, anon.as_deref(), container, decls.is_empty())
            }
            None => 0,
        };
        for d in decls {
            let Some((name, is_fn, scope)) = declarator_name(d) else {
                continue;
            };
            if name.kind() == "primitive_type" {
                continue;
            }
            let cont = match scope {
                Some(s) => self.type_name_any(s),
                None => container,
            };
            if is_fn {
                self.emit(name, SymKind::Function, false, cont, ty, node);
            } else if field_ctx || (container != 0 && self.cpp) {
                self.emit(name, SymKind::Field, true, cont, ty, node);
            } else {
                self.emit(name, SymKind::Variable, !is_extern, cont, ty, node);
            }
        }
    }

    /// Type of a field: nested anonymous aggregates get a synthetic name
    /// `Container::field` so that field chains can be followed.
    fn field_type(
        &mut self,
        t: Node,
        container: u32,
        hint: Option<&[u8]>,
        no_declarator: bool,
    ) -> u32 {
        let is_aggr = matches!(
            t.kind(),
            "struct_specifier" | "union_specifier" | "enum_specifier" | "class_specifier"
        );
        if !is_aggr {
            return self.type_name(t);
        }
        let named = t.child_by_field_name("name").is_some();
        let body = t.child_by_field_name("body");
        if no_declarator && !named {
            // C11 anonymous member: its fields belong to the parent.
            if let Some(b) = body {
                self.members(b, container, 0);
            }
            return 0;
        }
        let synth = match (named, hint) {
            (false, Some(h)) => {
                let mut s = self.out.strings.resolve(container).to_vec();
                if !s.is_empty() {
                    s.extend_from_slice(b"::");
                }
                s.extend_from_slice(h);
                Some(s)
            }
            _ => None,
        };
        self.type_spec(t, synth.as_deref(), container, no_declarator)
    }

    /// Handle a struct/union/enum/class specifier. Returns the name to use as
    /// the type of declarators (tag, or `anon` for anonymous ones).
    fn type_spec(&mut self, t: Node, anon: Option<&[u8]>, container: u32, standalone: bool) -> u32 {
        let kind = match t.kind() {
            "struct_specifier" => SymKind::Struct,
            "union_specifier" => SymKind::Union,
            "enum_specifier" => SymKind::Enum,
            "class_specifier" => SymKind::Class,
            _ => return self.type_name(t),
        };
        let name = t.child_by_field_name("name");
        let body = t.child_by_field_name("body");
        let name_id = match (name, body) {
            (Some(n), Some(_)) => {
                let n = match n.kind() {
                    "qualified_identifier" | "template_type" => {
                        n.child_by_field_name("name").unwrap_or(n)
                    }
                    _ => n,
                };
                self.emit(n, kind, true, container, 0, t)
            }
            (Some(n), None) => {
                if standalone {
                    self.emit(n, kind, false, container, 0, t)
                } else {
                    self.type_name(t)
                }
            }
            (None, _) => anon.map(|a| self.intern(a)).unwrap_or(0),
        };
        if let Some(b) = body {
            if kind == SymKind::Enum {
                self.enumerators(b, name_id, 0);
            } else {
                self.members(b, name_id, 0);
            }
        }
        name_id
    }

    fn members(&mut self, list: Node, container: u32, depth: usize) {
        if self.nest >= MAX_NEST {
            return;
        }
        self.nest += 1;
        self.members_body(list, container, depth);
        self.nest -= 1;
    }

    fn members_body(&mut self, list: Node, container: u32, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        for c in named_children(list) {
            match c.kind() {
                "field_declaration" | "declaration" => self.declaration_member(c, container),
                "function_definition" => self.function_def(c, container),
                "type_definition" | "alias_declaration" => self.typedef(c, container),
                "preproc_if"
                | "preproc_ifdef"
                | "preproc_else"
                | "preproc_elif"
                | "preproc_elifdef"
                | "ERROR"
                | "template_declaration"
                | "access_specifier" => self.members(c, container, depth + 1),
                _ => {}
            }
        }
    }

    fn declaration_member(&mut self, node: Node, container: u32) {
        // Same as a declaration, but variables are fields.
        let decls = fields(node, "declarator");
        let hint = decls
            .first()
            .and_then(|d| declarator_name(*d))
            .map(|(n, _, _)| self.text(n).to_vec());
        let ty = match node.child_by_field_name("type") {
            Some(t) => self.field_type(t, container, hint.as_deref(), decls.is_empty()),
            None => 0,
        };
        for d in decls {
            let Some((name, is_fn, _)) = declarator_name(d) else {
                continue;
            };
            if name.kind() == "primitive_type" {
                continue;
            }
            if is_fn {
                self.emit(name, SymKind::Function, false, container, ty, node);
            } else {
                self.emit(name, SymKind::Field, true, container, ty, node);
            }
        }
    }

    fn enumerators(&mut self, list: Node, container: u32, depth: usize) {
        if depth > MAX_DEPTH || self.nest >= MAX_NEST {
            return;
        }
        for c in named_children(list) {
            match c.kind() {
                "enumerator" => {
                    if let Some(n) = c.child_by_field_name("name") {
                        self.emit(n, SymKind::EnumConst, true, container, 0, c);
                    }
                }
                "preproc_if" | "preproc_ifdef" | "preproc_else" | "preproc_elif"
                | "preproc_elifdef" | "ERROR" => self.enumerators(c, container, depth + 1),
                _ => {}
            }
        }
    }

    fn typedef(&mut self, node: Node, container: u32) {
        if node.kind() == "alias_declaration" {
            // C++ `using X = T;`
            if let Some(n) = node.child_by_field_name("name") {
                let ty = node
                    .child_by_field_name("type")
                    .and_then(|t| t.child_by_field_name("type"))
                    .map(|t| self.type_name(t))
                    .unwrap_or(0);
                self.emit(n, SymKind::Typedef, true, container, ty, node);
            }
            return;
        }
        let decls = fields(node, "declarator");
        let first = decls
            .first()
            .and_then(|d| declarator_name(*d))
            .map(|(n, _, _)| self.text(n).to_vec());
        let ty = match node.child_by_field_name("type") {
            Some(t) => self.type_spec(t, first.as_deref(), container, false),
            None => 0,
        };
        for d in decls {
            if let Some((name, _, _)) = declarator_name(d) {
                // The grammar knows `uint8_t`, `size_t`, `bool`, ... as
                // built-in types, but somebody has to declare them.
                if name.kind() == "primitive_type" && !is_standard_typedef(self.text(name)) {
                    continue;
                }
                let own = self.text(name).to_vec();
                // `typedef struct {..} T;`: the struct is named after T already.
                let ty = if ty != 0 && self.out.strings.resolve(ty) == own.as_slice() {
                    0
                } else {
                    ty
                };
                self.emit(name, SymKind::Typedef, true, container, ty, node);
            }
        }
    }
}

/// Names the grammar takes for built-in types although they are declared in
/// a header.
fn is_standard_typedef(name: &[u8]) -> bool {
    name == b"bool" || name.ends_with(b"_t")
}

fn find_function_declarator(n: Node, depth: usize) -> Option<Node> {
    if depth > 8 {
        return None;
    }
    if n.kind() == "function_declarator" {
        return Some(n);
    }
    for c in named_children(n) {
        if c.kind() == "compound_statement" || c.kind() == "parameter_list" {
            continue;
        }
        if let Some(f) = find_function_declarator(c, depth + 1) {
            return Some(f);
        }
    }
    None
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn syms(src: &str) -> Vec<(String, SymKind, bool, String, String)> {
        syms_lang(src, Lang::C)
    }

    pub fn syms_lang(src: &str, lang: Lang) -> Vec<(String, SymKind, bool, String, String)> {
        let mut buf = src.as_bytes().to_vec();
        let mut p = Parsers::new();
        let e = extract(
            &mut buf,
            lang,
            &mut p,
            &ExtractOptions::default(),
            &AtomicBool::new(false),
            true,
        );
        let s = &e.symbols;
        s.syms
            .iter()
            .map(|x| {
                (
                    crate::text::lossy(s.name(x)),
                    x.kind,
                    x.def,
                    crate::text::lossy(s.strings.resolve(x.container)),
                    crate::text::lossy(s.strings.resolve(x.ty)),
                )
            })
            .collect()
    }

    fn has(
        v: &[(String, SymKind, bool, String, String)],
        name: &str,
        kind: SymKind,
        def: bool,
    ) -> bool {
        v.iter().any(|x| x.0 == name && x.1 == kind && x.2 == def)
    }

    fn find<'a>(
        v: &'a [(String, SymKind, bool, String, String)],
        name: &str,
        kind: SymKind,
    ) -> &'a (String, SymKind, bool, String, String) {
        v.iter()
            .find(|x| x.0 == name && x.1 == kind)
            .unwrap_or_else(|| panic!("{name} {kind:?} not in {v:#?}"))
    }

    #[test]
    fn basic_kinds() {
        let v = syms(
            "#define M 1\n#define F(x) (x)\nint g = 1, *gp;\nextern int ext;\nvoid proto(int);\nstatic int add(int a, int b) { return a + b; }\n\
             struct S { int a; struct S *next; };\nunion U { int i; float f; };\nenum E { E_A, E_B = 3 };\ntypedef unsigned char u8;\n\
             typedef struct { int x; } Anon_t;\ntypedef struct tag { int y; } Tag_t, *PTag_t;\nvoid (*fp)(int);\nstruct Fwd;\n",
        );
        assert!(has(&v, "M", SymKind::Macro, true));
        assert!(has(&v, "F", SymKind::MacroFn, true));
        assert!(has(&v, "g", SymKind::Variable, true));
        assert!(has(&v, "gp", SymKind::Variable, true));
        assert!(has(&v, "ext", SymKind::Variable, false));
        assert!(has(&v, "proto", SymKind::Function, false));
        assert!(has(&v, "add", SymKind::Function, true));
        assert!(
            !v.iter().any(|x| x.0 == "a" && x.1 == SymKind::Variable),
            "params are not globals"
        );
        assert!(has(&v, "S", SymKind::Struct, true));
        assert_eq!(find(&v, "next", SymKind::Field).3, "S");
        assert_eq!(find(&v, "next", SymKind::Field).4, "S");
        assert!(has(&v, "U", SymKind::Union, true));
        assert_eq!(find(&v, "f", SymKind::Field).3, "U");
        assert!(has(&v, "E", SymKind::Enum, true));
        assert_eq!(find(&v, "E_B", SymKind::EnumConst).3, "E");
        assert!(has(&v, "u8", SymKind::Typedef, true));
        assert_eq!(find(&v, "x", SymKind::Field).3, "Anon_t");
        assert_eq!(find(&v, "Anon_t", SymKind::Typedef).4, "");
        assert_eq!(find(&v, "y", SymKind::Field).3, "tag");
        assert_eq!(find(&v, "Tag_t", SymKind::Typedef).4, "tag");
        assert_eq!(find(&v, "PTag_t", SymKind::Typedef).4, "tag");
        assert!(has(&v, "fp", SymKind::Variable, true));
        assert!(has(&v, "Fwd", SymKind::Struct, false));
    }

    #[test]
    fn register_struct_nested_bitfields() {
        let v = syms(
            "struct st_rscfd {\n  union {\n    unsigned long UINT32;\n    struct { unsigned short L; unsigned short H; } UINT16;\n    struct {\n      unsigned long BRP:10;\n      unsigned long :6;\n      unsigned long SJW:7;\n    } BIT;\n  } C0CFG;\n  union { unsigned char UINT8; } C0CTR;\n};\n#define RSCFD0 (*(volatile struct st_rscfd *)0xFFD00000)\n",
        );
        assert_eq!(find(&v, "C0CFG", SymKind::Field).3, "st_rscfd");
        assert_eq!(find(&v, "C0CFG", SymKind::Field).4, "st_rscfd::C0CFG");
        assert_eq!(find(&v, "BIT", SymKind::Field).3, "st_rscfd::C0CFG");
        assert_eq!(find(&v, "BIT", SymKind::Field).4, "st_rscfd::C0CFG::BIT");
        assert_eq!(find(&v, "BRP", SymKind::Field).3, "st_rscfd::C0CFG::BIT");
        assert_eq!(find(&v, "SJW", SymKind::Field).3, "st_rscfd::C0CFG::BIT");
        assert_eq!(find(&v, "UINT8", SymKind::Field).3, "st_rscfd::C0CTR");
        assert_eq!(find(&v, "RSCFD0", SymKind::Macro).4, "st_rscfd");
    }

    #[test]
    fn anonymous_members_flatten() {
        let v = syms("typedef union { struct { int lo; int hi; }; long all; } Reg_t;\n");
        assert_eq!(find(&v, "lo", SymKind::Field).3, "Reg_t");
        assert_eq!(find(&v, "all", SymKind::Field).3, "Reg_t");
    }

    #[test]
    fn compiler_keywords_do_not_lose_symbols() {
        let v = syms(
            "#pragma ghs section text=\".isr\"\n__interrupt void CAN_Isr(void) { }\n#pragma vector = 0x20\n__interrupt static void isr2(void) {}\n\
             __packed struct pk { int x : 3; };\n__no_init unsigned char buf[10] @ 0x100;\nstatic inline int f(int a) { return __builtin_clz(a) + __DI(); }\n\
             #pragma asm\n  mov r1, r2 ; weird }}}\n#pragma endasm\nint after_asm;\n__attribute__((section(\".x\"))) int attr_var;\n__declspec(noreturn) void die(void);\n",
        );
        for (n, k, d) in [
            ("CAN_Isr", SymKind::Function, true),
            ("isr2", SymKind::Function, true),
            ("pk", SymKind::Struct, true),
            ("x", SymKind::Field, true),
            ("buf", SymKind::Variable, true),
            ("f", SymKind::Function, true),
            ("after_asm", SymKind::Variable, true),
            ("attr_var", SymKind::Variable, true),
            ("die", SymKind::Function, false),
        ] {
            assert!(has(&v, n, k, d), "missing {n} in {v:#?}");
        }
    }

    #[test]
    fn autosar_style() {
        let v = syms(
            "FUNC(void, CAN_CODE) Can_Init(P2CONST(Can_ConfigType, AUTOMATIC, CAN_APPL_CONST) Config)\n{\n  VAR(uint8, AUTOMATIC) idx;\n}\n\
             STATIC FUNC(Std_ReturnType, CAN_CODE) Can_Local(void);\nVAR(Can_StateType, CAN_VAR) Can_State;\nstatic CONST(uint8, CAN_CONST) Can_Tab[3] = {1,2,3};\n\
             LOCAL_INLINE void helper(void) { }\ntypedef P2FUNC(void, CAN_APPL_CODE, Can_CbkType)(uint8 ch);\n",
        );
        assert!(has(&v, "Can_Init", SymKind::Function, true), "{v:#?}");
        assert!(has(&v, "Can_Local", SymKind::Function, false), "{v:#?}");
        assert_eq!(find(&v, "Can_State", SymKind::Variable).4, "Can_StateType");
        assert!(has(&v, "Can_Tab", SymKind::Variable, true));
        assert!(has(&v, "helper", SymKind::Function, true));
        assert!(has(&v, "Can_CbkType", SymKind::Typedef, true), "{v:#?}");
        assert!(!v.iter().any(|x| x.0 == "idx"));
    }

    #[test]
    fn macros_survive_broken_file() {
        let v = syms("int broken( {{{ ;;; \n#define KEEP_ME 1\nstruct { \n#define AND_ME(x) x\n");
        assert!(has(&v, "KEEP_ME", SymKind::Macro, true));
        assert!(has(&v, "AND_ME", SymKind::MacroFn, true));
    }

    #[test]
    fn conditional_blocks_are_indexed() {
        let v = syms("#ifdef A\nint cond_a;\n#else\nlong cond_b;\n#endif\n#if X\nvoid fx(void) {}\n#elif Y\nvoid fy(void) {}\n#endif\n");
        for n in ["cond_a", "cond_b"] {
            assert!(has(&v, n, SymKind::Variable, true), "{n}");
        }
        for n in ["fx", "fy"] {
            assert!(has(&v, n, SymKind::Function, true), "{n}");
        }
    }

    #[test]
    fn prototype_vs_definition_and_return_type() {
        let v =
            syms("struct R; struct R *get_regs(void);\nstruct R *get_regs(void) { return 0; }\n");
        assert!(has(&v, "get_regs", SymKind::Function, false));
        assert!(has(&v, "get_regs", SymKind::Function, true));
        assert_eq!(find(&v, "get_regs", SymKind::Function).4, "R");
    }

    #[test]
    fn positions_are_correct() {
        let src = "/* 😀 */ int x;\r\n\tint yy;\n";
        let mut buf = src.as_bytes().to_vec();
        let e = extract(
            &mut buf,
            Lang::C,
            &mut Parsers::new(),
            &ExtractOptions::default(),
            &AtomicBool::new(false),
            false,
        );
        let x = e
            .symbols
            .syms
            .iter()
            .find(|s| e.symbols.name(s) == b"x")
            .unwrap();
        assert_eq!((x.line, x.col), (0, 13));
        let y = e
            .symbols
            .syms
            .iter()
            .find(|s| e.symbols.name(s) == b"yy")
            .unwrap();
        assert_eq!((y.line, y.col), (1, 5));
    }

    #[test]
    fn absurd_nesting_does_not_overflow_the_stack() {
        let n = 20_000;
        let src = format!(
            "{}int deep_field;{}\nint after_deep;\n",
            "struct S { struct { ".repeat(n),
            "} m; };".repeat(n)
        );
        // Run on a thread with a small stack, like the parse threads.
        let r = std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || syms(&src))
            .unwrap()
            .join()
            .unwrap();
        assert!(r.iter().any(|s| s.0 == "S"));
        // Nested #if blocks and C++ namespaces recurse through `top`.
        let src = format!(
            "{}int deep_var;\n{}",
            "#ifdef A\n".repeat(n),
            "#endif\n".repeat(n)
        );
        let ns = format!(
            "{}int deep_var;{}",
            "namespace n { ".repeat(n),
            "}".repeat(n)
        );
        std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || {
                syms(&src);
                syms_lang(&ns, Lang::Cpp);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn huge_file_chunked() {
        let mut src = String::from("#ifndef BIG_H\n#define BIG_H\n");
        let mut i = 0;
        while src.len() < CHUNK_THRESHOLD + 300_000 {
            src.push_str(&format!(
                "struct st_r{i} {{\n  union {{ unsigned long UINT32; struct {{ unsigned long B0:1; unsigned long B1:31; }} BIT; }} R{i};\n}};\n#define REG{i} (*(volatile struct st_r{i} *)0x{i:08X})\n"
            ));
            i += 1;
        }
        src.push_str("#endif\n");
        let v = syms(&src);
        let structs = v.iter().filter(|x| x.1 == SymKind::Struct).count();
        let macros = v.iter().filter(|x| x.1 == SymKind::Macro).count();
        assert_eq!(structs, i);
        assert_eq!(macros, i + 1);
        let last = format!("R{}", i - 1);
        assert_eq!(find(&v, &last, SymKind::Field).3, format!("st_r{}", i - 1));
    }

    #[test]
    fn unity_definition_macros() {
        let src = "TEST_GROUP(CanDrv);\nTEST_SETUP(CanDrv)\n{\n    helper();\n}\nTEST(CanDrv, InitWorks)\n{\n    Can_Init(0);\n    Can_Init(1);\n}\nIGNORE_TEST(CanDrv, Later) { }\nTEST_GROUP_RUNNER(CanDrv)\n{\n    RUN_TEST_CASE(CanDrv, InitWorks);\n}\nMY_DECL(Thing, Other) { run(); }\nNOT_A_DECL(Thing2);\n";
        let v = syms(src);
        let md = |n: &str, def: bool, mac: &str| {
            v.iter()
                .any(|x| x.0 == n && x.1 == SymKind::MacroDecl && x.2 == def && x.3 == mac)
        };
        assert!(md("CanDrv", true, "TEST_GROUP"), "{v:#?}");
        assert!(md("CanDrv", true, "TEST_SETUP"), "{v:#?}");
        assert!(md("CanDrv", false, "TEST"), "{v:#?}");
        assert!(md("InitWorks", true, "TEST"), "{v:#?}");
        assert!(md("Later", true, "IGNORE_TEST"), "{v:#?}");
        assert!(md("CanDrv", true, "TEST_GROUP_RUNNER"), "{v:#?}");
        // Generic heuristic: bare identifiers + body.
        assert!(md("Other", true, "MY_DECL"), "{v:#?}");
        assert!(md("Thing", false, "MY_DECL"), "{v:#?}");
        // No body, not listed: nothing.
        assert!(!v.iter().any(|x| x.0 == "Thing2"), "{v:#?}");
        // The macro-parsed-as-function forms do not create functions.
        assert!(!v.iter().any(|x| x.1 == SymKind::Function), "{v:#?}");
        // Calls inside the bodies belong to the declared name.
        let calls: Vec<(&str, &str)> = v
            .iter()
            .filter(|x| x.1 == SymKind::Call)
            .map(|x| (x.0.as_str(), x.3.as_str()))
            .collect();
        assert_eq!(
            calls,
            vec![
                ("helper", "CanDrv"),
                ("Can_Init", "InitWorks"),
                ("Can_Init", "InitWorks"),
                ("RUN_TEST_CASE", "CanDrv"),
                ("run", "Other"),
            ]
        );
        if cfg!(feature = "cpp") {
            let v = syms_lang(src, Lang::Cpp);
            assert!(
                v.iter()
                    .any(|x| x.0 == "InitWorks" && x.1 == SymKind::MacroDecl && x.2),
                "{v:#?}"
            );
            assert!(!v.iter().any(|x| x.0 == "TEST"), "{v:#?}");
        }
    }

    #[test]
    fn macro_options_are_respected() {
        let src = "MY_DECL(Thing, Other) { }\nTEST(G, Name) { }\n";
        let run = |opts: ExtractOptions| {
            let mut buf = src.as_bytes().to_vec();
            let e = extract(
                &mut buf,
                Lang::C,
                &mut Parsers::new(),
                &opts,
                &AtomicBool::new(false),
                false,
            );
            e.symbols
                .syms
                .iter()
                .filter(|s| s.kind == SymKind::MacroDecl)
                .map(|s| crate::text::lossy(e.symbols.name(s)))
                .collect::<Vec<_>>()
        };
        let off = ExtractOptions {
            macro_heuristic: false,
            ..ExtractOptions::default()
        };
        assert_eq!(run(off), vec!["G", "Name"]);
        let none = ExtractOptions {
            macro_heuristic: false,
            def_macros: Vec::new(),
            ..ExtractOptions::default()
        };
        assert!(run(none).is_empty());
    }

    #[test]
    fn call_sites() {
        let v = syms(
            "static int fact(int n) { return n ? n * fact(n - 1) : 1; }\nvoid f(void) { int x = g(1); p->cb(2); (*fp)(3); fp(4); h(g(5)); g(6); g(7); g(8); g(9); }\n",
        );
        let calls: Vec<(&str, &str)> = v
            .iter()
            .filter(|x| x.1 == SymKind::Call)
            .map(|x| (x.0.as_str(), x.3.as_str()))
            .collect();
        // Recursion; pointer/field calls skipped; at most 4 sites per callee.
        assert_eq!(
            calls,
            vec![
                ("fact", "fact"),
                ("g", "f"),
                ("fp", "f"),
                ("h", "f"),
                ("g", "f"),
                ("g", "f"),
                ("g", "f"),
            ]
        );
    }

    #[test]
    fn cpp_basics() {
        let v = syms_lang(
            "namespace ns { class Foo { public: int m; void meth(); int inl() { return 1; } }; }\nvoid ns::Foo::meth() {}\nusing Alias = int;\ntemplate<typename T> struct Box { T v; };\n",
            Lang::Cpp,
        );
        if cfg!(feature = "cpp") {
            assert!(has(&v, "ns", SymKind::Namespace, true), "{v:#?}");
            assert!(has(&v, "Foo", SymKind::Class, true), "{v:#?}");
            assert_eq!(find(&v, "m", SymKind::Field).3, "Foo");
            assert!(has(&v, "meth", SymKind::Function, false), "{v:#?}");
            assert!(has(&v, "meth", SymKind::Function, true), "{v:#?}");
            assert!(has(&v, "inl", SymKind::Function, true));
            assert!(has(&v, "Alias", SymKind::Typedef, true));
            assert!(has(&v, "Box", SymKind::Struct, true), "{v:#?}");
        }
    }
}
