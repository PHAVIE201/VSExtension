//! Go to Definition / Declaration.
//!
//! Order of resolution:
//! 1. `#include` line: open the header, found by file name in the index;
//! 2. local scope of the open document (locals, parameters, labels);
//! 3. name lookup in the index (+ live symbols of the open document),
//!    filtered by syntactic context (field / tag / type / identifier), with
//!    field chains `p->a.b.c` followed through struct types when the type
//!    of the base can be inferred cheaply;
//! 4. ranking: same file > same directory > directly included > rest,
//!    definitions over declarations, non-test folders over test folders.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::Path;

use lsp_types::{Location, Position, Range, Uri};
use tree_sitter::Node;

use crate::config::DEFINITION_MAX_RESULTS;
use crate::docs::{Analysis, Doc, LiveDoc};
use crate::extract::{
    call_in, declarator_name, ExtractOptions, FileSymbols, Lang, Parsers, PARAM_HINT,
};
use crate::index::{FileRec, Index};
use crate::lexer::skip_blank;
use crate::symbols::SymKind;
use crate::text::{utf16_len, word_at};
use crate::uri::path_to_uri;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Definition,
    Declaration,
}

pub fn make_uri(s: &str) -> Option<Uri> {
    s.parse::<Uri>().ok()
}

pub fn loc(uri: &str, line: u32, col: u32, len: u32) -> Option<Location> {
    Some(Location {
        uri: make_uri(uri)?,
        range: Range::new(Position::new(line, col), Position::new(line, col + len)),
    })
}

/// What kind of entity the cursor names, from the syntax around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ctx {
    Field,
    Tag,
    Type,
    Ident,
    Plain,
}

impl Ctx {
    fn accepts(self, c: &Cand) -> bool {
        use SymKind::*;
        let k = c.kind;
        match self {
            // `object.method()` in C++.
            Ctx::Field => k == Field || k == Function && !c.container.is_empty(),
            Ctx::Tag => k.is_tag(),
            Ctx::Type => matches!(
                k,
                Typedef | Struct | Union | Enum | Class | Macro | MacroFn | Namespace
            ),
            Ctx::Ident => matches!(
                k,
                Function
                    | Variable
                    | Macro
                    | MacroFn
                    | EnumConst
                    | Typedef
                    | Namespace
                    | Class
                    | MacroDecl
            ),
            Ctx::Plain => !matches!(k, Field | Call),
        }
    }
}

/// A candidate result.
#[derive(Debug, Clone)]
pub struct Cand<'a> {
    /// `None`: the document the request comes from.
    pub file: Option<&'a FileRec>,
    /// The position refers to the live text of this open document.
    pub live: Option<&'a LiveDoc>,
    pub line: u32,
    pub col: u32,
    pub len: u32,
    pub kind: SymKind,
    pub def: bool,
    /// For a macro the members its value selects, see `hint`.
    pub container: &'a [u8],
    pub ty: &'a [u8],
    pub tier: u8,
    pub preferred: bool,
    pub deprio: bool,
}

/// `.c`, `.cpp`, ...: files that are compiled, not included.
fn is_source_file(path: &str) -> bool {
    let ext = path.rsplit_once('.').map_or("", |(_, e)| e);
    ["c", "cc", "cpp", "cxx"]
        .iter()
        .any(|x| ext.eq_ignore_ascii_case(x))
}

impl Cand<'_> {
    /// The type of the symbol. For a macro what its value starts from, with
    /// the members it selects: `RSCFD0.CH.CFG`.
    fn hint(&self) -> Cow<'_, [u8]> {
        if self.kind.is_macro() && !self.container.is_empty() {
            Cow::Owned([self.ty, self.container].concat())
        } else {
            Cow::Borrowed(self.ty)
        }
    }

    /// Lower is better. What the file itself defines is what the name means
    /// there; everywhere else `preferPaths` decide first.
    fn priority(&self) -> (bool, bool, bool, u8, bool) {
        let other = self.tier > 0;
        // Macros and types of another source file cannot be meant, unless it
        // is included (rare). Functions and variables can.
        let hidden = other
            && !matches!(
                self.kind,
                SymKind::Function | SymKind::Variable | SymKind::MacroDecl
            )
            && self.file.is_some_and(|f| is_source_file(&f.path));
        (
            other,
            other && !self.preferred,
            hidden,
            self.tier,
            self.deprio,
        )
    }
}

pub struct Resolver<'a> {
    pub ix: &'a Index,
    pub doc: &'a Doc,
    pub an: &'a Analysis,
    pub live: Option<&'a FileSymbols>,
    /// Other open documents that differ from what the index knows.
    others: &'a [LiveDoc],
    dir_id: Option<u32>,
    include_suffixes: Vec<String>,
}

#[cfg(windows)]
const SEP: char = '\\';
#[cfg(not(windows))]
const SEP: char = '/';

pub fn native_suffix(inc: &str) -> String {
    let mut s: String = inc
        .chars()
        .map(|c| if c == '/' || c == '\\' { SEP } else { c })
        .collect();
    while s.starts_with(SEP) {
        s.remove(0);
    }
    if cfg!(windows) {
        s = s.to_lowercase();
    }
    s
}

/// Suffix used to match an include against path keys: native separators,
/// without leading `./` and `../` components (`"../inc/a.h"` → `inc/a.h`).
pub fn include_suffix(inc: &str) -> String {
    let s = native_suffix(inc);
    let mut rest = s.as_str();
    loop {
        if let Some(r) = rest.strip_prefix("..").and_then(|r| r.strip_prefix(SEP)) {
            rest = r;
        } else if let Some(r) = rest.strip_prefix('.').and_then(|r| r.strip_prefix(SEP)) {
            rest = r;
        } else {
            break;
        }
        rest = rest.trim_start_matches(SEP);
    }
    rest.to_string()
}

