//! Makes macro-heavy C digestible for tree-sitter without knowing any macro.
//!
//! The parser sees the text before preprocessing, so
//!
//! ```c
//! FSP_HEADER                       // bare macro, no ';'
//! typedef enum e_err { OK } err_t;
//! __IOM uint32_t CTRL;             // qualifier macro
//! uint8_t g_buf[4] ALIGNED(4);     // attribute macro
//! ```
//!
//! is a syntax error and the next declaration is lost. This pass groups the
//! tokens into statements and decides from C's own grammar which identifiers
//! can only be macros: C never has two plain identifiers in front of a
//! declared name, nor a plain identifier in front of `typedef` or `struct`.
//! Those are blanked in place; no byte moves. When a statement is valid C (or
//! could be) nothing is changed: GNU style return types, K&R functions,
//! `TEST(...) {}` and multi-line declarations stay as written.
//!
//! It also drops the alternative branches of a conditional that splits a
//! construct (two function headers with one body, an `if (x) {` per branch),
//! removes `extern "C" { }` wrappers, records function headers so that a
//! function whose body cannot be parsed is not lost, and finds the split
//! points for parsing huge files in chunks.
//!
//! The input is the text after the lexer's edits. Nothing here can fail:
//! broken code only leads to fewer edits.

use std::ops::Range;

use crate::lexer::{knr_params_follow, skip_quoted, skip_ws, Edit};
use crate::text::{is_ident_char, is_ident_start};

/// Tokens kept per statement; more cannot be a declaration header.
const MAX_STMT: usize = 256;
/// Nesting kept on the stack; deeper braces are only counted.
const MAX_STACK: usize = 512;

