//! A small, error tolerant C lexer that never depends on a successful parse.
//!
//! One pass over the raw bytes collects:
//! * every `#define` (object-like and function-like) — macros are never lost,
//!   whatever the compiler dialect;
//! * `#include` targets;
//! * the set of identifiers used in the file (for the references pre-filter);
//! * "neutralization" edits that make compiler specific syntax digestible for
//!   tree-sitter without moving any byte: GHS/IAR/CC-RH keywords such as
//!   `__interrupt` or `__packed` are blanked, IAR `@ address` clauses are
//!   blanked, `#pragma asm ... #pragma endasm` blocks are blanked and the
//!   AUTOSAR compiler-abstraction macros (`FUNC(void, CODE) f(...)`,
//!   `VAR(uint8, X) v`, `P2VAR(T, A, B) p`, ...) are rewritten in place to the
//!   plain C they stand for.
//!
//! What cannot be decided from single tokens (unknown macros, conditionals in
//! the middle of a declaration, ...) is left to [`crate::dialect`].

use std::ops::Range;

use crate::text::{is_ident_char, is_ident_start};

/// How a configured keyword is neutralized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KwKind {
    /// Blank the identifier.
    Blank,
    /// Blank the identifier and its parenthesized argument list.
    BlankCall,
    /// AUTOSAR `FUNC(type, class)` / `VAR` / `CONST`: keep only `type`.
    AsrType,
    /// AUTOSAR `P2VAR(type, a, b)` & co: becomes `type *`.
    AsrPtr,
    /// AUTOSAR `P2FUNC(rettype, class, name)`: becomes `rettype (*name)`.
    AsrFuncPtr,
}

/// Default compiler-specific keywords that tree-sitter-c does not know and
/// that would otherwise derail parsing (GHS, IAR, Renesas CC-RH, ...).
pub const DEFAULT_BLANK_KEYWORDS: &[&str] = &[
    "__interrupt",
    "__packed",
    "__no_init",
    "__ramfunc",
    "__root",
    "__weak",
    "__irq",
    "__fiq",
    "__swi",
    "__nested",
    "__monitor",
    "__task",
    "__noreturn",
    "__intrinsic",
    "__nounwind",
    "__far",
    "__near",
    "__huge",
    "__tiny",
    "__saddr",
    "__callt",
    "__sfr",
    "__evenaccess",
    "__sync",
    "__fast_interrupt",
    "__fastint",
    "__ghs_noprofile",
    "__farcall",
    "__nearcall",
    "__data16",
    "__data20",
    "__data24",
    "__data32",
    "__regvar",
    "__no_bit_access",
    "__noinline",
    "__absolute",
    "__flash",
    "__eeprom",
    "__tiny_func",
    "__near_func",
    "__far_func",
    "__banked_func",
    "STATIC",
    "INLINE",
    "LOCAL_INLINE",
];

const DEFAULT_BLANK_CALLS: &[&str] = &["_Pragma", "__pragma"];

const ASR_TYPE: &[&str] = &["FUNC", "VAR", "CONST"];
const ASR_PTR: &[&str] = &[
    "P2VAR",
    "P2CONST",
    "CONSTP2VAR",
    "CONSTP2CONST",
    "FUNC_P2VAR",
    "FUNC_P2CONST",
];
const ASR_FPTR: &[&str] = &["P2FUNC", "CONSTP2FUNC"];

/// Set of identifiers with special treatment, looked up by hash.
#[derive(Debug, Clone)]
pub struct KeywordSet {
    entries: Vec<(u64, Box<[u8]>, KwKind)>,
}

impl Default for KeywordSet {
    fn default() -> Self {
        Self::new(&[], true)
    }
}

impl KeywordSet {
    /// `extra`: user keywords; an entry ending in `()` is blanked together
    /// with its argument list.
    pub fn new(extra: &[String], autosar: bool) -> Self {
        let mut entries: Vec<(u64, Box<[u8]>, KwKind)> = Vec::new();
        let mut add = |s: &str, k: KwKind| {
            let b = s.as_bytes();
            if b.is_empty() || !is_ident_start(b[0]) || !b.iter().all(|&c| is_ident_char(c)) {
                return;
            }
            entries.push((crate::hash::hash_bytes(b), b.into(), k));
        };
        for k in DEFAULT_BLANK_KEYWORDS {
            add(k, KwKind::Blank);
        }
        for k in DEFAULT_BLANK_CALLS {
            add(k, KwKind::BlankCall);
        }
        if autosar {
            for k in ASR_TYPE {
                add(k, KwKind::AsrType);
            }
            for k in ASR_PTR {
                add(k, KwKind::AsrPtr);
            }
            for k in ASR_FPTR {
                add(k, KwKind::AsrFuncPtr);
            }
        }
        for e in extra {
            let e = e.trim();
            if let Some(name) = e.strip_suffix("()") {
                add(name.trim(), KwKind::BlankCall);
            } else {
                add(e, KwKind::Blank);
            }
        }
        // Later entries (user) win over defaults for the same identifier.
        entries.reverse();
        entries.sort_by_key(|e| e.0);
        entries.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        KeywordSet { entries }
    }