fn key_ends_with(key: &str, suffix: &str) -> bool {
    if suffix.is_empty() {
        return false;
    }
    key == suffix || (key.ends_with(suffix) && key[..key.len() - suffix.len()].ends_with(SEP))
}

impl<'a> Resolver<'a> {
    pub fn new(
        ix: &'a Index,
        doc: &'a Doc,
        an: &'a Analysis,
        others: &'a [LiveDoc],
    ) -> Resolver<'a> {
        let dir_id = doc
            .path
            .as_deref()
            .and_then(Path::parent)
            .and_then(|p| ix.dirs.get(crate::uri::path_key(p).as_bytes()));
        let include_suffixes = an
            .includes
            .iter()
            .filter_map(|r| doc.text.as_bytes().get(r.clone()))
            .map(|r| include_suffix(&String::from_utf8_lossy(r)))
            .filter(|s| !s.is_empty())
            .collect();
        Resolver {
            ix,
            doc,
            an,
            live: an.symbols.as_ref(),
            others,
            dir_id,
            include_suffixes,
        }
    }

    fn tier(&self, f: &FileRec) -> u8 {
        if Some(f.key.as_str()) == self.doc.key.as_deref() {
            return 0;
        }
        let included = self
            .include_suffixes
            .iter()
            .any(|s| key_ends_with(&f.key, s));
        match (Some(f.dir) == self.dir_id, included) {
            (true, true) => 1,
            (true, false) => 2,
            (false, true) => 3,
            (false, false) => 4,
        }
    }

    /// All symbols with this name: index (minus the open file when its live
    /// symbols are known) + live symbols of the open document.
    pub fn lookup(&self, name: &[u8]) -> Vec<Cand<'a>> {
        let mut out = Vec::new();
        let ix = self.ix;
        let len = utf16_len(name) as u32;
        let skip_key = if self.live.is_some() {
            self.doc.key.as_deref()
        } else {
            None
        };
        for idx in ix.lookup(name) {
            let Some(s) = ix.syms.get(idx) else { continue };
            if s.kind() == SymKind::Call {
                continue;
            }
            let Some(f) = ix.file_of(idx) else { continue };
            if skip_key == Some(f.key.as_str()) || self.others.iter().any(|d| d.is(f)) {
                continue;
            }
            out.push(Cand {
                file: Some(f),
                live: None,
                line: s.line(),
                col: s.col(),
                len,
                kind: s.kind(),
                def: s.def(),
                container: ix.name_str(s.container()),
                ty: ix.name_str(s.ty()),
                tier: self.tier(f),
                preferred: f.preferred,
                deprio: f.deprioritized,
            });
        }
        let mut add = |fs: &'a FileSymbols, file: Option<&'a FileRec>, live| {
            let Some(id) = fs.strings.get(name) else {
                return;
            };
            for s in fs.syms.iter() {
                if s.name == id && s.kind != SymKind::Call {
                    out.push(Cand {
                        file,
                        live,
                        line: s.line,
                        col: s.col,
                        len,
                        kind: s.kind,
                        def: s.def,
                        container: fs.strings.resolve(s.container),
                        ty: fs.strings.resolve(s.ty),
                        tier: file.map_or(0, |f| self.tier(f)),
                        preferred: file.is_some_and(|f| f.preferred),
                        deprio: file.is_some_and(|f| f.deprioritized),
                    });
                }
            }
        };
        for d in self.others {
            let file = ix.file_id(&d.key).and_then(|id| ix.file(id));
            if let (Some(fs), Some(_)) = (&d.analysis.symbols, file) {
                add(fs, file, Some(d));
            }
        }
        if let Some(live) = self.live {
            add(live, None, None);
        }
        out
    }

    /// Container names equivalent to type `t` (following typedefs and
    /// macro type hints a few levels).
    pub fn equivalents(&self, t: &[u8]) -> Types {
        self.follow(t, 0)
    }

    fn follow(&self, t: &[u8], depth: usize) -> Types {
        let mut out: Types = vec![t.to_vec()];
        let mut i = 0;
        while i < out.len() && out.len() < 16 && i < 8 {
            let cur = out[i].clone();
            if cur.contains(&b'.') {
                merge(&mut out, self.chain(&cur, depth));
            } else {
                for c in self.lookup(&cur) {
                    // (A macro without parameters has no `PARAM_HINT`.)
                    if matches!(c.kind, SymKind::Typedef | SymKind::Macro) && !c.ty.is_empty() {
                        merge(&mut out, [c.hint().into_owned()]);
                    }
                }
            }
            i += 1;
        }
        out
    }

    /// Types of `NAME.a.b`, the hint of a macro that selects a member. The
    /// name is a variable, function, macro or type.
    fn chain(&self, chain: &[u8], depth: usize) -> Types {
        if depth >= 4 {
            return Vec::new();
        }
        let mut parts = chain.split(|&b| b == b'.');
        let base = parts.next().unwrap_or_default();
        let mut set = self.follow(base, depth + 1);
        merge(&mut set, self.value_types(base, depth + 1));
        for field in parts {
            set = self.field_types(&set, field, depth + 1);
        }
        set
    }

    /// Types of the value a name of the program stands for: a variable, a
    /// macro or what a function returns.
    fn value_types(&self, name: &[u8], depth: usize) -> Types {
        let mut set = Vec::new();
        for c in self.lookup(name) {
            let value = matches!(
                c.kind,
                SymKind::Variable | SymKind::Macro | SymKind::MacroFn | SymKind::Function
            );
            if value
                && !c.ty.is_empty()
                && c.ty[0] != PARAM_HINT
                && !set.iter().any(|t| *t == *c.hint())
            {
                merge(&mut set, self.follow(&c.hint(), depth));
            }
        }
        set
    }

    /// Types of `name(args...)`: what the function or function pointer returns
    /// or the macro stands for. `arg(k)`: types of the k-th argument.
    fn call_types(&self, name: &[u8], arg: impl Fn(usize) -> Option<Types>) -> Types {
        let mut set = self.value_types(name, 0);
        for c in self.lookup(name) {
            let [PARAM_HINT, k] = c.ty else {
                continue;
            };
            let mut types = arg(k.wrapping_sub(b'0') as usize).unwrap_or_default();
            for f in c.container.split(|&b| b == b'.').skip(1) {
                types = self.field_types(&types, f, 0);
            }
            merge(&mut set, types);
        }
        set
    }

    /// Types of the member `field` of one of the types `base`.
    fn field_types(&self, base: &[Vec<u8>], field: &[u8], depth: usize) -> Types {
        let mut set = Vec::new();
        for c in self.lookup(field) {
            if matches!(c.kind, SymKind::Field | SymKind::Function)
                && !c.ty.is_empty()
                && base.iter().any(|b| b == c.container)
                && !set.iter().any(|t| t == c.ty)
            {
                merge(&mut set, self.follow(c.ty, depth));
            }
        }
        set
    }

    pub fn location(&self, c: &Cand) -> Option<Location> {
        match (c.live, c.file) {
            (Some(d), _) => loc(&d.uri, c.line, c.col, c.len),
            (None, Some(f)) => loc(&path_to_uri(Path::new(&f.path)), c.line, c.col, c.len),
            (None, None) => loc(&self.doc.uri, c.line, c.col, c.len),
        }
    }
}