/// A function header `name(...) {` found at file scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnHead {
    pub name: Range<usize>,
    /// The name when it is in a dropped branch (its text gets blanked).
    pub text: Option<Box<[u8]>>,
    /// Start of the declaration and end of the body.
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Default)]
pub struct Dialect {
    pub edits: Vec<Edit>,
    pub functions: Vec<FnHead>,
    /// Chunk split offsets (start of a file-scope statement), if requested.
    pub boundaries: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cls {
    /// Any other identifier: a name, a typedef or a macro.
    Plain,
    Typedef,
    /// extern, static, inline, register, ...
    Storage,
    /// const, volatile, restrict, ...
    Qual,
    /// int, void, unsigned, uint8_t, ...
    Type,
    /// struct, union, class
    Aggr,
    Enum,
    /// `__attribute__`, `__declspec`, ... (takes a parenthesized list)
    Attr,
    /// asm keyword
    Asm,
    /// return, if, ... (statements inside functions)
    Stmt,
    Namespace,
    /// C++ only words after which the C rules do not apply.
    Cpp,
}

fn classify(w: &[u8]) -> Cls {
    // Every word below is 2..=13 bytes long and starts with one of these.
    if w.len() < 2 || w.len() > 14 {
        return Cls::Plain;
    }
    match w {
        b"typedef" => Cls::Typedef,
        b"extern" | b"static" | b"inline" | b"register" | b"auto" | b"_Noreturn" | b"noreturn"
        | b"_Thread_local" | b"thread_local" | b"__inline" | b"__inline__" | b"__forceinline"
        | b"virtual" | b"explicit" | b"constexpr" | b"mutable" | b"__extension__" => Cls::Storage,
        b"const" | b"volatile" | b"restrict" | b"_Atomic" | b"__const" | b"__const__"
        | b"__volatile" | b"__volatile__" | b"__restrict" | b"__restrict__" => Cls::Qual,
        b"void" | b"int" | b"char" | b"short" | b"long" | b"signed" | b"unsigned" | b"float"
        | b"double" | b"bool" | b"_Bool" | b"_Complex" | b"__signed__" | b"size_t" | b"ssize_t"
        | b"ptrdiff_t" | b"intptr_t" | b"uintptr_t" | b"int8_t" | b"int16_t" | b"int32_t"
        | b"int64_t" | b"uint8_t" | b"uint16_t" | b"uint32_t" | b"uint64_t" => Cls::Type,
        b"struct" | b"union" | b"class" => Cls::Aggr,
        b"enum" => Cls::Enum,
        b"__attribute__" | b"__attribute" | b"__declspec" | b"_Alignas" | b"alignas" => Cls::Attr,
        b"asm" | b"__asm" | b"__asm__" | b"__ASM" => Cls::Asm,
        b"return" | b"if" | b"else" | b"for" | b"while" | b"do" | b"switch" | b"case"
        | b"default" | b"goto" | b"break" | b"continue" | b"sizeof" => Cls::Stmt,
        b"namespace" => Cls::Namespace,
        b"template" | b"typename" | b"using" | b"operator" | b"friend" | b"public" | b"private"
        | b"protected" | b"try" | b"catch" | b"throw" | b"new" | b"delete" | b"noexcept"
        | b"decltype" | b"concept" | b"requires" => Cls::Cpp,
        _ => Cls::Plain,
    }
}

/// How much an identifier looks like a macro (0 = not at all).
fn macro_score(w: &[u8]) -> u8 {
    let lower = w.iter().any(|c| c.is_ascii_lowercase());
    let upper = w.iter().any(|c| c.is_ascii_uppercase());
    let has = |p: &[u8]| w.windows(p.len()).any(|x| x == p);
    if upper && !lower {
        if w.starts_with(b"__") || is_attribute_name(w) {
            return 3;
        }
        if w.ends_with(b"_T") || w.ends_with(b"_TYPE") {
            return 1;
        }
        return 2;
    }
    if w.starts_with(b"__") {
        // `__u8`, `__le32`: Linux style type names.
        if w.last().is_some_and(|c| c.is_ascii_digit()) || has(b"_t") {
            return 1;
        }
        return 3;
    }
    0
}

/// `UNIT_PACKED`, `MY_ALIGN`, ...: certainly not a tag or a variable.
fn is_attribute_name(w: &[u8]) -> bool {
    let has = |p: &[u8]| w.windows(p.len()).any(|x| x == p);
    !w.iter().any(|c| c.is_ascii_lowercase())
        && (has(b"PACK") || has(b"ALIGN") || has(b"ATTR") || has(b"SECTION"))
}

/// What a parenthesized group contains, as far as needed to tell a parameter
/// list from the arguments of an attribute macro.
#[derive(Debug, Clone, Copy, Default)]
struct Group {
    /// Tokens at depth 1 (0 = `()`).
    toks: u32,
    commas: u32,
    /// A type keyword, `struct`, `const`, `...` or two identifiers in a row.
    param: bool,
    /// `name *` followed by a name, `,` or `)`.
    star: bool,
    /// Numbers, strings, operators: never in a plain parameter list.
    value: bool,
    /// Only identifiers and commas so far.
    idents_only: bool,
    /// First token is `*` or `^`, or a single identifier: `(*fp)`, `(name)`.
    first_star: bool,
    last_ident: bool,
    last_star: bool,
}

impl Group {
    fn param_list(&self) -> bool {
        !self.value && (self.toks == 0 || self.param || self.star)
    }
    fn ident_list(&self) -> bool {
        self.toks > 0 && self.idents_only && !self.param
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum K {
    Id(Cls),
    Group,
    Brack,
    /// A finished struct/union/enum body.
    Body,
    Str,
    Num,
    Punct(u8),
}

#[derive(Debug, Clone, Copy)]
struct Tok {
    k: K,
    s: usize,
    e: usize,
    /// First token on its line.
    first: bool,
    g: Group,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ctx {
    File,
    /// `extern "C" {` (its braces are blanked).
    Linkage,
    Namespace,
    Members,
    Enum,
    /// Function body or nested block.
    Code,
    /// Function body (parent is file scope or a class).
    Function,
    /// Initializer list or anything else between braces.
    Init,
    /// Compiler specific inline assembler block.
    Asm,
}

#[derive(Debug)]
struct Frame {
    ctx: Ctx,
    id: u32,
    /// Offset after the opening brace.
    open: usize,
    /// Statement (and nesting) of the parent to resume after the brace.
    saved: Vec<Tok>,
    saved_nest: u32,
    saved_skip: bool,
    /// Index into `functions` for a function body.
    function: Option<usize>,
}

struct Cond {
    line: Range<usize>,
    /// The conditional splits a statement: keep one branch only.
    split: bool,
    /// Already past the first `#else`/`#elif`.
    later: bool,
    depth: usize,
    id: u32,
}

enum End {
    Semi,
    /// `=`, `{`, `,` ... follows
    Open,
    /// `}` or end of file
    Close,
}

struct Pass<'a> {
    t: &'a [u8],
    cpp: bool,
    chunk: usize,
    out: Dialect,
    stmt: Vec<Tok>,
    stack: Vec<Frame>,
    next_id: u32,
    /// Braces beyond `MAX_STACK`.
    extra: u32,
    /// Depth of `(` / `[` in the current statement.
    nest: u32,
    /// After `=`: the rest of the statement is not needed.
    skip: bool,
    conds: Vec<Cond>,
    last_boundary: usize,
    /// Function name of a K&R header waiting for its `{`.
    knr: Option<(Range<usize>, usize)>,
    /// Names in dropped branches that may be headers of the next function.
    alt_heads: Vec<Range<usize>>,
    /// Macros seen behind the parameter list of a function.
    attributes: Vec<&'a [u8]>,
    /// Functions named by `#pragma inline_asm` (Renesas).
    inline_asm: Vec<&'a [u8]>,
    /// End of the last `label:`.
    label_end: usize,
    /// Bytes that may still be scanned twice.
    budget: usize,
    /// `skip_directives(from)` = `to` for every directive in `from..to`.
    code_after: Range<usize>,
}

/// Analyze `text`. `chunk_size` > 0: also compute split points of about that
/// distance and blank every conditional directive (huge files). `cpp`: the
/// file is C++ (macros are only removed where C++ has no other reading).
pub fn analyze(text: &[u8], cpp: bool, chunk_size: usize) -> Dialect {
    let mut p = Pass {
        t: text,
        cpp,
        chunk: chunk_size,
        out: Dialect::default(),
        stmt: Vec::with_capacity(64),
        stack: Vec::new(),
        next_id: 1,
        extra: 0,
        nest: 0,
        skip: false,
        conds: Vec::new(),
        last_boundary: 0,
        knr: None,
        inline_asm: Vec::new(),
        label_end: 0,
        alt_heads: Vec::new(),
        attributes: Vec::new(),
        budget: text.len().saturating_mul(4),
        code_after: 0..0,
    };
    p.run();
    p.out
}

/// End of a preprocessor line: honours continuations and comments.
pub(crate) fn directive_end(t: &[u8], mut i: usize) -> usize {
    let n = t.len();
    while i < n {
        match t[i] {
            b'\n' | b'\r' => return i,
            b'\\' => {
                let mut j = i + 1;
                while j < n && matches!(t[j], b' ' | b'\t') {
                    j += 1;
                }
                if j < n && t[j] == b'\r' {
                    j += 1;
                }
                if j < n && t[j] == b'\n' {
                    i = j + 1;
                } else {
                    i = j.max(i + 1);
                }
            }
            b'/' if i + 1 < n && t[i + 1] == b'*' => i = skip_comment(t, i),
            b'/' if i + 1 < n && t[i + 1] == b'/' => return skip_line_comment(t, i),
            b'"' => i = skip_quoted(t, i),
            _ => i += 1,
        }
    }
    n
}

/// `i` at `/*`: the offset after `*/`.
pub(crate) fn skip_comment(t: &[u8], i: usize) -> usize {
    match memchr::memmem::find(&t[i + 2..], b"*/") {
        Some(p) => i + 2 + p + 2,
        None => t.len(),
    }
}

/// `i` at `//`: the line break that ends the comment.
pub(crate) fn skip_line_comment(t: &[u8], mut i: usize) -> usize {
    while let Some(p) = memchr::memchr2(b'\n', b'\r', &t[i..]) {
        let e = i + p;
        let mut k = e;
        while k > i && matches!(t[k - 1], b' ' | b'\t') {
            k -= 1;
        }
        if k == i || t[k - 1] != b'\\' {
            return e;
        }
        i = if t[e..].starts_with(b"\r\n") {
            e + 2
        } else {
            e + 1
        };
    }
    t.len()
}

pub(crate) fn ident_end(t: &[u8], mut i: usize) -> usize {
    while i < t.len() && is_ident_char(t[i]) {
        i += 1;
    }
    i
}

/// Name of the directive whose `#` is at `i`, and the offset after it.
pub(crate) fn directive_name(t: &[u8], i: usize) -> (&[u8], usize) {
    let mut j = i + 1;
    while j < t.len() && matches!(t[j], b' ' | b'\t') {
        j += 1;
    }
    let e = ident_end(t, j);
    (&t[j..e], e)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    If,
    Else,
    Endif,
    Other,
}

fn directive_kind(name: &[u8]) -> Dir {
    match name {
        b"if" | b"ifdef" | b"ifndef" => Dir::If,
        b"else" | b"elif" | b"elifdef" | b"elifndef" => Dir::Else,
        b"endif" => Dir::Endif,
        _ => Dir::Other,
    }
}

/// `#if 0`
fn is_if_zero(t: &[u8], i: usize) -> bool {
    let (name, e) = directive_name(t, i);
    if name != b"if" {
        return false;
    }
    let mut j = e;
    while j < t.len() && matches!(t[j], b' ' | b'\t') {
        j += 1;
    }
    j < t.len() && t[j] == b'0' && !t.get(j + 1).is_some_and(|c| is_ident_char(*c))
}

/// Result of looking over one conditional branch without processing it.
struct Branch {
    /// Offset of the `#` of the directive that ends it (or the text length).
    end: usize,
    /// Braces balanced and only whole statements inside.
    balanced: bool,
}

impl<'a> Pass<'a> {
    fn text(&self, k: &Tok) -> &'a [u8] {
        &self.t[k.s..k.e]
    }

    fn ctx(&self) -> Ctx {
        self.stack.last().map_or(Ctx::File, |f| f.ctx)
    }

    fn at_file_scope(&self) -> bool {
        matches!(self.ctx(), Ctx::File | Ctx::Linkage | Ctx::Namespace)
    }

    fn blank(&mut self, r: Range<usize>) {
        if r.end > r.start {
            self.out.edits.push(Edit::Blank(r));
        }
    }

    fn run(&mut self) {
        let t = self.t;
        let n = t.len();
        let mut i = 0usize;
        // Nothing but blanks/comments since the last line break.
        let mut first = true;
        while i < n {
            let b = t[i];
            match b {
                b' ' | b'\t' | 0x0b | 0x0c => i += 1,
                b'\n' | b'\r' => {
                    first = true;
                    i += 1;
                }
                b'\\' => {
                    // A continuation outside of a directive is just a blank.
                    i += 1;
                    while i < n && matches!(t[i], b' ' | b'\t' | b'\r' | b'\n') {
                        i += 1;
                    }
                }
                b'/' if i + 1 < n && t[i + 1] == b'*' => i = skip_comment(t, i),
                b'/' if i + 1 < n && t[i + 1] == b'/' => i = skip_line_comment(t, i),
                b'#' if first => i = self.directive(i),
                b'"' | b'\'' => {
                    let e = skip_quoted(t, i);
                    self.push(K::Str, i, e, first);
                    first = false;
                    i = e;
                }
                b'0'..=b'9' => {
                    let e = crate::lexer::skip_number(t, i);
                    self.push(K::Num, i, e, first);
                    first = false;
                    i = e;
                }
                _ if is_ident_start(b) => {
                    let e = ident_end(t, i);
                    if e < n
                        && matches!(t[e], b'"' | b'\'')
                        && matches!(&t[i..e], b"L" | b"u" | b"U" | b"u8")
                    {
                        let q = skip_quoted(t, e);
                        self.push(K::Str, i, q, first);
                        i = q;
                    } else {
                        self.ident(i, e, first);
                        i = e;
                    }
                    first = false;
                }
                _ => {
                    self.punct(b, i, first);
                    first = false;
                    i += 1;
                }
            }
        }
        self.end_stmt(End::Close, n);
        for f in &mut self.out.functions {
            if f.end == 0 {
                f.end = n;
            }
        }
    }

    // -- tokens -------------------------------------------------------------

    fn group(&mut self) -> Option<&mut Group> {
        self.stmt.last_mut().map(|t| &mut t.g)
    }

    fn push(&mut self, k: K, s: usize, e: usize, first: bool) {
        if matches!(self.ctx(), Ctx::Init | Ctx::Asm) {
            return;
        }
        if self.nest > 0 {
            if self.nest == 1 && !self.skip {
                if let Some(g) = self.group() {
                    g.toks += 1;
                    g.idents_only = false;
                    g.value = true;
                    g.last_ident = false;
                    g.last_star = false;
                }
            }
            return;
        }
        self.start_token(s);
        if !self.skip && self.stmt.len() < MAX_STMT {
            self.stmt.push(Tok {
                k,
                s,
                e,
                first,
                g: Group::default(),
            });
        }
    }

    /// A token at nesting 0 is about to be added.
    fn start_token(&mut self, s: usize) {
        if self.chunk > 0
            && self.stmt.is_empty()
            && !self.skip
            && s - self.last_boundary >= self.chunk
            && self.stack.iter().all(|f| f.ctx == Ctx::Linkage)
            && self.extra == 0
            && self.knr.is_none()
            && self.t[s] != b'{'
        {
            self.out.boundaries.push(s);
            self.last_boundary = s;
        }
    }

    fn ident(&mut self, s: usize, e: usize, first: bool) {
        let w = &self.t[s..e];
        if self.nest > 0 {
            if self.nest == 1 && !self.skip {
                let cls = classify(w);
                if let Some(g) = self.group() {
                    g.toks += 1;
                    if g.last_ident
                        || matches!(
                            cls,
                            Cls::Type | Cls::Qual | Cls::Aggr | Cls::Enum | Cls::Storage
                        )
                    {
                        g.param = true;
                    } else if g.last_star {
                        g.star = true;
                    }
                    g.last_ident = true;
                    g.last_star = false;
                }
            }
            return;
        }
        if self.skip {
            return;
        }
        if matches!(self.ctx(), Ctx::Init | Ctx::Asm) {
            return;
        }
        let cls = classify(w);
        if w == b"__ASM" {
            // CMSIS. The parser knows the operands of `asm` only.
            self.out.edits.push(Edit::Put(s, b"asm  "));
        }
        if self.ctx() == Ctx::Enum && self.stmt.is_empty() {
            // Enumerators are analyzed at `,`.
        } else if matches!(self.ctx(), Ctx::Code | Ctx::Function) {
            self.call_without_semicolon(s, first);
            self.bare_macro_in_code(e, cls, first);
        }
        self.start_token(s);
        if self.stmt.len() < MAX_STMT {
            self.stmt.push(Tok {
                k: K::Id(cls),
                s,
                e,
                first,
                g: Group::default(),
            });
        }
    }

    /// `CHECK(x)` alone on its line, then a new statement (or `}`, `#endif`)
    /// at `next`: add the missing `;`.
    fn call_without_semicolon(&mut self, next: usize, first: bool) {
        let [m, g] = self.stmt[..] else { return };
        if !first || !m.first || m.k != K::Id(Cls::Plain) || g.k != K::Group {
            return;
        }
        let gap = &self.t[g.e..next];
        if let Some(p) = memchr::memchr2(b' ', b'\t', gap) {
            // Comments in between are blanked first.
            self.blank(g.e..next);
            self.out.edits.push(Edit::Put(g.e + p, b";"));
            self.stmt.clear();
        } else if self.close_call_early(g.s, g.e - 1) {
            self.stmt.clear();
        }
    }

    /// No room after `CHECK(status)`: make it `CHECK(statu);`. Arguments are
    /// not indexed, only the calls among them.
    fn close_call_early(&mut self, open: usize, close: usize) -> bool {
        let t = self.t;
        let mut p = close;
        while p > open + 1 && t[p - 1] == b')' {
            p -= 1;
        }
        if p < open + 2 {
            return false;
        }
        let (c, before) = (t[p - 1], t[p - 2]);
        let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
        if matches!(c, b' ' | b'\t') || word(c) && (word(before) || before == b'(') {
            self.out.edits.push(Edit::Put(p - 1, b")"));
        } else if c == b'"' && p >= open + 4 && word(before) && t[p - 3] != b'\\' {
            self.out.edits.push(Edit::Put(p - 2, b"\")"));
        } else {
            return false;
        }
        self.out.edits.push(Edit::Put(close, b";"));
        true
    }

    /// `CONTEXT_SAVE` alone on its line, followed by a new statement.
    fn bare_macro_in_code(&mut self, e: usize, cls: Cls, first: bool) {
        if self.stmt.len() != 1 || !first {
            return;
        }
        let m = self.stmt[0];
        if m.k != K::Id(Cls::Plain) || !m.first {
            return;
        }
        let is_macro = match cls {
            Cls::Qual => macro_score(self.text(&m)) >= 2,
            Cls::Plain => {
                let p = skip_ws(self.t, e);
                match self.t.get(p) {
                    // `T\n x;` or `MACRO\n x = 1;`
                    Some(b';' | b'=' | b',' | b'[') => macro_score(self.text(&m)) >= 2,
                    _ => true,
                }
            }
            _ => true,
        };
        if is_macro {
            self.blank(m.s..m.e);
            self.stmt.clear();
        }
    }

    fn punct(&mut self, b: u8, i: usize, first: bool) {
        match b {
            b'(' | b'[' => {
                if self.ctx() == Ctx::Asm {
                    return;
                }
                if self.nest == 0 {
                    let k = if b == b'(' { K::Group } else { K::Brack };
                    self.push(k, i, i + 1, first);
                    if let Some(g) = self.group() {
                        g.idents_only = true;
                    }
                } else if self.nest == 1 && !self.skip {
                    if let Some(g) = self.group() {
                        // Function pointer or array parameter: `int (*cb)(int)`.
                        g.idents_only = false;
                        g.last_star = false;
                        g.toks += 1;
                    }
                }
                self.nest += 1;
            }
            b')' | b']' => {
                if self.nest > 0 {
                    self.nest -= 1;
                    if self.nest == 0 && !self.skip {
                        if let Some(t) = self.stmt.last_mut() {
                            t.e = i + 1;
                            if t.g.last_star {
                                t.g.star = true;
                            }
                        }
                    }
                }
            }
            b'{' => self.open_brace(i),
            b'}' => self.close_brace(i),
            b';' => {
                match self.ctx() {
                    // `for (;;)`
                    Ctx::Code | Ctx::Function if self.nest > 0 => return,
                    Ctx::Init | Ctx::Asm => return,
                    _ => {}
                }
                self.nest = 0;
                self.end_stmt(End::Semi, i);
            }
            b',' if self.nest == 0 && self.ctx() == Ctx::Enum => {
                self.end_stmt(End::Semi, i);
            }
            _ if self.nest > 0 => {
                if self.nest == 1 && !self.skip {
                    if let Some(g) = self.group() {
                        match b {
                            b',' => {
                                if g.last_star {
                                    g.star = true;
                                }
                                g.commas += 1;
                                g.last_ident = false;
                                g.last_star = false;
                            }
                            b'*' | b'^' => {
                                if g.toks == 0 {
                                    g.first_star = true;
                                }
                                if g.last_ident || g.last_star {
                                    g.last_star = true;
                                } else {
                                    g.value = true;
                                }
                                g.toks += 1;
                                g.idents_only = false;
                                g.last_ident = false;
                            }
                            b'.' => {
                                // `...` (member access has a name before it)
                                if !g.last_ident {
                                    g.param = true;
                                } else {
                                    g.value = true;
                                }
                                g.toks += 1;
                                g.idents_only = false;
                                g.last_star = false;
                            }
                            // C++ references, scopes and templates.
                            b'&' | b':' | b'<' | b'>' => {
                                g.idents_only = false;
                                g.last_ident = false;
                            }
                            _ => {
                                g.value = true;
                                g.toks += 1;
                                g.idents_only = false;
                                g.last_ident = false;
                                g.last_star = false;
                            }
                        }
                    }
                }
            }
            b':' if matches!(self.ctx(), Ctx::Code | Ctx::Function | Ctx::Members)
                && !self.skip
                && self.is_label() =>
            {
                if self.stmt[0].k == K::Id(Cls::Plain) {
                    self.label_end = i + 1;
                }
                self.stmt.clear();
            }
            b'=' if !self.skip => {
                let init = !self.equals_is_no_initializer();
                self.push(K::Punct(b'='), i, i + 1, first);
                self.skip = init && !matches!(self.ctx(), Ctx::Init | Ctx::Asm);
            }
            _ => self.push(K::Punct(b), i, i + 1, first),
        }
    }

    /// C++ `operator==(...)` and `template <typename T = int>`.
    fn equals_is_no_initializer(&self) -> bool {
        let Some(k) = self.stmt.iter().rposition(|t| t.k == K::Id(Cls::Cpp)) else {
            return false;
        };
        match self.text(&self.stmt[k]) {
            b"operator" => self.stmt[k..].iter().all(|t| t.k != K::Group),
            b"template" | b"typename" => self.text(&self.stmt[0]) == b"template",
            _ => false,
        }
    }

    /// `label:`, `case X:`, `default:`, `public:`.
    fn is_label(&self) -> bool {
        match self.stmt.first().map(|t| t.k) {
            Some(K::Id(Cls::Stmt)) => {
                matches!(self.text(&self.stmt[0]), b"case" | b"default")
            }
            Some(K::Id(Cls::Cpp)) => {
                self.stmt.len() == 1
                    && matches!(
                        self.text(&self.stmt[0]),
                        b"public" | b"private" | b"protected"
                    )
            }
            Some(K::Id(Cls::Plain)) => self.stmt.len() == 1 && self.ctx() != Ctx::Members,
            _ => false,
        }
    }

    // -- braces -------------------------------------------------------------

    fn enter(&mut self, ctx: Ctx, open: usize, keep: bool, function: Option<usize>) {
        if self.stack.len() >= MAX_STACK {
            self.extra += 1;
            if !keep {
                self.stmt.clear();
                self.skip = false;
                self.nest = 0;
            }
            return;
        }
        let saved = if keep {
            std::mem::take(&mut self.stmt)
        } else {
            self.stmt.clear();
            Vec::new()
        };
        self.stack.push(Frame {
            ctx,
            id: self.next_id,
            open: open + 1,
            saved,
            saved_nest: if keep { self.nest } else { 0 },
            saved_skip: keep && self.skip,
            function,
        });
        self.next_id = self.next_id.wrapping_add(1);
        self.nest = 0;
        self.skip = false;
    }

    fn open_brace(&mut self, i: usize) {
        match self.ctx() {
            Ctx::Asm => return self.enter(Ctx::Asm, i, false, None),
            Ctx::Init | Ctx::Enum => return self.enter(Ctx::Init, i, true, None),
            Ctx::Code | Ctx::Function => {
                let first = self.stmt.first().copied();
                let ctx = match first {
                    _ if self.nest > 0 || self.skip => Ctx::Init,
                    Some(f) if f.k == K::Id(Cls::Asm) && self.stmt.len() == 1 => Ctx::Asm,
                    Some(f) if f.k == K::Id(Cls::Stmt) && self.text(&f) == b"return" => Ctx::Init,
                    _ => Ctx::Code,
                };
                return self.enter(ctx, i, ctx == Ctx::Init, None);
            }
            _ => {}
        }
        // File scope, namespace or struct members.
        if self.skip || self.nest > 0 {
            return self.enter(Ctx::Init, i, true, None);
        }
        if self.stmt.is_empty() {
            // Body of a K&R function, or something unknown.
            let f = self
                .knr
                .take()
                .map(|(name, start)| self.function(name, start));
            return self.enter(Ctx::Function, i, false, f);
        }
        self.knr = None;
        if let Some(p) = self.linkage_at() {
            let s = self.stmt[p].s;
            self.blank_plain_items(0..p);
            self.blank(s..i + 1);
            return self.enter(Ctx::Linkage, i, false, None);
        }
        if self.stmt.iter().any(|t| t.k == K::Id(Cls::Namespace)) {
            self.blank_prefix();
            return self.enter(Ctx::Namespace, i, false, None);
        }
        if let Some(k) = self.aggregate_at() {
            let ctx = if self.stmt[k].k == K::Id(Cls::Enum) {
                Ctx::Enum
            } else {
                Ctx::Members
            };
            self.fix_aggregate_head(k);
            return self.enter(ctx, i, true, None);
        }
        if let Some((k, ctx, word)) = self.aggregate_macro_at() {
            let t = self.stmt[k];
            self.blank_plain_items(0..k + 1);
            self.out.edits.push(Edit::Put(t.s, word));
            return self.enter(ctx, i, true, None);
        }
        if self.stmt.iter().any(|t| t.k == K::Group) {
            // `asm int f(int a) { mov ... }`
            let mut is_asm = false;
            for j in 0..self.stmt.len() {
                let t = self.stmt[j];
                if t.k == K::Id(Cls::Asm) && self.stmt.get(j + 1).is_none_or(|g| g.k != K::Group) {
                    is_asm = true;
                    self.blank(t.s..t.e);
                }
            }
            let name = self.declaration(&End::Open, i);
            let start = self.stmt.first().map_or(i, |t| t.s);
            if name.is_none() && !self.cpp {
                self.header_without_type();
            }
            is_asm |= name
                .as_ref()
                .is_some_and(|n| self.inline_asm.contains(&&self.t[n.clone()]));
            let f = name.map(|n| self.function(n, start));
            let ctx = if is_asm { Ctx::Asm } else { Ctx::Function };
            return self.enter(ctx, i, false, f);
        }
        self.enter(Ctx::Code, i, false, None);
    }

    /// `static MACRO(name, args) {`: the parser takes `MACRO` for the type of
    /// a function without name, unless `static` is gone.
    fn header_without_type(&mut self) {
        let [storage @ .., m, g] = &self.stmt[..] else {
            return;
        };
        if m.k == K::Id(Cls::Plain)
            && g.k == K::Group
            && (g.g.toks == 0 || g.g.ident_list())
            && storage.iter().all(|t| t.k == K::Id(Cls::Storage))
        {
            for j in 0..self.stmt.len() - 2 {
                let t = self.stmt[j];
                self.blank(t.s..t.e);
            }
        }
    }

    fn function(&mut self, name: Range<usize>, start: usize) -> usize {
        for alt in std::mem::take(&mut self.alt_heads) {
            if self.t[alt.clone()] != self.t[name.clone()] {
                self.out.functions.push(FnHead {
                    text: Some(self.t[alt.clone()].into()),
                    name: alt,
                    start,
                    end: 0,
                });
            }
        }
        self.out.functions.push(FnHead {
            name,
            text: None,
            start,
            end: 0,
        });
        self.out.functions.len() - 1
    }

    fn close_brace(&mut self, i: usize) {
        if self.extra > 0 {
            self.extra -= 1;
            self.stmt.clear();
            self.skip = false;
            self.nest = 0;
            return;
        }
        if self.ctx() != Ctx::Init {
            self.nest = 0;
            self.end_stmt(End::Close, i);
        }
        let Some(f) = self.stack.pop() else {
            return; // stray brace
        };
        self.stmt = f.saved;
        self.nest = f.saved_nest;
        self.skip = f.saved_skip;
        match f.ctx {
            Ctx::Linkage => self.blank(i..i + 1),
            Ctx::Members | Ctx::Enum => {
                if self.stmt.len() < MAX_STMT {
                    self.stmt.push(Tok {
                        k: K::Body,
                        s: f.open,
                        e: i + 1,
                        first: false,
                        g: Group::default(),
                    });
                }
            }
            Ctx::Asm if self.ctx() != Ctx::Asm => self.blank(f.open..i),
            _ => {}
        }
        if let Some(k) = f.function {
            // Alternative headers share the body.
            let mut k = k + 1;
            while k > 0 && self.out.functions[k - 1].end == 0 {
                k -= 1;
                self.out.functions[k].end = i + 1;
            }
        }
    }

    /// Index of `extern` in `[macros] extern "C"`.
    fn linkage_at(&self) -> Option<usize> {
        let k = self.stmt.len().checked_sub(2)?;
        (self.stmt[k + 1].k == K::Str && self.text(&self.stmt[k]) == b"extern").then_some(k)
    }

    /// Index of the `struct`/`union`/`enum` keyword whose body opens now.
    fn aggregate_at(&self) -> Option<usize> {
        let k = self
            .stmt
            .iter()
            .rposition(|t| matches!(t.k, K::Id(Cls::Aggr | Cls::Enum)))?;
        // `enum class X`
        let k = if k > 0 && self.stmt[k - 1].k == K::Id(Cls::Enum) {
            k - 1
        } else {
            k
        };
        let mut names = 0;
        let mut j = k + 1;
        while let Some(t) = self.stmt.get(j) {
            match t.k {
                K::Id(Cls::Plain) => {
                    let g = self.stmt.get(j + 1).filter(|g| g.k == K::Group);
                    match g {
                        Some(g) => {
                            // `struct tag f(void) {` returns a struct;
                            // `struct ALIGNED(4) tag {` does not.
                            if names > 0 && (g.g.param_list() || macro_score(self.text(t)) < 2) {
                                return None;
                            }
                            j += 1;
                        }
                        None => names += 1,
                    }
                }
                K::Id(Cls::Attr) => {
                    if self.stmt.get(j + 1).is_some_and(|g| g.k == K::Group) {
                        j += 1;
                    }
                }
                K::Id(Cls::Aggr | Cls::Qual) | K::Brack => {}
                // Base classes / underlying type.
                K::Punct(b':') => return Some(k),
                // C++ `struct Outer::Inner {` / specialisations.
                K::Punct(b'<' | b'>' | b',') => {}
                _ => return None,
            }
            j += 1;
        }
        Some(k)
    }

    /// Macros standing for `struct` / `union` / `enum`, by their name:
    /// `typedef __PACKED_STRUCT tag {`.
    fn aggregate_macro_at(&self) -> Option<(usize, Ctx, &'static [u8])> {
        let word = |t: &Tok| -> Option<(Ctx, &'static [u8])> {
            let w = self.text(t);
            let has = |p: &[u8]| w.windows(p.len()).any(|x| x == p);
            if w.len() < 6 || w.iter().any(|c| c.is_ascii_lowercase()) {
                None
            } else if has(b"STRUCT") {
                Some((Ctx::Members, b"struct"))
            } else if has(b"UNION") {
                Some((Ctx::Members, b"union"))
            } else if has(b"ENUM") {
                Some((Ctx::Enum, b"enum"))
            } else {
                None
            }
        };
        let k = self
            .stmt
            .iter()
            .position(|t| t.k == K::Id(Cls::Plain) && word(t).is_some())?;
        // Nothing but keywords and macros before, at most a tag after.
        let known = self.stmt[..k].iter().all(|t| {
            matches!(
                t.k,
                K::Id(Cls::Typedef | Cls::Storage | Cls::Qual | Cls::Plain)
            )
        });
        let tag = match &self.stmt[k + 1..] {
            [] => true,
            [t] => t.k == K::Id(Cls::Plain),
            _ => false,
        };
        if !known || !tag {
            return None;
        }
        word(&self.stmt[k]).map(|(c, w)| (k, c, w))
    }

    /// `[macros] struct [macros] tag [macros] {`
    fn fix_aggregate_head(&mut self, k: usize) {
        if self.stmt[..k]
            .iter()
            .all(|t| matches!(t.k, K::Id(c) if c != Cls::Cpp) || t.k == K::Group)
        {
            self.blank_plain_items(0..k);
        }
        let mut tags: Vec<Tok> = Vec::new();
        let mut j = k + 1;
        while let Some(t) = self.stmt.get(j).copied() {
            match t.k {
                K::Id(Cls::Plain) => match self.stmt.get(j + 1).copied() {
                    Some(g) if g.k == K::Group => {
                        self.blank(t.s..g.e);
                        j += 1;
                    }
                    _ => tags.push(t),
                },
                K::Id(Cls::Aggr | Cls::Qual | Cls::Attr) | K::Group | K::Brack => {}
                _ => break,
            }
            j += 1;
        }
        // C++ `class Foo final : ...`
        if tags.last().is_some_and(|t| self.text(t) == b"final") {
            tags.pop();
        }
        if tags.len() == 1 {
            if is_attribute_name(self.text(&tags[0])) {
                self.blank(tags[0].s..tags[0].e);
            }
            return;
        }
        let Some(keep) = (0..tags.len())
            .rev()
            .min_by_key(|&x| macro_score(self.text(&tags[x])))
        else {
            return;
        };
        for (x, t) in tags.iter().enumerate() {
            if x != keep {
                self.blank(t.s..t.e);
            }
        }
    }

    // -- statements ---------------------------------------------------------

    fn end_stmt(&mut self, end: End, at: usize) {
        if !self.stmt.is_empty() {
            match self.ctx() {
                Ctx::Init | Ctx::Asm => {}
                Ctx::Enum => self.enumerator(),
                Ctx::Code | Ctx::Function => {
                    if self.stmt.len() == 1 {
                        let m = self.stmt[0];
                        if matches!(end, End::Close) && m.k == K::Id(Cls::Plain) {
                            self.blank(m.s..m.e);
                        }
                    } else if matches!(end, End::Close) {
                        self.call_without_semicolon(at, true);
                    } else {
                        self.local(&end, at);
                    }
                }
                _ => {
                    if matches!(end, End::Semi) {
                        self.alt_heads.clear();
                    }
                    if matches!(end, End::Close) && self.only_macros() {
                        self.blank_plain_items(0..self.stmt.len());
                        self.stmt.clear();
                    }
                    let knr = self.declaration(&end, at);
                    if let (Some(name), End::Semi) = (knr, end) {
                        self.knr = Some((name, self.stmt[0].s));
                    }
                }
            }
        }
        self.stmt.clear();
        self.skip = false;
        self.nest = 0;
    }

    /// `#pragma inline_asm f, (g(size=4))`: the bodies are assembler text.
    fn pragma(&mut self, line: Range<usize>) {
        let mut words = self.t[line]
            .split(|&b| !is_ident_char(b))
            .filter(|w| w.first().is_some_and(|&b| is_ident_start(b)));
        if words.next() == Some(b"inline_asm") {
            self.inline_asm.extend(words.filter(|w| *w != b"size"));
        }
    }

    /// Only bare macros, each with arguments or on its own line.
    fn only_macros(&self) -> bool {
        self.stmt.iter().enumerate().all(|(j, t)| match t.k {
            K::Id(Cls::Plain) => j == 0 || t.first || self.stmt[j - 1].k == K::Group,
            K::Group => j > 0 && self.stmt[j - 1].k == K::Id(Cls::Plain),
            _ => false,
        })
    }

    fn enumerator(&mut self) {
        let mut names: Vec<Tok> = Vec::new();
        let mut calls: Vec<Range<usize>> = Vec::new();
        let mut j = 0;
        while let Some(t) = self.stmt.get(j).copied() {
            match t.k {
                K::Id(Cls::Plain) => match self.stmt.get(j + 1).copied() {
                    Some(g) if g.k == K::Group => {
                        calls.push(t.s..g.e);
                        j += 1;
                    }
                    _ => names.push(t),
                },
                K::Id(Cls::Attr) | K::Group | K::Brack => {}
                _ => break,
            }
            j += 1;
        }
        // `NAME DEPRECATED("x")`, but not a lone `ENTRY(x)`.
        if !names.is_empty() {
            for c in calls {
                self.blank(c);
            }
        }
        // Macro lines come before the name, attributes after it on its line.
        let keep = names.iter().rposition(|t| t.first).unwrap_or(0);
        for (x, t) in names.iter().enumerate() {
            if x != keep {
                self.blank(t.s..t.e);
            }
        }
    }

    /// Statement inside a function: only qualifier macros in declarations.
    fn local(&mut self, end: &End, at: usize) {
        let [a, b, ..] = self.stmt[..] else { return };
        if a.k == K::Id(Cls::Plain)
            && matches!(
                b.k,
                K::Id(Cls::Plain | Cls::Type | Cls::Qual | Cls::Aggr | Cls::Storage)
            )
        {
            self.declaration(end, at);
        }
    }

    /// Blank `[Plain [Group]]*` items (and attributes) in a token range.
    fn blank_plain_items(&mut self, r: Range<usize>) {
        for j in r {
            let t = self.stmt[j];
            match t.k {
                K::Id(Cls::Plain) => self.blank(t.s..t.e),
                K::Group
                    if j > 0 && matches!(self.stmt[j - 1].k, K::Id(Cls::Plain | Cls::Attr)) =>
                {
                    self.blank(t.s..t.e)
                }
                K::Id(Cls::Attr) => self.blank(t.s..t.e),
                _ => {}
            }
        }
    }

    /// Everything before the first keyword that can only start a declaration
    /// is a macro. Removes the tokens from the statement.
    fn blank_prefix(&mut self) {
        let mut k = 0;
        while let Some(t) = self.stmt.get(k) {
            match t.k {
                K::Id(Cls::Plain) => {}
                K::Group if k > 0 && self.stmt[k - 1].k == K::Id(Cls::Plain) => {}
                K::Id(
                    Cls::Typedef
                    | Cls::Storage
                    | Cls::Type
                    | Cls::Aggr
                    | Cls::Enum
                    | Cls::Namespace
                    | Cls::Cpp,
                ) => {
                    if k > 0 {
                        self.blank_plain_items(0..k);
                        self.stmt.drain(..k);
                    }
                    return;
                }
                _ => return,
            }
            k += 1;
        }
    }

    /// Analyze a complete declaration (or function header) at file scope or
    /// in a struct. Returns the function name when it is a function
    /// definition (`end` is `Open`) or a K&R header (`Semi`).
    fn declaration(&mut self, end: &End, at: usize) -> Option<Range<usize>> {
        // K&R: `f(a, b) int a;` ... `{`
        if matches!(end, End::Semi) && self.at_file_scope() {
            for k in 0..self.stmt.len().saturating_sub(2) {
                if self.stmt[k].k == K::Id(Cls::Plain)
                    && self.stmt[k + 1].k == K::Group
                    && self.stmt[k + 1].g.ident_list()
                    && matches!(self.stmt[k + 2].k, K::Id(_))
                    && knr_params_follow(self.t, at + 1)
                {
                    let t = self.stmt[k];
                    // The grammar has no K&R functions that return pointers.
                    for j in 0..k {
                        if self.stmt[j].k == K::Punct(b'*') {
                            self.blank(self.stmt[j].s..self.stmt[j].e);
                        }
                    }
                    self.stmt.truncate(k + 2);
                    return self.declarators(&End::Open).or(Some(t.s..t.e));
                }
            }
        }
        self.declarators(end)
    }

    fn declarators(&mut self, end: &End) -> Option<Range<usize>> {
        // A finished struct/enum body: only its declarators are left.
        if let Some(b) = self.stmt.iter().rposition(|t| t.k == K::Body) {
            self.after_body(b + 1);
            return None;
        }
        self.blank_prefix();
        // `extern "C" int f(void);`
        if self.stmt.len() > 2 && self.stmt[1].k == K::Str && self.text(&self.stmt[0]) == b"extern"
        {
            self.stmt.drain(..2);
            self.blank_prefix();
        }
        // Attributes carry nothing of interest and often confuse the parser.
        let in_code = matches!(self.ctx(), Ctx::Code | Ctx::Function);
        if !in_code {
            for j in 0..self.stmt.len() {
                let t = self.stmt[j];
                if t.k == K::Id(Cls::Attr) {
                    if let Some(g) = self.stmt.get(j + 1).filter(|g| g.k == K::Group) {
                        let e = g.e;
                        self.blank(t.s..e);
                    }
                }
            }
        }
        // C++ constructs follow other rules.
        if self.stmt.iter().any(|t| {
            matches!(
                t.k,
                K::Id(Cls::Cpp | Cls::Stmt | Cls::Namespace)
                    | K::Punct(b'<' | b'>' | b'&' | b'~' | b'.')
            )
        }) || self
            .stmt
            .windows(2)
            .any(|w| w[0].k == K::Punct(b':') && w[1].k == K::Punct(b':'))
        {
            return None;
        }
        if !in_code {
            self.unwrap_names();
        }
        self.unwrap_macros();
        let mut has_type = false;
        let mut from = 0;
        loop {
            let (next, stop) = self.items_end(from);
            let r = self.specifiers(from, next, stop, has_type, end);
            if stop == K::Punct(b'*') || (stop == K::Group && !has_type) {
                // Pointer: the name comes later, the type is complete.
                has_type = true;
                from = next + 1;
                while self.stmt.get(from).is_some_and(|t| t.k == K::Punct(b'*')) {
                    from += 1;
                }
                if stop == K::Punct(b'*') && from < self.stmt.len() {
                    continue;
                }
                return None;
            }
            // `name[4] ALIGNED(4)`
            if stop == K::Brack {
                let mut j = next;
                while self.stmt.get(j).is_some_and(|t| t.k == K::Brack) {
                    j += 1;
                }
                let mut z = j;
                while self
                    .stmt
                    .get(z)
                    .is_some_and(|t| matches!(t.k, K::Id(_) | K::Group))
                {
                    z += 1;
                }
                if from < next {
                    self.blank_plain_items(j..z);
                }
            }
            // `T *MACRO a, *MACRO b;`
            if stop == K::Punct(b',') && !in_code && !self.cpp && r.is_none() {
                has_type = true;
                from = next + 1;
                while self
                    .stmt
                    .get(from)
                    .is_some_and(|t| matches!(t.k, K::Punct(b'*') | K::Id(Cls::Qual)))
                {
                    from += 1;
                }
                if from < self.stmt.len() {
                    continue;
                }
            }
            if let (Some(r), End::Open) = (&r, end) {
                let name = self.stmt.iter().position(|t| t.s == r.start);
                if let Some(g) = name.and_then(|k| self.stmt.get(k + 1)).copied() {
                    self.parameters(g);
                }
            }
            return r.filter(|_| matches!(end, End::Open));
        }
    }

    /// `f(IN u8 *MACRO a, struct s *b MACRO)`: macros in the parameter list
    /// `g` of a function definition.
    fn parameters(&mut self, g: Tok) {
        if g.k != K::Group || g.e - g.s > 4096 {
            return;
        }
        let t = self.t;
        let stmt = std::mem::take(&mut self.stmt);
        let mut i = g.s + 1;
        loop {
            i = skip_ws(t, i);
            let b = t[i.min(g.e - 1)];
            if i + 1 >= g.e || b == b',' {
                let (mut from, mut has_type) = (0, false);
                loop {
                    let (next, stop) = self.items_end(from);
                    if next < self.stmt.len() && !matches!(stop, K::Punct(b'*') | K::Brack) {
                        break; // C++ or a function pointer
                    }
                    self.specifiers(from, next, stop, has_type, &End::Semi);
                    if stop != K::Punct(b'*') {
                        break;
                    }
                    has_type = true;
                    from = next + 1;
                }
                self.stmt.clear();
                if i + 1 >= g.e {
                    break;
                }
                i += 1;
                continue;
            }
            let s = i;
            let k = if is_ident_start(b) {
                i = ident_end(t, i);
                K::Id(classify(&t[s..i]))
            } else if matches!(b, b'(' | b'[') {
                let mut depth = 0;
                while i < g.e {
                    match t[i] {
                        b'(' | b'[' => depth += 1,
                        b')' | b']' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                    if depth == 0 {
                        break;
                    }
                }
                if b == b'(' {
                    K::Group
                } else {
                    K::Brack
                }
            } else {
                i += 1;
                K::Punct(b)
            };
            self.stmt.push(Tok {
                k,
                s,
                e: i,
                first: false,
                g: Group::default(),
            });
        }
        self.stmt = stmt;
    }

    /// `API type_t (name)(int a);` and `type_t *(name)(other_t *a);` (the
    /// parentheses keep a macro of that name from being expanded) can be read
    /// in other ways without knowing the types: drop the parentheses.
    fn unwrap_names(&mut self) {
        for j in 1..self.stmt.len().saturating_sub(1) {
            let (prev, g, args) = (self.stmt[j - 1], self.stmt[j], self.stmt[j + 1]);
            if g.k != K::Group || g.g.toks != 1 || !g.g.idents_only || args.k != K::Group {
                continue;
            }
            let typed = match prev.k {
                K::Punct(b'*') => j > 1,
                // `int PUBLIC(name)(int a);`: see `unwrap_macros`.
                K::Id(Cls::Plain) => {
                    macro_score(self.text(&prev)) < 2
                        || prev.e < g.s
                            && self.stmt[..j - 1]
                                .iter()
                                .all(|t| t.k == K::Id(Cls::Plain) && macro_score(self.text(t)) >= 2)
                }
                _ => false,
            };
            if !typed || args.g.first_star && args.g.toks != 1 {
                continue;
            }
            if !(args.g.param_list() || args.g.ident_list()) {
                continue;
            }
            let s = skip_ws(self.t, g.s + 1);
            let e = ident_end(self.t, s);
            self.blank(g.s..s);
            self.blank(e..g.e);
            self.stmt[j] = Tok {
                k: K::Id(Cls::Plain),
                s,
                e,
                first: false,
                g: Group::default(),
            };
        }
    }

    /// `int f OF((int a));` is a prototype of `f` and `int PUB(f)(int a);`
    /// declares something built from `f`: keep only the inside.
    fn unwrap_macros(&mut self) {
        self.calling_convention();
        let mut j = 1;
        while j + 1 < self.stmt.len() {
            let (m, g) = (self.stmt[j], self.stmt[j + 1]);
            j += 1;
            if m.k != K::Id(Cls::Plain) || g.k != K::Group || macro_score(self.text(&m)) < 2 {
                continue;
            }
            let prev = self.stmt[j - 2];
            if prev.k == K::Id(Cls::Plain) || (prev.k == K::Group && prev.g.first_star) {
                // `f OF((int a))`
                if let Some(inner) = self.inner_param_list(&g) {
                    self.blank(m.s..inner.start);
                    self.blank(inner.end..g.e);
                    let group = &mut self.stmt[j];
                    (group.s, group.e) = (inner.start, inner.end);
                    group.g = Group {
                        toks: 1,
                        param: true,
                        ..Group::default()
                    };
                    self.stmt.remove(j - 1);
                    continue;
                }
            }
            let params = self.stmt.get(j + 1).is_some_and(|p| {
                p.k == K::Group && !p.g.first_star && (p.g.param_list() || p.g.ident_list())
            });
            if params && g.g.toks == 1 && g.g.idents_only {
                let s = skip_ws(self.t, g.s + 1);
                let e = ident_end(self.t, s);
                self.blank(m.s..s);
                self.blank(e..g.e);
                let name = &mut self.stmt[j - 1];
                (name.s, name.e) = (s, e);
                self.stmt.remove(j);
            }
        }
    }

    /// `int (CALL_CONV *fp)(int);`
    fn calling_convention(&mut self) {
        let typed = |k: K| matches!(k, K::Id(Cls::Plain | Cls::Type | Cls::Aggr | Cls::Enum));
        let Some(j) = self.stmt.iter().position(|t| t.k == K::Group) else {
            return;
        };
        // Only a type in front: otherwise it is `int name(FILE *fp)`.
        if j == 0
            || !typed(self.stmt[j - 1].k)
            || self.stmt[j - 1].k == K::Id(Cls::Plain)
                && self.stmt[..j - 1]
                    .iter()
                    .any(|t| matches!(t.k, K::Id(Cls::Plain | Cls::Type)))
            || self.stmt[j + 1..].iter().all(|t| t.k != K::Group)
        {
            return;
        }
        let (t, g) = (self.t, self.stmt[j]);
        let s = skip_ws(t, g.s + 1);
        // `int (*VOLATILE name)(args)`
        if t.get(s) == Some(&b'*') {
            let s = skip_ws(t, s + 1);
            let e = ident_end(t, s);
            let name = skip_ws(t, e);
            let after = ident_end(t, name);
            if e > s
                && after > name
                && classify(&t[s..e]) == Cls::Plain
                && matches!(t.get(skip_ws(t, after)), Some(b')' | b'['))
            {
                self.blank(s..e);
            }
            return;
        }
        let e = ident_end(t, s);
        let star = skip_ws(t, e);
        if macro_score(&t[s..e]) < 2 || t.get(star) != Some(&b'*') {
            return;
        }
        let name = skip_ws(t, star + 1);
        let after = ident_end(t, name);
        if after > name && matches!(t.get(skip_ws(t, after)), Some(b')' | b'[')) {
            self.blank(s..e);
            self.stmt[j].g.first_star = true;
        }
    }

    /// `((int a, char b))`: the inner parentheses.
    fn inner_param_list(&self, g: &Tok) -> Option<Range<usize>> {
        let t = self.t;
        let s = skip_ws(t, g.s + 1);
        if t.get(s) != Some(&b'(') || g.e - s > 4096 {
            return None;
        }
        let mut depth = 0usize;
        let mut i = s;
        let (mut toks, mut param, mut last_word) = (0usize, false, false);
        while i + 1 < g.e {
            let b = t[i];
            if is_ident_start(b) {
                let e = ident_end(t, i);
                toks += 1;
                param |=
                    last_word || matches!(classify(&t[i..e]), Cls::Type | Cls::Qual | Cls::Aggr);
                last_word = true;
                i = e;
                continue;
            }
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        let rest = skip_ws(t, i + 1);
                        return (rest + 1 == g.e && (param || toks == 1)).then_some(s..i + 1);
                    }
                }
                b' ' | b'\t' | b'\r' | b'\n' | b'*' => {
                    i += 1;
                    continue;
                }
                b'"' | b'\'' | b'{' | b';' => return None,
                b'/' if matches!(t.get(i + 1), Some(b'*' | b'/')) => {
                    i = skip_ws(t, i);
                    continue;
                }
                _ => {}
            }
            toks += 1;
            last_word = false;
            i += 1;
        }
        None
    }