    fn lookup(&self, ident: &[u8], h: u64) -> Option<KwKind> {
        let i = self.entries.partition_point(|e| e.0 < h);
        self.entries[i..]
            .iter()
            .take_while(|e| e.0 == h)
            .find(|e| &*e.1 == ident)
            .map(|e| e.2)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacroDef {
    pub name: Range<usize>,
    pub function_like: bool,
    /// Type hint taken from the body, e.g. `st_rscfd` for
    /// `#define RSCFD0 (*(volatile struct st_rscfd *)0xFFD00000)`.
    pub ty: Option<Range<usize>>,
    /// Members selected from it: `#define CFG0 (RSCFD0.CH[0].CFG)`.
    pub fields: Vec<Range<usize>>,
    /// The parameter `ty` is, e.g. 0 for `#define STATE(p) ((p)->state)`.
    pub param: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// Replace ASCII bytes (except line breaks) in the range by spaces.
    Blank(Range<usize>),
    /// Overwrite bytes at the position (only ASCII positions are touched).
    Put(usize, &'static [u8]),
}

#[derive(Debug, Default)]
pub struct ScanResult {
    pub macros: Vec<MacroDef>,
    /// Byte range of the path inside `#include "..."` / `<...>`.
    pub includes: Vec<Range<usize>>,
    pub edits: Vec<Edit>,
    /// Something only C++ has (`class X {`, `template <`, ...) outside
    /// `#ifdef __cplusplus`.
    pub cpp: bool,
}

const QUALIFIERS: &[&[u8]] = &[
    b"volatile",
    b"const",
    b"__far",
    b"__near",
    b"restrict",
    b"__restrict",
];
const NOT_TYPE_NAMES: &[&[u8]] = &[
    b"unsigned",
    b"signed",
    b"int",
    b"char",
    b"short",
    b"long",
    b"void",
    b"float",
    b"double",
    b"struct",
    b"union",
    b"enum",
    b"sizeof",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    None,
    Define,
    Include,
    Other,
}

/// What the last tokens of the code say about a following `{`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lead {
    None,
    /// `extern`
    Extern,
    /// `extern "C"` or `namespace ...`: the block does not nest.
    Block,
}

/// Tokens kept of the body of a `#define`.
const MAX_BODY: usize = 64;

/// Body token of a `#define`, for the type hint.
#[derive(Clone)]
enum BodyTok {
    Ident(Range<usize>),
    Punct(u8),
}

/// Whether `word`, the first one on a line and ending at `at`, starts
/// something that is not C. These words are valid names in C.
fn only_cpp(word: &[u8], text: &[u8], at: usize) -> bool {
    let next = |i: usize| {
        let s = skip_ws(text, i);
        let e = s + text[s..].iter().take_while(|&&b| is_ident_char(b)).count();
        (s, e)
    };
    match word {
        b"class" => {
            let (s, e) = next(at);
            let after = text.get(skip_ws(text, e));
            // `class X {`, `class X : Y`, `class X;`, `class API X`
            s < e && after.is_some_and(|&b| matches!(b, b'{' | b':' | b';') || is_ident_start(b))
        }
        b"namespace" => {
            let (_, e) = next(at);
            matches!(text.get(skip_ws(text, e)), Some(b'{' | b':'))
        }
        b"template" => text.get(skip_ws(text, at)) == Some(&b'<'),
        b"using" => {
            let (s, e) = next(at);
            &text[s..e] == b"namespace" || s < e && text.get(skip_ws(text, e)) == Some(&b'=')
        }
        _ => false,
    }
}

/// Scan `text`. `on_ident` is called with every identifier (for the
/// references bloom filter): `(identifier, hash, offset, brace depth)`. The
/// depth is that of the surrounding code (0 = top level), also inside
/// directives; `extern "C" {` and `namespace x {` do not count.
#[allow(unused_assignments)]
pub fn scan(
    text: &[u8],
    keywords: &KeywordSet,
    mut on_ident: impl FnMut(&[u8], u64, usize, u32),
) -> ScanResult {
    let mut r = ScanResult::default();
    let n = text.len();
    let mut i = 0usize;
    let mut at_line_start = true;
    let mut dir = Dir::None;
    let mut dir_start = 0usize;
    let mut dir_tokens = 0usize; // tokens seen after the directive name
    let mut cur_macro: Option<MacroDef> = None;
    let mut body: Vec<BodyTok> = Vec::new();
    let mut params: Vec<Range<usize>> = Vec::new(); // the first few
    let mut asm_start: Option<usize> = None;
    let mut brace = 0u32;
    // Depth at every open `#if` (its branches are alternatives), and whether
    // it tests `__cplusplus`.
    let mut conds: Vec<(u32, bool)> = Vec::new();
    // Depths at which a transparent block (`extern "C" {`) was opened.
    let mut transparent: Vec<u32> = Vec::new();
    let mut lead = Lead::None;

    macro_rules! end_directive {
        () => {{
            if let Some(mut m) = cur_macro.take() {
                match member_chain(text, &body) {
                    Some((base, fields)) => (m.ty, m.fields) = (Some(base), fields),
                    None => m.ty = type_hint(text, &body),
                }
                if let Some(ty) = &m.ty {
                    let same = |p: &Range<usize>| text[p.clone()] == text[ty.clone()];
                    m.param = params.iter().position(same).map(|k| k as u8);
                }
                r.macros.push(m);
            }
            body.clear();
            dir = Dir::None;
        }};
    }

    while i < n {
        let b = text[i];
        match b {
            b' ' | b'\t' | 0x0b | 0x0c => {
                i += 1;
            }
            b'\n' | b'\r' => {
                i += if b == b'\r' && i + 1 < n && text[i + 1] == b'\n' {
                    2
                } else {
                    1
                };
                if dir != Dir::None {
                    end_directive!();
                }
                at_line_start = true;
            }
            b'\\' => {
                // Line continuation: skip backslash + newline.
                let mut j = i + 1;
                while j < n && (text[j] == b' ' || text[j] == b'\t') {
                    j += 1;
                }
                if j < n && (text[j] == b'\n' || text[j] == b'\r') {
                    j += if text[j] == b'\r' && j + 1 < n && text[j + 1] == b'\n' {
                        2
                    } else {
                        1
                    };
                    i = j;
                } else {
                    i += 1;
                }
            }
            b'/' if i + 1 < n && text[i + 1] == b'/' => {
                // Line comment (honours backslash continuation).
                let mut j = i + 2;
                while j < n {
                    let c = text[j];
                    if c == b'\n' || c == b'\r' {
                        let mut k = j;
                        while k > i + 2 && (text[k - 1] == b' ' || text[k - 1] == b'\t') {
                            k -= 1;
                        }
                        if text[k - 1] == b'\\' {
                            j += if c == b'\r' && j + 1 < n && text[j + 1] == b'\n' {
                                2
                            } else {
                                1
                            };
                            continue;
                        }
                        break;
                    }
                    j += 1;
                }
                i = j;
            }
            b'/' if i + 1 < n && text[i + 1] == b'*' => {
                i = match memchr::memmem::find(&text[i + 2..], b"*/") {
                    Some(p) => i + 2 + p + 2,
                    None => n,
                };
            }
            b'"' | b'\'' => {
                let end = skip_quoted(text, i);
                if dir == Dir::Include && b == b'"' && dir_tokens == 0 {
                    r.includes.push(i + 1..end.saturating_sub(1).max(i + 1));
                }
                if dir != Dir::None {
                    dir_tokens += 1;
                } else {
                    lead = if lead == Lead::Extern {
                        Lead::Block
                    } else {
                        Lead::None
                    };
                }
                at_line_start = false;
                i = end;
            }
            b'<' if dir == Dir::Include && dir_tokens == 0 => {
                let mut j = i + 1;
                while j < n && text[j] != b'>' && text[j] != b'\n' && text[j] != b'\r' {
                    j += 1;
                }
                r.includes.push(i + 1..j);
                dir_tokens += 1;
                i = if j < n && text[j] == b'>' { j + 1 } else { j };
            }
            b'#' if at_line_start => {
                at_line_start = false;
                dir_start = i;
                let mut j = i + 1;
                while j < n && (text[j] == b' ' || text[j] == b'\t') {
                    j += 1;
                }
                let ns = j;
                while j < n && is_ident_char(text[j]) {
                    j += 1;
                }
                let name = &text[ns..j];
                dir_tokens = 0;
                dir = match name {
                    b"define" => Dir::Define,
                    b"include" | b"include_next" | b"import" => Dir::Include,
                    _ => Dir::Other,
                };
                match name {
                    b"if" | b"ifdef" | b"ifndef" => {
                        let e = memchr::memchr2(b'\n', b'\r', &text[j..]).map_or(n, |p| j + p);
                        let cpp = memchr::memmem::find(&text[j..e], b"__cplusplus").is_some();
                        conds.push((brace, cpp));
                    }
                    b"elif" | b"else" | b"elifdef" | b"elifndef" => {
                        if let Some(&(d, _)) = conds.last() {
                            brace = d;
                        }
                    }
                    b"endif" => {
                        conds.pop();
                    }
                    b"pragma" => {
                        let mut k = j;
                        while k < n && (text[k] == b' ' || text[k] == b'\t') {
                            k += 1;
                        }
                        let ws = k;
                        while k < n && is_ident_char(text[k]) {
                            k += 1;
                        }
                        match &text[ws..k] {
                            b"asm" if asm_start.is_none() => {
                                let mut e = k;
                                while e < n && text[e] != b'\n' && text[e] != b'\r' {
                                    e += 1;
                                }
                                asm_start = Some(e);
                            }
                            b"endasm" => {
                                if let Some(s) = asm_start.take() {
                                    r.edits.push(Edit::Blank(s..dir_start));
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
                if dir == Dir::Define {
                    // Macro name.
                    let s = skip_blank(text, j);
                    if s < n && is_ident_start(text[s]) {
                        let mut k = s;
                        while k < n && is_ident_char(text[k]) {
                            k += 1;
                        }
                        let fl = k < n && text[k] == b'(';
                        on_ident(&text[s..k], crate::hash::hash_bytes(&text[s..k]), s, brace);
                        params.clear();
                        cur_macro = Some(MacroDef {
                            name: s..k,
                            function_like: fl,
                            ty: None,
                            fields: Vec::new(),
                            param: None,
                        });
                        // The parameter list is not part of the body.
                        while fl && k < n && text[k] != b')' {
                            let from = k;
                            k = skip_blank(text, k + 1);
                            if k >= n || matches!(text[k], b'\n' | b'\r') {
                                break;
                            }
                            if is_ident_start(text[k]) {
                                let p = k;
                                while k < n && is_ident_char(text[k]) {
                                    k += 1;
                                }
                                let id = &text[p..k];
                                on_ident(id, crate::hash::hash_bytes(id), p, brace);
                                if params.len() < 9 {
                                    params.push(p..k);
                                }
                                k -= 1; // the loop steps over one byte
                            }
                            debug_assert!(k > from);
                        }
                        if k < n && text[k] == b')' {
                            k += 1;
                        }
                        j = k;
                    }
                }
                i = j;
            }
            _ if is_ident_start(b) => {
                let first = std::mem::take(&mut at_line_start);
                let s = i;
                while i < n && is_ident_char(text[i]) {
                    i += 1;
                }
                // String literal prefixes: L"..", u8'..', ...
                if i < n
                    && (text[i] == b'"' || text[i] == b'\'')
                    && matches!(
                        &text[s..i],
                        b"L" | b"u" | b"U" | b"u8" | b"R" | b"LR" | b"uR" | b"UR" | b"u8R"
                    )
                {
                    i = skip_quoted(text, i);
                    continue;
                }
                let ident = &text[s..i];
                let h = crate::hash::hash_bytes(ident);
                on_ident(ident, h, s, brace);
                match dir {
                    Dir::None => {
                        if first && !r.cpp && conds.iter().all(|c| !c.1) {
                            r.cpp = only_cpp(ident, text, i);
                        }
                        lead = match ident {
                            b"extern" => Lead::Extern,
                            b"namespace" => Lead::Block,
                            _ if lead == Lead::Block => Lead::Block,
                            _ => Lead::None,
                        };
                        if let Some(kind) = keywords.lookup(ident, h) {
                            i = neutralize(text, s, i, kind, &mut r.edits);
                        }
                    }
                    Dir::Define => {
                        dir_tokens += 1;
                        if body.len() < MAX_BODY {
                            body.push(BodyTok::Ident(s..i));
                        }
                    }
                    _ => dir_tokens += 1,
                }
            }
            b'0'..=b'9' => {
                at_line_start = false;
                i = skip_number(text, i);
                if dir == Dir::None {
                    lead = Lead::None;
                } else {
                    dir_tokens += 1;
                    if dir == Dir::Define && body.len() < MAX_BODY {
                        body.push(BodyTok::Punct(b'0'));
                    }
                }
            }
            b'@' if dir == Dir::None => {
                // IAR absolute placement: `int x @ 0x100;` / `void f(void) @ "SEC" {`
                let mut j = i + 1;
                while j < n && !matches!(text[j], b';' | b'=' | b'{' | b',' | b'\n' | b'\r') {
                    if text[j] == b'"' {
                        j = skip_quoted(text, j);
                    } else if is_ident_char(text[j]) {
                        let s = j;
                        while j < n && is_ident_char(text[j]) {
                            j += 1;
                        }
                        // `int x @ REG_ADDR;`
                        if is_ident_start(text[s]) {
                            let id = &text[s..j];
                            on_ident(id, crate::hash::hash_bytes(id), s, brace);
                        }
                    } else {
                        j += 1;
                    }
                }
                r.edits.push(Edit::Blank(i..j));
                at_line_start = false;
                i = j;
            }
            _ => {
                at_line_start = false;
                if dir == Dir::None {
                    match b {
                        b'{' if lead == Lead::Block => transparent.push(brace),
                        b'{' => brace = brace.saturating_add(1),
                        b'}' if transparent.last() == Some(&brace) => {
                            transparent.pop();
                        }
                        b'}' => brace = brace.saturating_sub(1),
                        _ => {}
                    }
                    if b != b':' {
                        lead = Lead::None;
                    }
                } else {
                    dir_tokens += 1;
                    if dir == Dir::Define && body.len() < MAX_BODY {
                        body.push(BodyTok::Punct(b));
                    }
                }
                i += 1;
            }
        }
    }
    if dir != Dir::None {
        end_directive!();
    }
    r
}

/// Whether the declaration that ended before `i` is followed by more
/// declarations and then `{`: the parameter declarations of a K&R function.
pub(crate) fn knr_params_follow(text: &[u8], i: usize) -> bool {
    let mut p = i;
    let limit = (i + 4096).min(text.len());
    for _ in 0..32 {
        p = skip_ws(text, p);
        if text.get(p) == Some(&b'{') {
            return true;
        }
        while p < limit && !matches!(text[p], b';' | b'{' | b'}' | b'=' | b'#' | b'"') {
            p = if text[p] == b'/' {
                skip_ws(text, p).max(p + 1)
            } else {
                p + 1
            };
        }
        if p >= limit || text[p] != b';' {
            return false;
        }
        p += 1;
    }
    false
}

/// Skip blanks, block comments and line continuations inside a directive.
pub(crate) fn skip_blank(text: &[u8], mut i: usize) -> usize {
    loop {
        match &text[i.min(text.len())..] {
            [b' ' | b'\t' | 0x0b | 0x0c, ..] => i += 1,
            [b'\\', b'\r', b'\n', ..] => i += 3,
            [b'\\', b'\n' | b'\r', ..] => i += 2,
            [b'/', b'*', rest @ ..] => match memchr::memmem::find(rest, b"*/") {
                Some(p) => i += p + 4,
                None => return text.len(),
            },
            _ => return i,
        }
    }
}

/// End of the string or character literal whose quote is at `i`: after the
/// matching quote or at an unescaped line end.
pub(crate) fn skip_quoted(text: &[u8], i: usize) -> usize {
    if let Some(end) = skip_raw_string(text, i) {
        return end;
    }
    let q = text[i];
    let n = text.len();
    let mut j = i + 1;
    while j < n {
        match text[j] {
            b'\\' if text[j + 1..].starts_with(b"\r\n") => j += 3,
            b'\\' => j += 2,
            b'\n' | b'\r' => return j,
            c if c == q => return j + 1,
            _ => j += 1,
        }
    }
    n
}

/// C++ `R"tag( ... )tag"` with the quote at `i` (also `LR"`, `u8R"`, ...).
fn skip_raw_string(text: &[u8], i: usize) -> Option<usize> {
    if text[i] != b'"' || i == 0 || text[i - 1] != b'R' {
        return None;
    }
    let start = text[..i]
        .iter()
        .rposition(|&b| !is_ident_char(b))
        .map_or(0, |p| p + 1);
    if !matches!(&text[start..i], b"R" | b"LR" | b"uR" | b"UR" | b"u8R") {
        return None;
    }
    let rest = &text[i + 1..];
    let open = rest.iter().take(17).position(|&b| b == b'(')?;
    let tag = &rest[..open];
    if tag
        .iter()
        .any(|b| matches!(b, b' ' | b')' | b'\\' | b'"') || b.is_ascii_control())
    {
        return None;
    }
    let close = [b")", tag, b"\""].concat();
    let end = memchr::memmem::find(&rest[open..], &close)?;
    Some(i + 1 + open + end + close.len())
}

pub(crate) fn skip_number(text: &[u8], mut i: usize) -> usize {
    let n = text.len();
    while i < n {
        let c = text[i];
        if c.is_ascii_alphanumeric() || c == b'_' || c == b'.' {
            if matches!(c, b'e' | b'E' | b'p' | b'P')
                && i + 1 < n
                && matches!(text[i + 1], b'+' | b'-')
            {
                i += 2;
                continue;
            }
            i += 1;
        } else if c == b'\'' && i + 1 < n && text[i + 1].is_ascii_alphanumeric() {
            i += 1; // C++14 digit separator
        } else {
            break;
        }
    }
    i
}

/// Skip whitespace and comments (not line breaks inside directives: callers
/// only use this in code context).
pub(crate) fn skip_ws(text: &[u8], mut i: usize) -> usize {
    let n = text.len();
    while i < n {
        match text[i] {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => i += 1,
            b'/' if i + 1 < n && text[i + 1] == b'*' => {
                i = match memchr::memmem::find(&text[i + 2..], b"*/") {
                    Some(p) => i + 2 + p + 2,
                    None => n,
                };
            }
            b'/' if i + 1 < n && text[i + 1] == b'/' => {
                while i < n && text[i] != b'\n' && text[i] != b'\r' {
                    i += 1;
                }
            }
            _ => break,
        }
    }
    i
}

/// Parse a parenthesized argument list starting at `open` (`(`). Returns the
/// index of the closing paren and the trimmed byte span of each top-level
/// argument. Gives up on anything that does not look like a short list.
fn paren_args(text: &[u8], open: usize) -> Option<(usize, Vec<Range<usize>>)> {
    let n = text.len();
    let limit = (open + 4096).min(n);
    let mut depth = 0i32;
    let mut args = Vec::new();
    let mut arg_start = open + 1;
    let mut j = open;
    while j < limit {
        match text[j] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    args.push(trim(text, arg_start..j));
                    return Some((j, args));
                }
            }
            b',' if depth == 1 => {
                args.push(trim(text, arg_start..j));
                arg_start = j + 1;
            }
            b';' | b'{' | b'}' | b'#' => return None,
            b'"' | b'\'' => {
                j = skip_quoted(text, j);
                continue;
            }
            b'/' if j + 1 < n && (text[j + 1] == b'*' || text[j + 1] == b'/') => {
                j = skip_ws(text, j);
                continue;
            }
            _ => {}
        }
        j += 1;
    }
    None
}

fn trim(text: &[u8], r: Range<usize>) -> Range<usize> {
    let mut s = r.start;
    let mut e = r.end;
    while s < e && text[s].is_ascii_whitespace() {
        s += 1;
    }
    while e > s && text[e - 1].is_ascii_whitespace() {
        e -= 1;
    }
    s..e
}

/// Emit edits for a keyword occurrence at `s..e`; returns where scanning
/// continues (unchanged `e` so that argument identifiers are still seen).
fn neutralize(text: &[u8], s: usize, e: usize, kind: KwKind, edits: &mut Vec<Edit>) -> usize {
    match kind {
        KwKind::Blank => edits.push(Edit::Blank(s..e)),
        KwKind::BlankCall => {
            let o = skip_ws(text, e);
            if o < text.len() && text[o] == b'(' {
                if let Some((close, _)) = paren_args(text, o) {
                    edits.push(Edit::Blank(s..close + 1));
                    return close + 1;
                }
            }
            edits.push(Edit::Blank(s..e));
        }
        KwKind::AsrType | KwKind::AsrPtr | KwKind::AsrFuncPtr => {
            let o = skip_ws(text, e);
            if o >= text.len() || text[o] != b'(' {
                return e;
            }
            let Some((close, args)) = paren_args(text, o) else {
                return e;
            };
            let want = if kind == KwKind::AsrType { 2 } else { 3 };
            if args.len() != want || args.iter().any(|a| a.is_empty()) {
                return e;
            }
            let a0 = args[0].clone();
            edits.push(Edit::Blank(s..a0.start));
            match kind {
                KwKind::AsrType => edits.push(Edit::Blank(a0.end..close + 1)),
                KwKind::AsrPtr => {
                    edits.push(Edit::Blank(a0.end..close));
                    edits.push(Edit::Put(close, b"*"));
                }
                _ => {
                    // rettype, class, name  ->  rettype (*name)
                    let a2 = args[2].clone();
                    if a2.start < a0.end + 2 {
                        return e;
                    }
                    edits.push(Edit::Blank(a0.end..a2.start));
                    edits.push(Edit::Put(a0.end, b"(*"));
                }
            }
        }
    }
    e
}

/// Apply neutralization edits in place. Only ASCII bytes other than line
/// breaks are modified, so line/column positions are unchanged.
pub fn apply_edits(buf: &mut [u8], edits: &[Edit]) {
    let n = buf.len();
    for e in edits {
        match e {
            Edit::Blank(r) => {
                for b in &mut buf[r.start.min(n)..r.end.min(n)] {
                    if b.is_ascii() && *b != b'\n' && *b != b'\r' {
                        *b = b' ';
                    }
                }
            }
            Edit::Put(p, bytes) => {
                for (k, &c) in bytes.iter().enumerate() {
                    if let Some(b) = buf.get_mut(p + k) {
                        if b.is_ascii() && *b != b'\n' && *b != b'\r' {
                            *b = c;
                        }
                    }
                }
            }
        }
    }
}

/// A macro body that selects a member: the name its type starts from (a
/// variable, macro or type) and the members, e.g. `RSCFD0`, `CH`, `CFG` for
/// `(RSCFD0.CH[(n)].CFG)`.
fn member_chain(text: &[u8], body: &[BodyTok]) -> Option<(Range<usize>, Vec<Range<usize>>)> {
    if body.len() >= MAX_BODY
        || !body
            .iter()
            .any(|t| matches!(t, BodyTok::Punct(b'.' | b'>')))
    {
        return None;
    }
    let mut p = ChainParser {
        text,
        toks: body,
        at: 0,
        fields: Vec::new(),
    };
    let base = p.expression(0)?;
    (p.at == body.len() && !p.fields.is_empty()).then_some((base?, p.fields))
}

struct ChainParser<'a> {
    text: &'a [u8],
    toks: &'a [BodyTok],
    at: usize,
    fields: Vec<Range<usize>>,
}

impl ChainParser<'_> {
    fn eat(&mut self, c: u8) -> bool {
        let ok = matches!(self.toks.get(self.at), Some(BodyTok::Punct(p)) if *p == c);
        self.at += ok as usize;
        ok
    }

    fn ident(&mut self) -> Option<Range<usize>> {
        let Some(BodyTok::Ident(r)) = self.toks.get(self.at) else {
            return None;
        };
        self.at += 1;
        Some(r.clone())
    }

    /// Skip to the token after the bracket that closes the open one.
    fn skip_brackets(&mut self) -> Option<()> {
        let mut depth = 1;
        while depth > 0 {
            match self.toks.get(self.at)? {
                BodyTok::Punct(b'(' | b'[') => depth += 1,
                BodyTok::Punct(b')' | b']') => depth -= 1,
                _ => {}
            }
            self.at += 1;
        }
        Some(())
    }

    /// `(volatile struct st_x *)`: the name of the type.
    fn cast(&mut self) -> Option<Range<usize>> {
        let start = self.at;
        let mut name: Option<Range<usize>> = None;
        let mut tagged = false;
        if self.eat(b'(') {
            while let Some(r) = self.ident() {
                let word = &self.text[r.clone()];
                if word == b"struct" || word == b"union" {
                    (name, tagged) = (None, true);
                } else if name.is_none() && (tagged || !QUALIFIERS.contains(&word)) {
                    name = Some(r);
                }
                if self.eat(b'*') {
                    while self.eat(b'*') || self.ident().is_some() {}
                    if self.eat(b')') {
                        return name;
                    }
                    break;
                }
            }
        }
        self.at = start;
        None
    }

    /// A unary or postfix expression. The inner `None`: no name to start from.
    fn expression(&mut self, depth: u32) -> Option<Option<Range<usize>>> {
        if depth > 16 {
            return None;
        }
        if self.eat(b'*') || self.eat(b'&') {
            return self.expression(depth + 1);
        }
        if let Some(ty) = self.cast() {
            // What is cast does not matter.
            self.expression(depth + 1)?;
            self.fields.clear();
            return Some(Some(ty));
        }
        let base = if self.eat(b'(') {
            let start = self.at;
            match self.expression(depth + 1) {
                Some(b) if self.eat(b')') => b,
                _ => {
                    // `(BASE + (n) * 4)`
                    self.at = start;
                    self.fields.clear();
                    self.skip_brackets()?;
                    None
                }
            }
        } else if self.eat(b'0') {
            None
        } else {
            let r = self.ident()?;
            if NOT_TYPE_NAMES.contains(&&self.text[r.clone()]) {
                return None;
            }
            Some(r)
        };
        loop {
            if self.eat(b'[') || self.eat(b'(') {
                self.skip_brackets()?;
            } else if self.eat(b'.') || self.eat(b'-') && self.eat(b'>') {
                let r = self.ident()?;
                self.fields.push(r);
            } else {
                return Some(base);
            }
        }
    }
}

fn type_hint(text: &[u8], body: &[BodyTok]) -> Option<Range<usize>> {
    let ident = |t: &BodyTok| match t {
        BodyTok::Ident(r) => Some(r.clone()),
        _ => None,
    };
    let is = |t: &BodyTok, w: &[u8]| matches!(t, BodyTok::Ident(r) if &text[r.clone()] == w);
    let is_p = |t: &BodyTok, c: u8| matches!(t, BodyTok::Punct(p) if *p == c);
    let is_qual = |t: &BodyTok| QUALIFIERS.iter().any(|q| is(t, q));
    // `struct tag` / `union tag`
    for w in body.windows(2) {
        if is(&w[0], b"struct") || is(&w[0], b"union") {
            if let Some(r) = ident(&w[1]) {
                return Some(r);
            }
        }
    }
    // `( quals T quals * )`
    for (k, t) in body.iter().enumerate() {
        let Some(r) = ident(t) else { continue };
        let w = &text[r.clone()];
        if is_qual(t) || NOT_TYPE_NAMES.contains(&w) {
            continue;
        }
        let mut a = k;
        while a > 0 && is_qual(&body[a - 1]) {
            a -= 1;
        }
        if a == 0 || !is_p(&body[a - 1], b'(') {
            continue;
        }
        let mut z = k + 1;
        while z < body.len() && is_qual(&body[z]) {
            z += 1;
        }
        let mut stars = 0;
        while z < body.len() && (is_p(&body[z], b'*') || is_qual(&body[z])) {
            if is_p(&body[z], b'*') {
                stars += 1;
            }
            z += 1;
        }
        if stars > 0 && z < body.len() && is_p(&body[z], b')') {
            return Some(r);
        }
    }
    // Alias: `#define A B` / `#define A (B)`
    let core: Vec<&BodyTok> = body
        .iter()
        .filter(|t| !is_p(t, b'(') && !is_p(t, b')'))
        .collect();
    if core.len() == 1 {
        if let Some(r) = ident(core[0]) {
            if !NOT_TYPE_NAMES.contains(&&text[r.clone()]) {
                return Some(r);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(src: &str) -> (ScanResult, Vec<u8>) {
        let kw = KeywordSet::default();
        let r = scan(src.as_bytes(), &kw, |_, _, _, _| {});
        let mut buf = src.as_bytes().to_vec();
        apply_edits(&mut buf, &r.edits);
        (r, buf)
    }

    fn squash(s: &str) -> String {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn names(src: &str, r: &ScanResult) -> Vec<String> {
        r.macros
            .iter()
            .map(|m| src[m.name.clone()].to_string())
            .collect()
    }

    #[test]
    fn macros_found_even_in_broken_code() {
        let src = "int f( {{{ \n#define A 1\n  #  define B(x) ((x)+1)\n/* #define C 3 */\n// #define D\n#define E \\\n  2\n\"#define F\"\n#define G";
        let (r, _) = run(src);
        assert_eq!(names(src, &r), vec!["A", "B", "E", "G"]);
        assert!(!r.macros[0].function_like);
        assert!(r.macros[1].function_like);
    }

    #[test]
    fn macros_that_select_members() {
        let chain = |body: &str| {
            let src = format!("#define M(n) {body}\n");
            let m = &run(&src).0.macros[0];
            let mut out = m.ty.clone().map_or("-", |r| &src[r]).to_string();
            for f in &m.fields {
                out = format!("{out}.{}", &src[f.clone()]);
            }
            out
        };
        for (body, want) in [
            ("CAN9.CTL", "CAN9.CTL"),
            ("(CAN9.MB[(n)].ID.BIT.EN)", "CAN9.MB.ID.BIT.EN"),
            ("(&(CAN9->MB[(n) + 1]))", "CAN9.MB"),
            (
                "(((volatile struct st_can __far *)0xFFD0u)->CTL)",
                "st_can.CTL",
            ),
            ("(((Can_Type *)(BASE + (n) * 0x10u))->A.B)", "Can_Type.A.B"),
            ("((*(Can_Type *)&raw.x).A)", "Can_Type.A"),
            ("get(n)->A", "get.A"),
            ("(((A)).B)", "A.B"),
            // Not a member of something known.
            ("(CAN9.CTL + 1)", "-"),
            ("((CAN9.CTL & 1u) != 0u)", "-"),
            ("(0x10)->A", "-"),
            ("(n.)", "-"),
            ("((((", "-"),
            ("(Can_Type *)p->q", "Can_Type"),
            ("((volatile struct st_can *)CAN9.base)", "st_can"),
        ] {
            assert_eq!(chain(body), want, "{body}");
        }
        assert_eq!(chain(&"(".repeat(5000)), "-");
        assert_eq!(chain(&format!("a{}", ".b".repeat(5000))), "-");
    }

    #[test]
    fn macro_type_hints() {
        let src = "#define RSCFD0 (*(volatile struct st_rscfd *)0xFFD00000)\n#define CAN0 ((volatile Can_RegType *)0x4000u)\n#define ALIAS RSCFD0\n#define NUM (5u)\n#define P ((unsigned long *)0)\n";
        let (r, _) = run(src);
        let hints: Vec<Option<&str>> = r
            .macros
            .iter()
            .map(|m| m.ty.clone().map(|t| &src[t]))
            .collect();
        assert_eq!(
            hints,
            vec![
                Some("st_rscfd"),
                Some("Can_RegType"),
                Some("RSCFD0"),
                None,
                None
            ]
        );
    }

    #[test]
    fn includes() {
        let src = "#include \"a/b.h\"\n# include <stdio.h>\n#include MACRO\n";
        let (r, _) = run(src);
        let inc: Vec<&str> = r.includes.iter().map(|x| &src[x.clone()]).collect();
        assert_eq!(inc, vec!["a/b.h", "stdio.h"]);
    }

    #[test]
    fn neutralize_compiler_keywords() {
        let src = "__interrupt void isr(void) {}\n__packed struct pk { int x; };\n__no_init char buf[4] @ 0x100;\nvoid g(void) @ \"ROM\" { }\n_Pragma(\"inline\") void h(void);\n";
        let (_, out) = run(src);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(out.len(), src.len());
        assert_eq!(out.lines().count(), src.lines().count());
        assert_eq!(
            squash(&out),
            "void isr(void) {} struct pk { int x; }; char buf[4] ; void g(void) { } void h(void);"
        );
    }

    #[test]
    fn autosar_rewrite() {
        let src = "FUNC(void, CAN_CODE) Can_Init(P2CONST(Can_ConfigType, AUTOMATIC, CAN_APPL_CONST) Config);\nVAR(uint8, CAN_VAR) st;\ntypedef P2FUNC(void, CAN_APPL_CODE, Cbk_t)(uint8 x);\n";
        let (_, out) = run(src);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(out.len(), src.len());
        assert_eq!(
            squash(&out),
            "void Can_Init( Can_ConfigType * Config); uint8 st; typedef void(* Cbk_t)(uint8 x);"
        );
    }

    #[test]
    fn directives_are_not_neutralized() {
        let src = "#define FUNC(rettype, memclass) rettype\n#define X __interrupt\n";
        let (r, out) = run(src);
        assert_eq!(out, src.as_bytes());
        assert_eq!(r.macros.len(), 2);
    }

    #[test]
    fn pragma_asm_blocks_blanked() {
        let src = "#pragma asm\n  mov r1, r2\n#pragma endasm\nint x;\n";
        let (_, out) = run(src);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(out, "#pragma asm\n            \n#pragma endasm\nint x;\n");
    }

    #[test]
    fn identifiers_reported_without_comments_and_strings() {
        let kw = KeywordSet::default();
        let src = b"int foo; /* bar */ // baz\n char *s = \"qux\"; L'x'; 0x1F; 1e+5f;";
        let mut ids = Vec::new();
        scan(src, &kw, |i, _, _, _| {
            ids.push(String::from_utf8_lossy(i).into_owned())
        });
        assert_eq!(ids, vec!["int", "foo", "char", "s"]);
        let mut depths = Vec::new();
        scan(
            b"int a; void f(void) { int b; { c; } }\n#define D\nint e;",
            &kw,
            |i, _, _, d| depths.push((String::from_utf8_lossy(i).into_owned(), d)),
        );
        let get = |n: &str| depths.iter().find(|x| x.0 == n).unwrap().1;
        assert_eq!((get("a"), get("f"), get("b"), get("c")), (0, 0, 1, 2));
        assert_eq!((get("D"), get("e")), (0, 0));
        // Wrappers do not nest, `#if` branches are alternatives.
        let mut depths = Vec::new();
        scan(
            b"extern \"C\" {\nint a;\nvoid f(void) {\n#if X\nif (b) {\n#else\nif (c) {\n#endif\nd; } }\nint e;\n}\nnamespace n::m { int g; void h() { i; } }\nint j;",
            &kw,
            |i, _, _, d| depths.push((String::from_utf8_lossy(i).into_owned(), d)),
        );
        let get = |n: &str| depths.iter().rfind(|x| x.0 == n).unwrap().1;
        for (name, want) in [("a", 0), ("f", 0), ("b", 1), ("c", 1), ("d", 2), ("e", 0)] {
            assert_eq!(get(name), want, "{name}");
        }
        for (name, want) in [("g", 0), ("h", 0), ("i", 1), ("j", 0)] {
            assert_eq!(get(name), want, "{name}");
        }
    }

    #[test]
    fn defines_in_every_notation() {
        let src = "#define /* c */ A1 1\n#define \\\n  A2 2\n#define A3(x, \\\r\n  y /* ) */, ...) \\\r\n  ((struct s3 *)(x))\r\n#define A4() 4\n#define A5(z\nint after;\n#define A6 ((struct s6 *)1)\n#define A7";
        let mut ids = Vec::new();
        let r = scan(src.as_bytes(), &KeywordSet::default(), |id, _, _, _| {
            ids.push(String::from_utf8_lossy(id).into_owned())
        });
        let got: Vec<_> = r
            .macros
            .iter()
            .map(|m| {
                let ty = m.ty.clone().map_or("", |t| &src[t]);
                (&src[m.name.clone()], m.function_like, ty)
            })
            .collect();
        assert_eq!(
            got,
            [
                ("A1", false, ""),
                ("A2", false, ""),
                ("A3", true, "s3"),
                ("A4", true, ""),
                ("A5", true, ""),
                ("A6", false, "s6"),
                ("A7", false, ""),
            ]
        );
        for id in ["x", "y", "z", "after"] {
            assert!(ids.iter().any(|i| i == id), "{id} not in {ids:?}");
        }
    }

    #[test]
    fn literals_that_span_lines() {
        let src = "auto a = R\"x(\n#define NO1 1\n\" }}} )x\"; int in_1;\nauto b = u8R\"(\\)\"; int in_2;\nchar *c = \"one \\\r\n#define NO2 2\"; int in_3;\nauto d = R\"no; int NO3;\nint in_4;\n";
        let mut ids = Vec::new();
        let r = scan(src.as_bytes(), &KeywordSet::default(), |id, _, _, depth| {
            assert_eq!(depth, 0);
            ids.push(String::from_utf8_lossy(id).into_owned())
        });
        assert!(r.macros.is_empty(), "{:?}", r.macros);
        ids.retain(|i| i.starts_with("in_") || i.starts_with("NO"));
        assert_eq!(ids, ["in_1", "in_2", "in_3", "in_4"]);
    }

    #[test]
    fn cpp_is_recognized_by_its_own_constructs() {
        let cpp = |src: &str| scan(src.as_bytes(), &KeywordSet::default(), |_, _, _, _| {}).cpp;
        for src in [
            "class A {\n};",
            "  class API A : public B {};",
            "class A;\n",
            "namespace x { int a; }",
            "namespace {\nint a; }",
            "namespace a::b {",
            "/* c */ template <typename T> T f(T a);",
            "using namespace std;",
            "using A = int;",
            "#ifdef X\nclass A {};\n#endif",
        ] {
            assert!(cpp(src), "{src}");
        }
        for src in [
            "int class;",
            "struct s {\n  int class : 3;\n  uint8_t\n    class;\n};",
            "  class = 3;\n  template->x = namespace;",
            "/*\nclass A { };\n*/ // class A;\nchar *s = \"\\\nclass A {\";",
            "#ifdef __cplusplus\nclass A;\n#else\ntypedef struct A A;\n#endif",
            "#if defined(__cplusplus) && X\n#if Y\nnamespace a {\n#endif\n#endif\nint b;",
            "#define X \\\nclass A {",
            "extern \"C\" {\nint a;\n}",
        ] {
            assert!(!cpp(src), "{src}");
        }
    }

    #[test]
    fn placement_addresses_are_identifiers() {
        let src = "int x @ REG_BASE + 0x10; void f(void) @ \"SEC\" { }";
        let mut ids = Vec::new();
        let r = scan(src.as_bytes(), &KeywordSet::default(), |id, _, at, _| {
            ids.push((String::from_utf8_lossy(id).into_owned(), at))
        });
        assert!(ids.contains(&("REG_BASE".into(), 8)), "{ids:?}");
        let mut b = src.as_bytes().to_vec();
        apply_edits(&mut b, &r.edits);
        let out = String::from_utf8(b).unwrap();
        assert!(!out.contains('@') && !out.contains("REG_BASE"), "{out}");
    }

    #[test]
    fn knr_lookahead() {
        let yes = |s: &str| knr_params_follow(s.as_bytes(), 0);
        assert!(yes("\n{"));
        assert!(yes(" /* c */ int (*b)(int); // x\n register c, d; {"));
        assert!(!yes("\nint b;\nvoid f(void) {"));
        assert!(!yes("\nint b;\n"));
        assert!(!yes(""));
        assert!(!yes("struct s { int a; };"));
    }

    #[test]
    fn user_keywords() {
        let kw = KeywordSet::new(&["MY_ATTR".into(), "SECTION()".into()], true);
        let src = b"MY_ATTR SECTION(\".x\") void f(void);";
        let r = scan(src, &kw, |_, _, _, _| {});
        let mut buf = src.to_vec();
        apply_edits(&mut buf, &r.edits);
        assert_eq!(&buf, b"                      void f(void);");
    }
}