/// Names a type is known by.
pub type Types = Vec<Vec<u8>>;

fn merge(set: &mut Types, more: impl IntoIterator<Item = Vec<u8>>) {
    for t in more {
        if !set.contains(&t) {
            set.push(t);
        }
    }
}

/// Local declaration found in the open document.
pub struct Local<'t> {
    pub name: Node<'t>,
    pub decl: Node<'t>,
    pub scope: Node<'t>,
    /// `extern int x;` or a prototype: names something of the whole program,
    /// whose definition is elsewhere.
    pub external: bool,
}

impl Local<'_> {
    /// `base`: offset of the parsed text in the document.
    fn outcome<'a>(&self, base: usize) -> Outcome<'a> {
        Outcome::Local {
            name: base + self.name.start_byte(),
            decl: base + self.decl.start_byte()..base + self.decl.end_byte(),
        }
    }
}

/// The `#define` a position is in.
pub struct Define {
    /// Start of its first line.
    start: usize,
    /// Parentheses of the parameter list of `NAME(a, b)`.
    params: Option<std::ops::Range<usize>>,
    /// Start of the body.
    pub body: usize,
}

fn is_eol(b: &u8) -> bool {
    matches!(b, b'\n' | b'\r')
}

/// The directive (with its continuation lines) around `at`, if it is a
/// `#define`.
pub fn define_at(raw: &[u8], at: usize) -> Option<Define> {
    let prev_end = |start: usize| match &raw[..start] {
        [.., b'\r', b'\n'] => start - 2,
        [] => 0,
        _ => start - 1,
    };
    let line_start = |i: usize| raw[..i].iter().rposition(is_eol).map_or(0, |p| p + 1);
    let mut start = line_start(at);
    for _ in 0..10_000 {
        if start == 0 {
            break;
        }
        let end = prev_end(start);
        let first = line_start(end);
        if !raw[first..end].trim_ascii_end().ends_with(b"\\") {
            break;
        }
        start = first;
    }
    let i = skip_blank(raw, start);
    if raw.get(i) != Some(&b'#') {
        return None;
    }
    let word = |i: usize| {
        i + raw[i..]
            .iter()
            .take_while(|&&b| crate::text::is_ident_char(b))
            .count()
    };
    let i = skip_blank(raw, i + 1);
    let j = word(i);
    if &raw[i..j] != b"define" {
        return None;
    }
    let name_end = word(skip_blank(raw, j));
    let params = match raw.get(name_end) {
        Some(b'(') => {
            let close = raw[name_end..].iter().position(|&b| b == b')')?;
            Some(name_end..name_end + close + 1)
        }
        _ => None,
    };
    Some(Define {
        start,
        body: params.as_ref().map_or(name_end, |p| p.end),
        params,
    })
}

/// If `at` is inside a `#define NAME(a, b) ...` and `name` is one of its
/// parameters: the offset of that parameter and the extent of the directive.
pub fn macro_param(raw: &[u8], at: usize, name: &[u8]) -> Option<(usize, std::ops::Range<usize>)> {
    let d = define_at(raw, at)?;
    let params = d.params.filter(|p| at > p.start)?;
    let mut p = params.start + 1;
    let mut found = None;
    while p < params.end {
        let e = p + raw[p..params.end]
            .iter()
            .take_while(|&&b| crate::text::is_ident_char(b))
            .count();
        if raw[p..e] == *name && e > p {
            found = Some(p);
            break;
        }
        p = e.max(p + 1);
    }
    let param = found?;
    let line_end = |i: usize| {
        raw[i..]
            .iter()
            .position(is_eol)
            .map_or(raw.len(), |p| i + p)
    };
    let mut line = params.end;
    let mut end = line_end(line);
    while raw[line..end].trim_ascii_end().ends_with(b"\\") && end < raw.len() {
        let eol = if raw[end..].starts_with(b"\r\n") {
            2
        } else {
            1
        };
        line = end + eol;
        end = line_end(line);
    }
    (at < end).then_some((param, d.start..end))
}

fn named_children<'t>(n: Node<'t>) -> impl Iterator<Item = Node<'t>> {
    (0..n.named_child_count()).filter_map(move |i| n.named_child(i))
}

fn text<'s>(src: &'s [u8], n: Node) -> &'s [u8] {
    let r = n.byte_range();
    &src[r.start.min(src.len())..r.end.min(src.len())]
}