    /// Items (identifiers with an optional group) from `from`; returns the
    /// index of the token that ends them and its kind (`;` at the end).
    fn items_end(&self, from: usize) -> (usize, K) {
        let mut j = from;
        while let Some(t) = self.stmt.get(j) {
            match t.k {
                K::Id(Cls::Plain | Cls::Attr | Cls::Asm) => {
                    if let Some(g) = self.stmt.get(j + 1).filter(|g| g.k == K::Group) {
                        // `type (*name)(args)`
                        if g.g.first_star && t.k == K::Id(Cls::Plain) {
                            return (j + 1, K::Group);
                        }
                        j += 1;
                    }
                }
                K::Id(_) => {}
                k => return (j, k),
            }
            j += 1;
        }
        (j, K::Punct(b';'))
    }

    fn is_typedef(&self) -> bool {
        self.stmt.iter().take(3).any(|t| t.k == K::Id(Cls::Typedef))
    }

    /// The identifiers `from..to` in front of `stop`: find the type and the
    /// declared name, blank the rest. Returns the declared function name.
    fn specifiers(
        &mut self,
        from: usize,
        to: usize,
        stop: K,
        type_before: bool,
        end: &End,
    ) -> Option<Range<usize>> {
        // Plain identifiers after the last type keyword.
        let mut has_type = type_before;
        let mut q: Vec<(Tok, Option<Tok>)> = Vec::new();
        let mut j = from;
        let mut tag = false;
        while j < to {
            let t = self.stmt[j];
            let g = self
                .stmt
                .get(j + 1)
                .copied()
                .filter(|g| g.k == K::Group && j + 1 < to);
            let own_type = K::Id(Cls::Type) == t.k
                && j + 1 == to
                && (has_type || !q.is_empty())
                && self.is_typedef()
                && self.t[t.s..t.e].ends_with(b"_t");
            match t.k {
                // `typedef u8 uint8_t;`: the name, not the type.
                _ if own_type => q.push((t, None)),
                K::Id(Cls::Plain) => {
                    if tag {
                        tag = false; // struct tag
                    } else {
                        q.push((t, g));
                    }
                }
                K::Id(Cls::Aggr | Cls::Enum) => {
                    has_type = true;
                    tag = true;
                    self.blank_items(&q);
                    q.clear();
                }
                K::Id(Cls::Type) => {
                    has_type = true;
                    // `f(void) MACRO int x`: whatever came before is no name.
                    self.blank_items(&q);
                    q.clear();
                }
                _ => {}
            }
            j += if g.is_some() { 2 } else { 1 };
        }
        let text = self.t;
        let score = |t: &Tok| macro_score(&text[t.s..t.e]);
        // `int PRIVATE(state);` in a struct: the macro wraps the field name.
        if let (true, Some((m, Some(g)))) = (has_type || q.len() > 1, q.last().copied()) {
            if self.ctx() == Ctx::Members
                && !self.cpp
                && g.g.toks == 1
                && g.g.idents_only
                && score(&m) >= 2
                && matches!(stop, K::Punct(b';' | b',' | b':') | K::Brack)
                && matches!(end, End::Semi)
                && q[..q.len() - 1].iter().filter(|x| x.1.is_none()).count()
                    == if has_type { 0 } else { 1 }
            {
                self.blank(m.s..g.s + 1);
                self.blank(g.e - 1..g.e);
                return None;
            }
        }
        // `name(...)` that declares a function.
        let fn_like = |k: usize| -> bool {
            let (t, Some(g)) = &q[k] else { return false };
            if g.g.value {
                return false;
            }
            if score(t) < 2 {
                return true;
            }
            // Macro-like name: a parameter list, and not `name ATTR()`.
            g.g.param_list()
                && !(g.g.toks == 0
                    && q[..k].iter().any(|(p, pg)| pg.is_none() && score(p) < 2)
                    && (has_type || k > 1))
        };
        if q.is_empty() {
            return None;
        }
        // Pointer or `(*fp)`: only the type is here.
        if matches!(stop, K::Punct(b'*') | K::Group) {
            if type_before {
                return None;
            }
            let keep = if has_type {
                None
            } else {
                (0..q.len())
                    .rev()
                    .filter(|&k| q[k].1.is_none())
                    .min_by_key(|&k| score(&q[k].0))
            };
            if has_type || keep.is_some() {
                let rest: Vec<_> = (0..q.len())
                    .filter(|k| Some(*k) != keep)
                    .map(|k| q[k])
                    .collect();
                self.blank_items(&rest);
            }
            return None;
        }
        let open = matches!(end, End::Open) && stop == K::Punct(b';');
        let mut name = (0..q.len())
            .filter(|&k| fn_like(k) && (has_type || k > 0))
            .min_by_key(|&k| score(&q[k].0));
        if name.is_none() && open {
            // A definition whatever the arguments look like.
            name = (0..q.len())
                .rev()
                .filter(|&k| q[k].1.is_some() && (has_type || k > 0))
                .min_by_key(|&k| score(&q[k].0));
        }
        if let Some(k) = name {
            let (nt, ng) = q[k];
            let ident_args = ng.is_some_and(|g| g.g.ident_list());
            // Everything after the parameter list is an attribute.
            let tail: Vec<_> = q[k + 1..].to_vec();
            let mut rest: Vec<_> = q[..k].to_vec();
            if !has_type {
                let ty = (0..k)
                    .rev()
                    .filter(|&x| q[x].1.is_none())
                    .min_by_key(|&x| score(&q[x].0));
                if let Some(x) = ty {
                    // `UNIT_HEADER\nTEST(Group, Name)\n{`: no function.
                    if open && ident_args && score(&q[x].0) >= 2 && score(&nt) >= 2 {
                        self.blank_items(&rest);
                        return None;
                    }
                    rest.remove(x);
                } else {
                    // Only `MACRO(args)` items before the name.
                    let (mt, mg) = q[k - 1];
                    rest.pop();
                    if ident_args && score(&nt) >= 2 {
                        // `DECLARE(x)\nTEST(Group, Name)\n{`
                        self.blank_items(&q[..k]);
                        return None;
                    } else if let Some(g) = mg {
                        self.blank_items(&rest);
                        self.macro_type(&mt, &g);
                        self.blank_items(&tail);
                        return Some(nt.s..nt.e);
                    }
                }
            }
            self.blank_items(&rest);
            if !tail.iter().any(|(t, _)| score(t) == 0) || open {
                self.blank_items(&tail);
                for (t, g) in &tail {
                    let w = self.text(t);
                    if g.is_none() && self.attributes.len() < 16 && !self.attributes.contains(&w) {
                        self.attributes.push(w);
                    }
                }
            }
            return Some(nt.s..nt.e);
        }
        // Variable, field or typedef name.
        let need = if has_type { 1 } else { 2 };
        let mut names: Vec<Tok> = q
            .iter()
            .filter(|(_, g)| g.is_none())
            .map(|(t, _)| *t)
            .collect();
        if names.is_empty() {
            // `MACRO(x)` alone.
            if matches!(end, End::Close) {
                self.blank_items(&q);
            } else if q.len() > 1 {
                // `DECLARE_A(x)\nDECLARE_B(y);`
                self.blank_items(&q[..q.len() - 1]);
            } else if self.ctx() == Ctx::Members && !self.cpp {
                self.wrapped_member(&q);
            }
            return None;
        }
        if !has_type && names.len() == 1 {
            match q.len() {
                1 => {
                    if matches!(end, End::Close) {
                        self.blank_items(&q);
                    }
                }
                _ if q[0].1.is_some() => {
                    // `MACRO(x) name;`
                    let (mt, mg) = q[0];
                    let last = q[q.len() - 1];
                    if self.attributes.contains(&self.text(&last.0)) {
                        // `DECLARE_TASK(name) ATTRIBUTE;`
                        self.blank_items(&q);
                    } else if last.1.is_none() && !matches!(end, End::Close) {
                        if let Some(g) = mg {
                            self.macro_type(&mt, &g);
                        }
                    } else {
                        self.blank_items(&q[..q.len() - 1]);
                    }
                }
                _ => {
                    // `HEADER DECLARE(x);`
                    if matches!(end, End::Close) {
                        self.blank_items(&q);
                    }
                }
            }
            return None;
        }
        if names.len() < need {
            return None;
        }
        // Attribute macros with arguments.
        let grouped: Vec<_> = q.iter().filter(|(_, g)| g.is_some()).copied().collect();
        self.blank_items(&grouped);
        while names.len() > need {
            let worst = names.iter().map(|t| macro_score(self.text(t))).max();
            let least = names.iter().map(|t| macro_score(self.text(t))).min();
            if has_type && worst == least {
                if from > 0 && self.stmt[from - 1].k == K::Punct(b'*') {
                    // `T *MACRO name;`: qualifiers come before the name.
                    names.pop();
                    for t in names {
                        self.blank(t.s..t.e);
                    }
                }
                break; // `uint8_t A B;`: cannot tell
            }
            // An attribute after the name, a macro in front, or else the
            // most macro-like one.
            let sc = |t: &Tok| macro_score(self.text(t));
            let Some(k) = names
                .iter()
                .rposition(|t| is_attribute_name(self.text(t)))
                .or_else(|| (sc(&names[0]) >= 2).then_some(0))
                .or_else(|| names.iter().position(|t| Some(sc(t)) == worst))
            else {
                break;
            };
            let t = names.remove(k);
            self.blank(t.s..t.e);
        }
        None
    }