/// The declarator of `name` in a declaration-like node.
fn declared<'t>(decl: Node<'t>, src: &[u8], name: &[u8]) -> Option<Node<'t>> {
    let mut c = decl.walk();
    let found = decl
        .children_by_field_name("declarator", &mut c)
        .filter_map(declarator_name)
        .map(|d| d.0)
        .find(|n| text(src, *n) == name);
    found
}

fn is_external(decl: Node, name: Node) -> bool {
    let mut c = decl.walk();
    let is_fn = decl
        .children_by_field_name("declarator", &mut c)
        .filter_map(declarator_name)
        .any(|(n, is_fn, _)| is_fn && n == name);
    is_fn
        || named_children(decl).any(|n| {
            n.kind() == "storage_class_specifier"
                && n.child(0).is_some_and(|k| k.kind() == "extern")
        })
}

/// Find the local declaration (variable, parameter) that `ident` refers to.
pub fn find_local<'t>(
    root: Node<'t>,
    ident: Node<'t>,
    src: &[u8],
    name: &[u8],
) -> Option<Local<'t>> {
    let mut path = path_to(root, ident);
    path.pop();
    find_local_in(&path, ident.start_byte(), src, name)
}

/// Same for the byte offset `pos` inside `node`.
pub fn find_local_at<'t>(
    root: Node<'t>,
    node: Node<'t>,
    pos: usize,
    src: &[u8],
    name: &[u8],
) -> Option<Local<'t>> {
    find_local_in(&path_to(root, node), pos, src, name)
}

/// The nodes from `root` to `node`, both included. (`Node::parent` starts at
/// the root every time, which takes minutes in very deep nesting.)
fn path_to<'t>(root: Node<'t>, node: Node<'t>) -> Vec<Node<'t>> {
    let mut path = vec![root];
    let mut cur = root;
    while cur != node {
        match cur.child_with_descendant(node) {
            Some(c) => cur = c,
            None => break,
        }
        path.push(cur);
    }
    path
}

fn find_local_in<'t>(path: &[Node<'t>], pos: usize, src: &[u8], name: &[u8]) -> Option<Local<'t>> {
    // Blocks further inside are in a function.
    let function = path
        .iter()
        .position(|p| matches!(p.kind(), "compound_statement" | "function_definition"));
    for (k, &p) in path.iter().enumerate().rev() {
        let mut best = None;
        match p.kind() {
            "compound_statement" => {
                scan_block(p, src, name, pos, &mut best, 0);
                if best.is_none() {
                    let parent = k.checked_sub(1).map(|k| path[k]);
                    let l = parent.and_then(|q| {
                        macro_header_arg(p, q, function.is_some_and(|f| f < k), src, name)
                    });
                    if l.is_some() {
                        return l;
                    }
                }
            }
            "for_statement" => {
                if let Some(init) = p.child_by_field_name("initializer") {
                    scan_decl(init, src, name, pos, &mut best);
                }
            }
            // `for (auto &x : list)`, `catch (const Error &e)`.
            "for_range_loop" => scan_decl(p, src, name, pos, &mut best),
            "catch_clause" => {
                if let Some(l) = p.child_by_field_name("parameters") {
                    scan_params(l, src, name, pos, &mut best);
                }
            }
            // `if (int x = f())`, `if (auto x = f(); x > 0)`.
            "if_statement" | "while_statement" | "switch_statement" => {
                if let Some(c) = p.child_by_field_name("condition") {
                    for d in named_children(c) {
                        scan_decl(d, src, name, pos, &mut best);
                        for e in named_children(d).filter(|_| d.kind() == "init_statement") {
                            scan_decl(e, src, name, pos, &mut best);
                        }
                    }
                }
            }
            // A prototype or a function pointer: the scope is the list. (The
            // parameters of a function are visible in all of it, see below.)
            "parameter_list" => {
                let outer = path[..k].iter().rev().find(|n| {
                    matches!(
                        n.kind(),
                        "parameter_list"
                            | "compound_statement"
                            | "function_definition"
                            | "lambda_expression"
                    )
                });
                if outer.is_none_or(|n| n.kind() == "parameter_list") {
                    scan_params(p, src, name, pos, &mut best);
                    // `struct conn *conn  LOCK_PARAM`: a macro at the end.
                    best = best.filter(|(_, decl)| !decl.has_error());
                }
            }
            "function_definition" | "lambda_expression" => {
                let mut d = p.child_by_field_name("declarator");
                while let Some(x) = d {
                    if let Some(l) = x.child_by_field_name("parameters") {
                        scan_params(l, src, name, pos, &mut best);
                    }
                    d = x.child_by_field_name("declarator");
                }
                // K&R style: `int f(a) int a; { ... }`.
                for c in named_children(p).filter(|c| c.kind() == "declaration") {
                    scan_decl(c, src, name, usize::MAX, &mut best);
                }
            }
            "translation_unit" => return None,
            _ => {}
        }
        if let Some((name, decl)) = best {
            return Some(Local {
                name,
                decl,
                scope: p,
                external: is_external(decl, name),
            });
        }
    }
    None
}

type Found<'t> = Option<(Node<'t>, Node<'t>)>;

/// `decl` itself if it declares `name` before `pos`.
fn scan_decl<'t>(decl: Node<'t>, src: &[u8], name: &[u8], pos: usize, best: &mut Found<'t>) {
    if decl.start_byte() < pos {
        if let Some(n) = declared(decl, src, name) {
            *best = Some((n, decl));
        }
    }
}

fn scan_params<'t>(list: Node<'t>, src: &[u8], name: &[u8], pos: usize, best: &mut Found<'t>) {
    if list.kind() != "parameter_list" {
        return;
    }
    for p in named_children(list) {
        // In `f(Mode Mode)` the first one is the type.
        let is_type = p
            .child_by_field_name("type")
            .is_some_and(|t| t.byte_range().contains(&pos));
        if !is_type {
            scan_decl(p, src, name, usize::MAX, best);
        }
    }
}