    fn blank_items(&mut self, items: &[(Tok, Option<Tok>)]) {
        for (t, g) in items {
            self.blank(t.s..g.map_or(t.e, |g| g.e));
        }
    }

    /// `MACRO(args) name`: the macro yields the type; `int` stands in.
    fn macro_type(&mut self, m: &Tok, g: &Tok) {
        self.blank(m.s..g.e);
        if g.e - m.s >= 3
            && self.t[m.s..m.s + 3]
                .iter()
                .all(|c| !matches!(c, b'\n' | b'\r'))
        {
            self.out.edits.push(Edit::Put(m.s, b"int"));
        }
    }

    /// `PACK_FIELD(u16_t len);` in a struct: keep the declaration inside.
    fn wrapped_member(&mut self, q: &[(Tok, Option<Tok>)]) {
        let [(m, Some(g))] = q else { return };
        if self.stmt.len() == 2 && g.g.commas == 0 && g.g.param && macro_score(self.text(m)) >= 2 {
            self.blank(m.s..g.s + 1);
            self.blank(g.e - 1..g.e);
        }
    }

    /// Declarators after a struct/enum body: `} MACRO name MACRO(4);`
    fn after_body(&mut self, from: usize) {
        let mut names: Vec<Tok> = Vec::new();
        let mut j = from;
        while let Some(t) = self.stmt.get(j).copied() {
            match t.k {
                K::Id(Cls::Plain) => match self.stmt.get(j + 1).copied() {
                    Some(g) if g.k == K::Group => {
                        if g.g.first_star {
                            break;
                        }
                        self.blank(t.s..g.e);
                        j += 1;
                    }
                    _ => names.push(t),
                },
                K::Id(Cls::Attr) => {
                    if let Some(g) = self.stmt.get(j + 1).filter(|g| g.k == K::Group) {
                        let e = g.e;
                        self.blank(t.s..e);
                        j += 1;
                    }
                }
                K::Id(Cls::Qual) | K::Brack => {}
                _ => break,
            }
            j += 1;
        }
        if names.len() == 1 {
            let typedef = self.stmt.iter().any(|t| t.k == K::Id(Cls::Typedef));
            if !typedef && is_attribute_name(self.text(&names[0])) {
                self.blank(names[0].s..names[0].e);
            }
            return;
        }
        let Some(least) = names.iter().map(|t| macro_score(self.text(t))).min() else {
            return;
        };
        if names.iter().all(|t| macro_score(self.text(t)) == least) {
            return;
        }
        let keep = names
            .iter()
            .position(|t| macro_score(self.text(t)) == least);
        for (x, t) in names.iter().enumerate() {
            if Some(x) != keep {
                self.blank(t.s..t.e);
            }
        }
    }

    // -- preprocessor -------------------------------------------------------

    /// Handle the directive whose `#` is at `i`; returns where to continue.
    fn directive(&mut self, i: usize) -> usize {
        let t = self.t;
        let (name, after) = directive_name(t, i);
        let kind = directive_kind(name);
        let end = directive_end(t, after);
        self.macros_before_directive(i, end);
        // Without the directives `A = 1` and the `A = 2` of the other branch
        // are neighbours.
        let mut comma = false;
        if self.ctx() == Ctx::Enum
            && self.nest == 0
            && matches!(kind, Dir::Else | Dir::Endif)
            && self.conds.last().is_some_and(|c| !c.split)
        {
            // The last enumerator of a branch needs no comma.
            comma =
                self.chunk > 0 && !self.stmt.is_empty() && t.get(skip_ws(t, end)) != Some(&b',');
            self.end_stmt(End::Semi, i);
        }
        let inside = !self.stmt.is_empty()
            || self.nest > 0
            || matches!(self.ctx(), Ctx::Init | Ctx::Asm)
            || self.extra > 0;
        match kind {
            Dir::Other => {
                if name == b"pragma" {
                    self.pragma(after..end);
                }
                if inside || self.ctx() == Ctx::Enum {
                    self.blank(i..end);
                }
                end
            }
            Dir::If => {
                let split = inside || self.starts_with_else(end);
                let mut line = i..end;
                let mut next = end;
                if is_if_zero(t, i) && self.budget > 0 {
                    let b = self.look_over(end);
                    if (split || !b.balanced) && b.end < t.len() {
                        // Dead branch that would confuse the parser.
                        self.blank(end..b.end);
                        let (nm, a) = directive_name(t, b.end);
                        if split && directive_kind(nm) == Dir::Else {
                            let e = directive_end(t, a);
                            self.blank(i..e);
                            line = i..e;
                            next = e;
                        } else {
                            next = b.end;
                        }
                    }
                }
                if split || self.chunk > 0 {
                    self.blank(line.clone());
                }
                self.conds.push(Cond {
                    line,
                    split,
                    later: false,
                    depth: self.stack.len(),
                    id: self.stack.last().map_or(0, |f| f.id),
                });
                next
            }
            Dir::Else => {
                let Some(c) = self.conds.last() else {
                    return end;
                };
                let (depth, id, split) = (c.depth, c.id, c.split);
                if !c.later {
                    let same = !inside
                        && depth == self.stack.len()
                        && id == self.stack.last().map_or(0, |f| f.id);
                    if split || !same {
                        return self.keep_first_branch(i);
                    }
                }
                if let Some(c) = self.conds.last_mut() {
                    c.later = true;
                }
                if self.chunk > 0 {
                    self.blank(i..end);
                }
                if comma {
                    self.out.edits.push(Edit::Put(i, b","));
                }
                if self.budget > 0 {
                    let b = self.look_over(end);
                    if (!b.balanced || self.starts_with_else(end)) && b.end < t.len() {
                        self.alternative_header(end..b.end);
                        self.blank(i..b.end);
                        return b.end;
                    }
                }
                end
            }
            Dir::Endif => {
                let Some(c) = self.conds.pop() else {
                    return end;
                };
                // `label:` needs a statement, which comes after the line.
                let label = self.label_end > c.line.end && skip_ws(t, self.label_end) == i;
                let same = !inside
                    && !label
                    && c.depth == self.stack.len()
                    && c.id == self.stack.last().map_or(0, |f| f.id);
                if self.chunk > 0 || c.split {
                    self.blank(i..end);
                    if comma {
                        self.out.edits.push(Edit::Put(i, b","));
                    }
                } else if !same && !c.later {
                    self.blank(c.line);
                    self.blank(i..end);
                }
                end
            }
        }
    }