/// `TASK_FUNCTION(task, args) { use(args); }`: the argument `name` of the
/// macro in front of the block `body`, which stands for a function.
fn macro_header_arg<'t>(
    body: Node<'t>,
    parent: Node<'t>,
    in_function: bool,
    src: &[u8],
    name: &[u8],
) -> Option<Local<'t>> {
    let header = match parent.kind() {
        // The parser takes the arguments for the declarator or parameters.
        "function_definition" => parent
            .child_by_field_name("declarator")
            .filter(|_| parent.child_by_field_name("type").is_none())?
            .child_by_field_name("parameters")?,
        _ if !in_function => {
            let mut prev = body.prev_named_sibling()?;
            while prev.kind() == "comment" {
                prev = prev.prev_named_sibling()?;
            }
            if prev.is_error() {
                prev = named_children(prev).last()?;
            }
            call_in(prev)?.child_by_field_name("arguments")?
        }
        _ => return None,
    };
    let arg = named_children(header)
        .find(|a| a.named_child_count() <= 1 && !a.is_error() && text(src, *a) == name)?;
    Some(Local {
        name: arg,
        decl: header,
        scope: body,
        external: true, // `TEST(Can_Init, Works) { Can_Init(); }`
    })
}

/// The last declaration of `name` before `pos` directly in `block`.
fn scan_block<'t>(
    block: Node<'t>,
    src: &[u8],
    name: &[u8],
    pos: usize,
    best: &mut Found<'t>,
    depth: usize,
) {
    if depth > 16 {
        return;
    }
    for c in named_children(block) {
        if c.start_byte() >= pos {
            break;
        }
        match c.kind() {
            "declaration" => scan_decl(c, src, name, pos, best),
            // Labels do not open a scope.
            "preproc_if" | "preproc_ifdef" | "preproc_else" | "preproc_elif"
            | "preproc_elifdef" | "case_statement" | "labeled_statement" => {
                scan_block(c, src, name, pos, best, depth + 1)
            }
            _ => {}
        }
    }
}

/// Type name of a declaration-like node (`struct tag` -> tag, `T` -> T).
fn decl_type<'s>(decl: Node, src: &'s [u8]) -> Option<&'s [u8]> {
    let t = decl.child_by_field_name("type")?;
    type_node_name(t, src).or_else(|| {
        // `struct { ... } table[4];`: the extractor names the type after
        // the first declarator.
        t.child_by_field_name("body")?;
        let (n, _, _) = declarator_name(decl.child_by_field_name("declarator")?)?;
        Some(text(src, n))
    })
}

/// Types `x` in `{ .x = 1 }`, `{ .a.x = 1 }`, `{ [2] = { .x = 1 } }` is a
/// member of.
fn designator_containers(r: &Resolver, d: Node, src: &[u8], depth: usize) -> Option<Types> {
    let pair = d.parent()?;
    let mut types = initializer_types(r, pair.parent()?, src, depth)?;
    for i in 0..pair.child_count() {
        let c = pair.child(i)?;
        if c.id() == d.id() {
            return Some(types);
        }
        if c.kind() == "field_designator" {
            types = r.field_types(&types, text(src, named_children(c).next()?), 0);
        }
    }
    None
}

/// Types of the object that `{ ... }` initializes.
fn initializer_types(r: &Resolver, list: Node, src: &[u8], depth: usize) -> Option<Types> {
    if depth > 16 || list.kind() != "initializer_list" {
        return None;
    }
    let p = list.parent()?;
    match p.kind() {
        "init_declarator" => decl_type(p.parent()?, src).map(|t| r.equivalents(t)),
        "compound_literal_expression" => {
            type_node_name(p.child_by_field_name("type")?, src).map(|t| r.equivalents(t))
        }
        // An element of an array has the type the whole array is known by.
        "initializer_list" => initializer_types(r, p, src, depth + 1),
        "initializer_pair" => {
            let last = (0..p.child_count())
                .filter_map(|i| p.child(i))
                .rfind(|c| c.kind() == "field_designator");
            match last {
                Some(d) => {
                    let base = designator_containers(r, d, src, depth + 1)?;
                    Some(r.field_types(&base, text(src, named_children(d).next()?), 0))
                }
                None => initializer_types(r, p.parent()?, src, depth + 1),
            }
        }
        _ => None,
    }
}

fn type_node_name<'s>(t: Node, src: &'s [u8]) -> Option<&'s [u8]> {
    match t.kind() {
        "struct_specifier" | "union_specifier" | "enum_specifier" | "class_specifier" => {
            t.child_by_field_name("name").map(|n| text(src, n))
        }
        "type_identifier" => Some(text(src, t)),
        "qualified_identifier" | "template_type" => t
            .child_by_field_name("name")
            .and_then(|n| type_node_name(n, src)),
        "type_descriptor" => t
            .child_by_field_name("type")
            .and_then(|n| type_node_name(n, src)),
        _ => None,
    }
}

/// Result of looking at the cursor position.
pub enum Outcome<'a> {
    /// Nothing to resolve (no identifier).
    Nothing,
    /// `#include` line: the matching files.
    Include(Vec<Location>),
    /// Local variable, parameter or label of the open document: byte offset
    /// of its name and byte range of its declaration (in the document).
    Local {
        name: usize,
        decl: std::ops::Range<usize>,
    },
    /// Name lookup: ranked best group of candidates (may be empty).
    Cands {
        resolver: Resolver<'a>,
        name: Vec<u8>,
        word: std::ops::Range<usize>,
        cands: Vec<Cand<'a>>,
        member: Member,
    },
}

/// What is known about a name selected with `.` or `->`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Member {
    /// Not a member, or the type is not known.
    Unknown,
    /// The candidates are members of the right type.
    Found,
    /// The type (known by these names) has no such member as far as the
    /// index knows: declared by a macro or in a base class.
    Missing(Types),
}

/// What a request is about: the position in an open document.
pub struct Query<'a> {
    pub ix: &'a Index,
    pub doc: &'a Doc,
    pub an: &'a Analysis,
    /// Other open documents that differ from what the index knows.
    pub others: &'a [LiveDoc],
    pub pos: Position,
    pub mode: Mode,
}

/// Main entry for definition/declaration requests.
/// The locations to jump to, and what is known about a member.
pub fn goto(q: &Query, parsers: &mut Parsers, opts: &ExtractOptions) -> (Vec<Location>, Member) {
    let (doc, an) = (q.doc, q.an);
    let found = match analyze(q, parsers, opts) {
        Outcome::Nothing => Vec::new(),
        Outcome::Include(v) => v,
        Outcome::Local { name, decl: _ } => {
            let raw = doc.text.as_bytes();
            let (ln, col) = an.li.position(raw, name);
            let w = word_at(raw, name).map_or(0, |w| utf16_len(&raw[w]) as u32);
            loc(&doc.uri, ln, col, w).into_iter().collect()
        }
        Outcome::Cands {
            resolver,
            cands,
            member,
            ..
        } => return (locations(&resolver, &cands), member),
    };
    (found, Member::Unknown)
}

/// Resolve what the cursor names, without turning it into locations.
pub fn analyze<'a>(q: &Query<'a>, parsers: &mut Parsers, opts: &ExtractOptions) -> Outcome<'a> {
    let (ix, doc, an, mode) = (q.ix, q.doc, q.an, q.mode);
    let r = Resolver::new(ix, doc, an, q.others);
    let src = &an.buf[..];
    // The text as written: in `src` macros the parser cannot digest are
    // blanked, but they can be looked up like anything else.
    let raw = doc.text.as_bytes();
    let offset = an.li.offset(raw, q.pos.line, q.pos.character);

    // 1. #include
    let line = an.li.line_of(offset);
    if let Some(inc) = an.includes.iter().find(|i| an.li.line_of(i.start) == line) {
        let res = include_targets(ix, doc, &String::from_utf8_lossy(&raw[inc.clone()]));
        if !res.is_empty() {
            return Outcome::Include(res);
        }
    }

    let Some(word) = word_at(raw, offset) else {
        return Outcome::Nothing;
    };
    let name = &raw[word.clone()];
    if let Some((param, directive)) = macro_param(raw, word.start, name) {
        return Outcome::Local {
            name: param,
            decl: directive,
        };
    }

    // A local declaration of something external: only if nothing else is
    // found.
    let mut external = None;
    let mut ctx = Ctx::Plain;
    let mut containers: Option<Vec<Vec<u8>>> = None;
    // Macro whose argument the cursor is on (`RUN_TEST_GROUP(G)`).
    let mut invoker: Option<Vec<u8>> = None;
    if let Some((tref, base)) = an.tree_at(offset, parsers, opts) {
        let root = tref.get().root_node();
        let chunk = &src[base..];
        let node = root.descendant_for_byte_range(word.start - base, word.end - base);
        if src[word.clone()] != *name {
            // Neutralized token: no syntax, but the scope is known.
            if let Some(l) =
                node.and_then(|n| find_local_at(root, n, word.start - base, chunk, name))
            {
                let local = l.outcome(base);
                if !l.external {
                    return local;
                }
                external = Some(local);
            }
        } else if let Some(node) =
            node.filter(|n| n.byte_range() == (word.start - base..word.end - base))
        {
            match node.kind() {
                "identifier" => {
                    if let Some(l) = find_local(root, node, chunk, name) {
                        let local = l.outcome(base);
                        if !l.external {
                            return local;
                        }
                        external = Some(local);
                    }
                    ctx = Ctx::Ident;
                    invoker = node
                        .parent()
                        .filter(|p| p.kind() == "argument_list")
                        .and_then(|p| p.parent())
                        .and_then(|c| c.child_by_field_name("function"))
                        .filter(|f| f.kind() == "identifier")
                        .map(|f| text(chunk, f).to_vec());
                }
                "field_identifier" => {
                    ctx = Ctx::Field;
                    containers = node.parent().and_then(|p| match p.kind() {
                        "field_expression" => {
                            expr_containers(&r, root, p.child_by_field_name("argument")?, chunk, 0)
                        }
                        "field_designator" => designator_containers(&r, p, chunk, 0),
                        _ => None,
                    });
                }
                "type_identifier" => {
                    // A macro next to a variable can make it look like a type.
                    let tag = node.parent().is_some_and(|p| {
                        p.kind().ends_with("_specifier") && p.kind() != "macro_type_specifier"
                    });
                    if let Some(l) =
                        find_local(root, node, chunk, name).filter(|l| !tag && !l.external)
                    {
                        return l.outcome(base);
                    }
                    ctx = match node.parent().map(|p| p.kind()) {
                        Some(
                            "struct_specifier" | "union_specifier" | "enum_specifier"
                            | "class_specifier",
                        ) => Ctx::Tag,
                        _ => Ctx::Type,
                    };
                }
                "statement_identifier" => {
                    if let Some(l) = find_label(root, node, chunk, name) {
                        let stmt = l.parent().unwrap_or(l);
                        return Outcome::Local {
                            name: base + l.start_byte(),
                            decl: base + l.start_byte()..base + l.end_byte().max(stmt.start_byte()),
                        };
                    }
                }
                "namespace_identifier" => ctx = Ctx::Type,
                _ => {}
            }
        }
    }
    if ctx == Ctx::Plain {
        ctx = textual_context(raw, word.start);
    }

    let mut cands = r.lookup(name);
    if let Some(local) = external.filter(|_| !cands.iter().any(|c| ctx.accepts(c))) {
        return local;
    }
    let mut member = Member::Unknown;
    if let Some(cs) = containers {
        let filtered: Vec<Cand> = cands
            .iter()
            .filter(|c| Ctx::Field.accepts(c) && cs.iter().any(|x| x == c.container))
            .cloned()
            .collect();
        member = if filtered.is_empty() {
            Member::Missing(cs)
        } else {
            cands = filtered;
            Member::Found
        };
    }
    // Members of other types are no answer, except in C++, where the member
    // may be inherited.
    if matches!(member, Member::Missing(_)) && an.lang != Lang::Cpp {
        // `#define Freq fc.freq` ... `node.Freq`
        cands.retain(|c| matches!(c.kind, SymKind::Macro | SymKind::MacroFn));
    }
    let mut cands = rank(cands, ctx, mode, member == Member::Found);
    if let Some(inv) = &invoker {
        prefer_related_macros(&mut cands, inv);
    }
    Outcome::Cands {
        resolver: r,
        name: name.to_vec(),
        word,
        cands,
        member,
    }
}