    /// The first branch of the innermost conditional does not consist of
    /// whole statements: keep it, drop the others and the directives.
    /// `i` is the `#` of the first `#else`/`#elif`.
    fn keep_first_branch(&mut self, i: usize) -> usize {
        let t = self.t;
        if let Some(c) = self.conds.pop() {
            self.blank(c.line);
        }
        let mut p = i;
        loop {
            let (nm, a) = directive_name(t, p);
            let kind = directive_kind(nm);
            let e = directive_end(t, a);
            if kind == Dir::Endif || self.budget == 0 {
                self.blank(i..e);
                return e;
            }
            let b = self.look_over(e);
            self.alternative_header(e..b.end);
            p = b.end;
            if p >= t.len() {
                // No `#endif`: give up on dropping anything.
                self.blank(i..e);
                return e;
            }
        }
    }

    fn starts_with_else(&self, from: usize) -> bool {
        if !matches!(self.ctx(), Ctx::Code | Ctx::Function) {
            return false;
        }
        let p = skip_ws(self.t, from);
        self.t[p..].starts_with(b"else") && ident_end(self.t, p) == p + 4
    }

    /// Look over a conditional branch starting at `from` (after the directive
    /// line). Nested conditionals count with their first branch.
    fn look_over(&mut self, from: usize) -> Branch {
        let t = self.t;
        let n = t.len();
        let mut i = from;
        let mut first = true;
        let mut depth = 0i64;
        let mut low = false;
        let mut paren = 0i64;
        let mut last = b';';
        // For nested conditionals: true while in a later branch.
        let mut nested: Vec<bool> = Vec::new();
        let mut end = n;
        while i < n {
            let b = t[i];
            match b {
                b'\n' | b'\r' => {
                    first = true;
                    i += 1;
                    continue;
                }
                b' ' | b'\t' | 0x0b | 0x0c | b'\\' => {
                    i += 1;
                    continue;
                }
                b'/' if i + 1 < n && t[i + 1] == b'*' => {
                    i = skip_comment(t, i);
                    continue;
                }
                b'/' if i + 1 < n && t[i + 1] == b'/' => {
                    i = skip_line_comment(t, i);
                    continue;
                }
                b'#' if first => {
                    let (nm, a) = directive_name(t, i);
                    match directive_kind(nm) {
                        Dir::If => nested.push(false),
                        Dir::Else => match nested.last_mut() {
                            Some(x) => *x = true,
                            None => {
                                end = i;
                                break;
                            }
                        },
                        Dir::Endif => {
                            if nested.pop().is_none() {
                                end = i;
                                break;
                            }
                        }
                        Dir::Other => {}
                    }
                    i = directive_end(t, a);
                    continue;
                }
                _ => {}
            }
            first = false;
            let live = !nested.contains(&true);
            if b == b'"' || b == b'\'' {
                i = skip_quoted(t, i);
                last = b;
                continue;
            }
            if is_ident_start(b) {
                i = ident_end(t, i);
                last = b'a';
                continue;
            }
            if live {
                match b {
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        low |= depth < 0;
                    }
                    b'(' => paren += 1,
                    b')' => paren -= 1,
                    _ => {}
                }
                last = b;
            }
            i += 1;
        }
        self.budget = self.budget.saturating_sub(end - from);
        // The last token may be a bare macro; only clear cases count.
        let whole = !matches!(last, b'(' | b'[' | b'=' | b'*' | b'+' | b'|' | b'&' | b'?');
        Branch {
            end,
            balanced: depth == 0 && !low && paren == 0 && whole,
        }
    }

    /// `name(...)` or `name(...) {` at the end of a dropped branch: another
    /// header of the function that follows.
    fn alternative_header(&mut self, r: Range<usize>) {
        // The kept branch may already have opened the body.
        let open = match self.stack.last() {
            Some(f) if f.ctx == Ctx::Function && self.stmt.is_empty() => f.function,
            _ => None,
        };
        if !(open.is_some() || self.at_file_scope()) || r.end - r.start > 4096 {
            return;
        }
        let mut sub = Pass {
            t: &self.t[..r.end],
            cpp: self.cpp,
            chunk: 0,
            out: Dialect::default(),
            stmt: Vec::new(),
            stack: Vec::new(),
            next_id: 1,
            extra: 0,
            nest: 0,
            skip: false,
            conds: Vec::new(),
            last_boundary: 0,
            knr: None,
            alt_heads: Vec::new(),
            attributes: Vec::new(),
            inline_asm: Vec::new(),
            label_end: 0,
            budget: 0,
            code_after: 0..0,
        };
        // Tokenize up to an opening brace.
        let t = sub.t;
        let mut i = r.start;
        while i < t.len() {
            let b = t[i];
            if is_ident_start(b) {
                let e = ident_end(t, i);
                sub.ident(i, e, false);
                i = e;
            } else if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'\\') {
                i += 1;
            } else if b == b'/' && matches!(t.get(i + 1), Some(b'*' | b'/')) {
                i = skip_ws(t, i);
            } else if b == b'"' || b == b'\'' {
                let e = skip_quoted(t, i);
                sub.push(K::Str, i, e, false);
                i = e;
            } else if b == b'#' || b == b'{' {
                break;
            } else {
                sub.punct(b, i, false);
                i += 1;
            }
        }
        let k = sub.stmt.len();
        if k >= 2 && sub.nest == 0 && sub.stmt[k - 1].k == K::Group {
            let nm = sub.stmt[k - 2];
            if nm.k == K::Id(Cls::Plain) && !sub.stmt[k - 1].g.value {
                let Some(at) = open else {
                    self.alt_heads.push(nm.s..nm.e);
                    return;
                };
                let main = &self.out.functions[at];
                if t.get(i) == Some(&b'{') && t[main.name.clone()] != t[nm.s..nm.e] {
                    let start = main.start;
                    let head = FnHead {
                        name: nm.s..nm.e,
                        text: Some(t[nm.s..nm.e].into()),
                        start,
                        end: 0,
                    };
                    self.out.functions.insert(at, head);
                    if let Some(f) = self.stack.last_mut() {
                        f.function = Some(at + 1);
                    }
                }
            }
        }
    }

    /// The statement so far may consist of bare macros only, before the
    /// directive `hash..end`: blank them if a new declaration follows.
    fn macros_before_directive(&mut self, hash: usize, end: usize) {
        if self.stmt.is_empty() || self.nest > 0 || self.skip {
            return;
        }
        let code = match self.ctx() {
            Ctx::Code | Ctx::Function => true,
            Ctx::Init | Ctx::Asm | Ctx::Enum => return,
            _ => false,
        };
        for (j, t) in self.stmt.iter().enumerate() {
            match t.k {
                K::Id(Cls::Plain) => {}
                K::Group if j > 0 && self.stmt[j - 1].k == K::Id(Cls::Plain) => {}
                _ => return,
            }
        }
        let grouped = self.stmt.last().is_some_and(|t| t.k == K::Group);
        if code && (self.stmt.len() > 1 + grouped as usize || !self.stmt[0].first) {
            return;
        }
        // Next code after this and any following directives.
        let t = self.t;
        let mut p = end;
        if self.code_after.contains(&end) {
            p = self.code_after.end;
        } else {
            loop {
                p = skip_ws(t, p);
                if t.get(p) == Some(&b'#') {
                    let (_, a) = directive_name(t, p);
                    p = directive_end(t, a);
                } else {
                    break;
                }
            }
            self.code_after = end..p;
        }
        let is_macro = match t.get(p) {
            None | Some(b'}') => true,
            Some(&c) if is_ident_start(c) => {
                let e = ident_end(t, p);
                match classify(&t[p..e]) {
                    Cls::Plain if !code => {
                        let q = skip_ws(t, e);
                        match t.get(q) {
                            Some(b'(') => grouped,
                            Some(&c) if is_ident_start(c) || c == b'*' => true,
                            _ => grouped,
                        }
                    }
                    _ => true,
                }
            }
            Some(b'*' | b'(') => code && !grouped,
            _ => false,
        };
        if is_macro && code && grouped {
            self.call_without_semicolon(hash, true);
            self.stmt.clear();
        } else if is_macro {
            self.blank_plain_items(0..self.stmt.len());
            self.stmt.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::apply_edits;

    fn out(src: &str) -> String {
        let d = analyze(src.as_bytes(), false, 0);
        let mut b = src.as_bytes().to_vec();
        apply_edits(&mut b, &d.edits);
        assert_eq!(b.len(), src.len());
        String::from_utf8(b).unwrap()
    }

    fn squash(s: &str) -> String {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Text that must come out unchanged.
    fn same(src: &str) {
        assert_eq!(out(src), src);
    }

    #[test]
    fn valid_c_is_not_changed() {
        for src in [
            "unit_t\nf (int a)\n{\n}\n",
            "UNIT_T\nf (void);\n",
            "int f(a, b)\nint a; char *b;\n{\n}\n",
            "main(argc, argv)\nint argc;\nchar **argv;\n{\n}\n",
            "TEST(Group, Name)\n{\n}\n",
            "ISR(VEC) {}\n",
            "static const unit_t g_a = 1, * gp_b, g_c[3];\n",
            "struct s { unit_t a; unit_t b : 3, c; struct s * next; unit_t (*cb)(int); };\n",
            "typedef unit_t (*fp_t)(int a, char b);\n",
            "typedef struct s s_t;\n",
            "enum e { A, B = 2, C = F(1, 2), };\n",
            "DECLARE_THING(a, b);\n",
            "struct s f(struct s * p) { return *p; }\n",
            "void f(void) { unit_t a; UNIT b = 1; A * c; x: goto x; for (;;) { foo(a); } }\n",
            "unit_t g_u = (unit_t) { .a = 1 };\n",
            "#if A\nint a;\n#else\nint b;\n#endif\n",
            "struct s {\n#if A\nint a;\n#endif\nint b;\n};\n",
            "enum e {\nA,\n#if X\nB,\n#endif\nC\n};\n",
            "int (foo)(void);\nint (*bar)(void);\n",
            "unsigned long long int g_x;\n",
        ] {
            same(src);
        }
    }

    #[test]
    fn macros_are_blanked() {
        for (src, want) in [
            ("HDR\ntypedef int a_t;", "typedef int a_t;"),
            ("HDR(1)\ntypedef int a_t;", "typedef int a_t;"),
            ("HDR\nunit_t a;", "unit_t a;"),
            ("HDR\nunit_t f(void);", "unit_t f(void);"),
            ("HDR\nunit_t * f(void);", "unit_t * f(void);"),
            ("HDR extern \"C\" {\nint a;\n}\n", "int a;"),
            ("__IO uint32_t A;", "uint32_t A;"),
            ("uint8_t a[4] ALIGN(4);", "uint8_t a[4] ;"),
            ("uint8_t a ALIGN(4) = 3;", "uint8_t a = 3;"),
            ("struct PACKED s { int a; } ;", "struct s { int a; } ;"),
            ("MK(x) f(void) { }", "int f(void) { }"),
            (
                "typedef __PACKED_STRUCT { int a; } s_t;",
                "typedef struct { int a; } s_t;",
            ),
            (
                "struct s { PACK_FIELD(u8_t a); int b; };",
                "struct s { u8_t a ; int b; };",
            ),
            ("int a;\nFTR\n", "int a;"),
            ("int a;\nFTR\n#endif\n", "int a; #endif"),
        ] {
            assert_eq!(squash(&out(src)), want, "{src}");
        }
    }

    #[test]
    fn function_heads_with_ranges() {
        let src =
            "HDR\nstatic unit_t f(int a) { if (a) { } }\nint g(a) int a; { }\nTEST(a, b) { }\n";
        let d = analyze(src.as_bytes(), false, 0);
        let got: Vec<(&str, &str)> = d
            .functions
            .iter()
            .map(|f| (&src[f.name.clone()], &src[f.start..f.end]))
            .collect();
        assert_eq!(
            got,
            vec![
                ("f", "static unit_t f(int a) { if (a) { } }"),
                ("g", "int g(a) int a; { }"),
            ]
        );
    }

    #[test]
    fn chunk_boundaries_are_statement_starts() {
        let mut src =
            String::from("#ifndef H\n#define H\n#ifdef __cplusplus\nextern \"C\" {\n#endif\n");
        for i in 0..300 {
            src.push_str(&format!(
                "/* {i} */\ntypedef struct\n{{\n  int a;\n  union {{ int b; }} c;\n}} s{i}_t;\n#ifdef X\nint v{i}\n[4];\n#endif\nunit_t\nf{i}(void)\n{{\n  if (a)\n  {{\n  }}\n}}\n"
            ));
        }
        src.push_str("#ifdef __cplusplus\n}\n#endif\n#endif\n");
        let d = analyze(src.as_bytes(), false, 1000);
        assert!(d.boundaries.len() > 20, "{}", d.boundaries.len());
        for &b in &d.boundaries {
            assert!(
                ["typedef", "int v", "unit_t"]
                    .iter()
                    .any(|p| src[b..].starts_with(p)),
                "{:?}",
                &src[b..(b + 20).min(src.len())]
            );
        }
        let mut buf = src.clone().into_bytes();
        apply_edits(&mut buf, &d.edits);
        let s = String::from_utf8(buf).unwrap();
        assert!(!s.contains("#if") && !s.contains("#endif"));
        assert_eq!(s.matches('{').count(), s.matches('}').count());
    }

    #[test]
    fn hostile_input_ends_quickly() {
        let n = 200_000;
        for src in [
            "(".repeat(n),
            "{".repeat(n),
            "}".repeat(n),
            "a ".repeat(n),
            "a(".repeat(n),
            "struct {".repeat(n),
            "#if\n#else\n".repeat(n),
            "#else\n#endif\n".repeat(n),
            "x\n#if A\n{\n#else\n".repeat(n / 4),
            "f(a) int a;".repeat(n / 4),
            "A\n#x\n".repeat(n / 4),
            "=".repeat(n),
            "extern \"C\" {".repeat(n / 8),
            "#if 0\n(".repeat(n / 8),
        ] {
            let t = std::time::Instant::now();
            analyze(src.as_bytes(), false, 0);
            analyze(src.as_bytes(), false, 1000);
            assert!(
                t.elapsed().as_secs() < 5,
                "{:?} took {:?}",
                &src[..12],
                t.elapsed()
            );
        }
    }
}