/// Field-access / tag context guessed from the text (no syntax tree, or
/// cursor inside a macro body).
fn textual_context(src: &[u8], start: usize) -> Ctx {
    let mut i = start;
    while i > 0 && (src[i - 1] == b' ' || src[i - 1] == b'\t') {
        i -= 1;
    }
    if i >= 1 && src[i - 1] == b'.' && !(i >= 2 && src[i - 2] == b'.') {
        return Ctx::Field;
    }
    if i >= 2 && &src[i - 2..i] == b"->" {
        return Ctx::Field;
    }
    for kw in [&b"struct"[..], b"union", b"enum", b"class"] {
        if i >= kw.len()
            && &src[i - kw.len()..i] == kw
            && (i == kw.len() || !crate::text::is_ident_char(src[i - kw.len() - 1]))
        {
            return Ctx::Tag;
        }
    }
    Ctx::Plain
}

fn find_label<'t>(root: Node<'t>, node: Node<'t>, src: &[u8], name: &[u8]) -> Option<Node<'t>> {
    let f = path_to(root, node)
        .into_iter()
        .rfind(|f| f.kind() == "function_definition")?;
    let body = f.child_by_field_name("body")?;
    let mut stack = vec![body];
    let mut steps = 0;
    while let Some(n) = stack.pop() {
        steps += 1;
        if steps > 200_000 {
            break;
        }
        if n.kind() == "labeled_statement" {
            if let Some(l) = n.child_by_field_name("label") {
                if text(src, l) == name {
                    return Some(l);
                }
            }
        }
        stack.extend(named_children(n));
    }
    None
}

/// Container names (struct/union types) of the value of expression `e`.
fn expr_containers(r: &Resolver, root: Node, e: Node, src: &[u8], depth: usize) -> Option<Types> {
    if depth > 16 {
        return None;
    }
    let sub = |e: Node| expr_containers(r, root, e, src, depth + 1);
    let set = match e.kind() {
        "identifier" => {
            let name = text(src, e);
            if let Some(l) = find_local(root, e, src, name) {
                return decl_type(l.decl, src).map(|t| r.equivalents(t));
            }
            r.value_types(name, 0)
        }
        "field_expression" => {
            let base = sub(e.child_by_field_name("argument")?)?;
            r.field_types(&base, text(src, e.child_by_field_name("field")?), 0)
        }
        "cast_expression" => r.equivalents(type_node_name(e.child_by_field_name("type")?, src)?),
        // The value of a call: what the function, macro or function pointer
        // returns, which is also the type of its declaration.
        "call_expression" => {
            let f = e.child_by_field_name("function")?;
            if f.kind() != "identifier" || find_local(root, f, src, text(src, f)).is_some() {
                return sub(f);
            }
            let args = e.child_by_field_name("arguments");
            r.call_types(text(src, f), |k| {
                sub(named_children(args?)
                    .filter(|a| a.kind() != "comment")
                    .nth(k)?)
            })
        }
        "parenthesized_expression" => return sub(named_children(e).next()?),
        "pointer_expression" | "subscript_expression" | "update_expression" => {
            return sub(e.child_by_field_name("argument")?);
        }
        "assignment_expression" => return sub(e.child_by_field_name("left")?),
        "comma_expression" => return sub(e.child_by_field_name("right")?),
        "conditional_expression" => {
            return e
                .child_by_field_name("consequence")
                .and_then(sub)
                .or_else(|| sub(e.child_by_field_name("alternative")?));
        }
        // `(p + 1)->x`, `(1 + p)->x`
        "binary_expression" => {
            return e
                .child_by_field_name("left")
                .and_then(sub)
                .or_else(|| sub(e.child_by_field_name("right")?));
        }
        _ => return None,
    };
    (!set.is_empty()).then_some(set)
}

/// `typedef struct X { ... } X;` gives two results for one type: only keep
/// the struct.
fn drop_typedefs_of_tags(mut cands: Vec<Cand>) -> Vec<Cand> {
    fn place<'c>(c: &Cand<'c>) -> Option<&'c str> {
        c.file.map(|f| f.key.as_str())
    }
    let tags: Vec<_> = cands
        .iter()
        .filter(|c| c.kind.is_tag() && c.def)
        .map(place)
        .collect();
    if !tags.is_empty() {
        cands.retain(|c| c.kind != SymKind::Typedef || !tags.contains(&place(c)));
    }
    cands
}

/// Context filter, definition/declaration preference, priority grouping:
/// the best group of equivalent candidates, best first, without duplicates,
/// at most `DEFINITION_MAX_RESULTS`.
///
/// `members`: the candidates are members of the types an expression may have
/// (`#if` alternatives of a typedef). Each type keeps its best ones.
pub fn rank<'a>(cands: Vec<Cand<'a>>, ctx: Ctx, mode: Mode, members: bool) -> Vec<Cand<'a>> {
    if cands.is_empty() {
        return Vec::new();
    }
    let by_ctx: Vec<Cand> = cands.iter().filter(|c| ctx.accepts(c)).cloned().collect();
    let cands = if by_ctx.is_empty() { cands } else { by_ctx };
    let cands = drop_typedefs_of_tags(cands);
    let want_def = mode == Mode::Definition;
    let preferred: Vec<Cand> = cands
        .iter()
        .filter(|c| c.def == want_def)
        .cloned()
        .collect();
    let mut cands = if preferred.is_empty() {
        cands
    } else {
        preferred
    };
    cands.sort_by(|a, b| {
        (
            a.priority(),
            a.file.map(|f| f.path.as_str()).unwrap_or(""),
            a.line,
            a.col,
        )
            .cmp(&(
                b.priority(),
                b.file.map(|f| f.path.as_str()).unwrap_or(""),
                b.line,
                b.col,
            ))
    });
    // Only the best priority group ("equivalent" results) is returned.
    let mut best: Vec<(&[u8], _)> = Vec::new();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for c in cands {
        let group: &[u8] = match members && !c.kind.is_macro() {
            true => c.container,
            false => b"",
        };
        match best.iter().find(|b| b.0 == group) {
            Some(b) if b.1 != c.priority() => continue,
            Some(_) => {}
            None => best.push((group, c.priority())),
        }
        let key = (c.file.map(|f| f.key.as_str()).unwrap_or(""), c.line, c.col);
        if !seen.insert(key) {
            continue;
        }
        out.push(c);
        if out.len() >= DEFINITION_MAX_RESULTS {
            break;
        }
    }
    out
}

/// Among macro-declared candidates, keep those declared by the macros that
/// share the most `_`-separated words with the macro being invoked at the
/// cursor: `RUN_TEST_GROUP(G)` prefers `TEST_GROUP(G)` and
/// `TEST_GROUP_RUNNER(G)` over `TEST_SETUP(G)`.
fn prefer_related_macros(cands: &mut Vec<Cand>, invoker: &[u8]) {
    if cands.len() < 2 || cands.iter().any(|c| c.kind != SymKind::MacroDecl) {
        return;
    }
    let words = |b: &[u8]| -> Vec<Vec<u8>> {
        b.split(|&c| c == b'_')
            .filter(|w| !w.is_empty())
            .map(|w| w.to_ascii_lowercase())
            .collect()
    };
    let inv = words(invoker);
    let score = |c: &Cand| {
        words(c.container)
            .iter()
            .filter(|w| inv.contains(w))
            .count()
    };
    let best = cands.iter().map(score).max().unwrap_or(0);
    if best > 0 {
        cands.retain(|c| score(c) == best);
    }
}

/// Locations of ranked candidates.
pub fn locations(r: &Resolver, cands: &[Cand]) -> Vec<Location> {
    cands.iter().filter_map(|c| r.location(c)).collect()
}

/// Files matching an `#include` path, best first.
pub fn include_targets(ix: &Index, doc: &Doc, inc: &str) -> Vec<Location> {
    let suffix = include_suffix(inc.trim());
    if suffix.is_empty() {
        return Vec::new();
    }
    // Relative to the including file first.
    let relative = doc
        .path
        .as_deref()
        .and_then(Path::parent)
        .map(|d| crate::uri::path_key(&d.join(inc.trim())));
    let mut hits: Vec<&FileRec> = ix
        .live_files()
        .map(|(_, f)| f)
        .filter(|f| key_ends_with(&f.key, &suffix))
        .collect();
    if let Some(rel) = &relative {
        let rel = normalize_key(rel);
        if let Some(f) = hits.iter().find(|f| f.key == rel) {
            let f = *f;
            hits = vec![f];
        }
    }
    hits.sort_by(|a, b| {
        (a.deprioritized, a.path.len(), &a.path).cmp(&(b.deprioritized, b.path.len(), &b.path))
    });
    hits.iter()
        .take(DEFINITION_MAX_RESULTS)
        .filter_map(|f| loc(&path_to_uri(Path::new(&f.path)), 0, 0, 0))
        .collect()
}

/// Resolve `.` and `..` components lexically in a path key.
fn normalize_key(k: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for p in k.split(SEP) {
        match p {
            "." => {}
            ".." if parts.len() > 1 => {
                parts.pop();
            }
            _ => parts.push(p),
        }
    }
    parts.join(&SEP.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffix_matching() {
        let s = native_suffix("sub/x.h");
        let k = |p: &str| p.replace('/', &SEP.to_string());
        assert!(key_ends_with(&k("/r/a/sub/x.h"), &s));
        assert!(!key_ends_with(&k("/r/a/mysub/x.h"), &s));
        assert!(key_ends_with(&k("/r/x.h"), &native_suffix("x.h")));
        assert!(!key_ends_with(&k("/r/ax.h"), &native_suffix("x.h")));
        assert_eq!(normalize_key(&k("/r/a/../b/./c.h")), k("/r/b/c.h"));
        assert_eq!(
            include_suffix("../../common/types.h"),
            native_suffix("common/types.h")
        );
        assert_eq!(include_suffix("./../x.h"), native_suffix("x.h"));
        assert_eq!(include_suffix(".hidden/x.h"), native_suffix(".hidden/x.h"));
        assert_eq!(include_suffix(".."), native_suffix(".."));
    }

    #[test]
    fn textual_contexts() {
        assert_eq!(textual_context(b"a.b", 2), Ctx::Field);
        assert_eq!(textual_context(b"a->b", 3), Ctx::Field);
        assert_eq!(textual_context(b"struct  S", 8), Ctx::Tag);
        assert_eq!(textual_context(b"mystruct S", 9), Ctx::Plain);
        assert_eq!(textual_context(b"x", 0), Ctx::Plain);
    }
}
