//! Leaves out what the index does not need before a file is parsed: comments,
//! directives other than conditionals (`#define` lines are read by the
//! lexer), long blanks and, in C, initializers of globals and statements
//! without a call or a type. Parsing takes four fifths of the indexing time
//! and depends on the length of the text.
//!
//! What remains gives the same symbols; `Compact::origin` tells where they
//! are in the original text. Open documents are always parsed as a whole.
//!
//! Works on neutralized text (see `dialect`). Whatever looks unusual is
//! copied as it is.
use std::ops::Range;

use crate::dialect::{
    directive_end, directive_name, ident_end, skip_comment, skip_line_comment, FnHead,
};
use crate::lexer::{skip_number, skip_quoted};
use crate::text::is_ident_start;

#[derive(Debug, Default)]
pub struct Compact {
    pub text: Vec<u8>,
    /// (offset in `text`, offset in the original) where copied parts start.
    map: Vec<(u32, u32)>,
}

impl Compact {
    /// Original offset of the byte at `at`.
    pub fn origin(&self, at: usize) -> usize {
        let i = self.map.partition_point(|m| m.0 as usize <= at);
        match self.map.get(i.wrapping_sub(1)) {
            Some(&(from, orig)) => orig as usize + (at - from as usize),
            None => at,
        }
    }

    /// Original offset of the end `at` of a range.
    pub fn origin_end(&self, at: usize) -> usize {
        match at {
            0 => 0,
            _ => self.origin(at - 1) + 1,
        }
    }

    fn copy(&mut self, t: &[u8], r: Range<usize>) {
        let at = self.text.len();
        let follows = self
            .map
            .last()
            .is_some_and(|m| m.1 as usize + (at - m.0 as usize) == r.start);
        if !follows {
            self.map.push((at as u32, r.start as u32));
        }
        self.text.extend_from_slice(&t[r]);
    }

    fn truncate(&mut self, len: usize) {
        self.text.truncate(len);
        while self.map.last().is_some_and(|m| m.0 as usize >= len) {
            self.map.pop();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Block {
    /// Function body or a block in one.
    Code,
    /// Initializer of a global; its text starts at this output offset.
    Init(usize),
    /// Struct body, initializer in code, ...
    Other,
}

/// The current statement (or declaration).
#[derive(Debug, Clone, Copy, Default)]
struct Stmt {
    /// Output offset of its first token.
    start: Option<usize>,
    /// Contains a call, a type or something unusual.
    keep: bool,
    /// `struct`, `=`, `return`: a brace is no block.
    no_block: bool,
    /// `?`: a colon ends no label.
    question: bool,
    /// Open `(` and `[`.
    nest: u32,
}

/// The last token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Last {
    /// An identifier; `(` after it makes a call.
    Name,
    /// `else`, `do`
    Clause,
    Char(u8),
}

/// `functions`: the function definitions of a C text, in order; `None` for
/// C++, where only comments, directives and blanks are left out. `base`:
/// where `t` starts in the text their offsets refer to.
pub fn compact(t: &[u8], functions: Option<&[FnHead]>, base: usize) -> Compact {
    let n = t.len();
    let mut out = Compact {
        text: Vec::with_capacity(n),
        map: Vec::new(),
    };
    let c = functions.is_some();
    let mut functions = functions.unwrap_or_default().iter().peekable();
    let mut blocks: Vec<Block> = Vec::new();
    let mut stmt = Stmt::default();
    let mut last = Last::Char(b';');
    let mut i = 0;
    let mut line_start = true;
    while i < n {
        // Blanks and comments.
        let from = i;
        let mut breaks = false;
        while i < n {
            match t[i] {
                b' ' | b'\t' | 0x0b | 0x0c => i += 1,
                b'\n' | b'\r' => {
                    breaks = true;
                    i += 1;
                }
                b'/' if matches!(t.get(i + 1), Some(b'*' | b'/')) => {
                    let s = i;
                    i = if t[i + 1] == b'*' {
                        skip_comment(t, i)
                    } else {
                        skip_line_comment(t, i)
                    };
                    breaks |= memchr::memchr2(b'\n', b'\r', &t[s..i]).is_some();
                }
                _ => break,
            }
        }
        line_start |= breaks;
        if i > from {
            // One blank is enough, also where statements were left out: a line
            // break if there is one (a directive may stand before or after).
            match out.text.last() {
                Some(b'\n') => {}
                Some(b' ') if !breaks => {}
                _ => out.text.push(if breaks { b'\n' } else { b' ' }),
            }
            continue;
        }
        let b = t[i];
        if b == b'#' && line_start {
            let (name, after) = directive_name(t, i);
            let end = directive_end(t, after);
            if !matches!(
                name,
                b"define" | b"include" | b"undef" | b"pragma" | b"error" | b"warning" | b"line"
            ) {
                stmt.keep |= stmt.start.is_some();
                out.copy(t, i..end);
            }
            i = end;
            continue;
        }
        line_start = false;
        let end = match b {
            b'"' | b'\'' => skip_quoted(t, i),
            b'0'..=b'9' => skip_number(t, i),
            _ if is_ident_start(b) => ident_end(t, i),
            _ => i + 1,
        };
        let r = i..end;
        i = end;
        let code = blocks.last() == Some(&Block::Code);
        if !c || !(code || blocks.is_empty()) {
            // Only the end of the block matters.
            match b {
                b'{' if c => blocks.push(Block::Other),
                b'}' if c => {
                    if let Some(Block::Init(at)) = blocks.pop() {
                        if !stmt.keep {
                            out.truncate(at);
                        }
                    }
                    last = Last::Char(b'}');
                }
                _ => {}
            }
            out.copy(t, r);
            continue;
        }
        if stmt.start.is_none() {
            stmt.start = Some(out.text.len());
        }
        let mut now = Last::Char(b);
        match b {
            b'(' | b'[' => {
                stmt.keep |= b == b'(' && last == Last::Name;
                stmt.nest += 1;
            }
            b')' | b']' => stmt.nest = stmt.nest.saturating_sub(1),
            b'=' if stmt.nest == 0 => stmt.no_block = true,
            b'?' if stmt.nest == 0 => stmt.question = true,
            b':' if code && stmt.nest == 0 && !stmt.question => {
                out.copy(t, r);
                (stmt, last) = (Stmt::default(), now);
                continue;
            }
            b';' if stmt.nest == 0 => {
                let start = stmt.start.unwrap_or_default();
                if code && !stmt.keep {
                    out.truncate(start);
                }
                // An empty statement is only needed after a label.
                let before = out.text.iter().rfind(|b| !b.is_ascii_whitespace());
                if !code || stmt.keep || !matches!(before, Some(b';' | b'{' | b'}')) {
                    out.copy(t, r);
                }
                (stmt, last) = (Stmt::default(), now);
                continue;
            }
            b'{' => {
                let block = if code {
                    let after_head = matches!(
                        last,
                        Last::Clause | Last::Char(b')' | b';' | b'{' | b'}' | b':')
                    );
                    if after_head && stmt.nest == 0 && !stmt.no_block {
                        Block::Code
                    } else {
                        Block::Other
                    }
                } else {
                    let at = base + r.start;
                    while functions.next_if(|f| f.end <= at).is_some() {}
                    if functions.peek().is_some_and(|f| f.name.end <= at) {
                        Block::Code
                    } else if last == Last::Char(b'=') {
                        Block::Init(out.text.len() + 1)
                    } else {
                        Block::Other
                    }
                };
                out.copy(t, r);
                match block {
                    Block::Code => stmt = Stmt::default(),
                    // (An initializer may still be left out.)
                    Block::Init(_) => stmt.keep = false,
                    Block::Other => stmt.keep = true,
                }
                blocks.push(block);
                last = now;
                continue;
            }
            b'}' => {
                // (At file scope a stray one.)
                blocks.pop();
                stmt = Stmt::default();
            }
            _ if is_ident_start(b) => {
                let word = &t[r.clone()];
                now = match word {
                    b"else" | b"do" => Last::Clause,
                    // (`(` after them is no call.)
                    b"asm" | b"__asm" | b"__asm__" | b"volatile" | b"__volatile__" => {
                        Last::Char(b'a')
                    }
                    b"return" | b"sizeof" | b"case" => {
                        stmt.no_block = true;
                        Last::Char(b'r')
                    }
                    _ => Last::Name,
                };
                match word {
                    b"struct" | b"union" | b"enum" => {
                        stmt.keep = true;
                        stmt.no_block |= stmt.nest == 0;
                    }
                    b"typedef" | b"if" | b"for" | b"while" | b"switch" => stmt.keep = true,
                    _ => {}
                }
            }
            _ => {}
        }
        out.copy(t, r);
        last = now;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short(src: &str) -> String {
        let d = crate::dialect::analyze(src.as_bytes(), false, 0);
        let c = compact(src.as_bytes(), Some(&d.functions), 0);
        // Every copied byte comes from where the map says.
        for (k, &b) in c.text.iter().enumerate() {
            assert!(b.is_ascii_whitespace() || src.as_bytes()[c.origin(k)] == b);
        }
        let s = String::from_utf8(c.text).unwrap();
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn what_is_left_out() {
        for (src, want) in [
            ("int a; /* x\n */ int b; // y\nint c;", "int a; int b; int c;"),
            ("#define A 1\n#if B\nint a;\n#endif\n", "#if B int a; #endif"),
            (
                "const u8 t[] = { 1, 2, F(3) }; int n = 3, m = { 0 };",
                "const u8 t[] = {}; int n = 3, m = {};",
            ),
            (
                "const u8 t[] = {\n#if A\n1\n#endif\n};",
                "const u8 t[] = { #if A 1 #endif };",
            ),
            (
                "void f(void) { int x = 1; x = (x + 1) * 2; g(x); return x; }",
                "void f(void) { g(x); }",
            ),
            (
                "void f(void) { if (a) b = 1; else c = 2; do d = 3; while (h()); }",
                "void f(void) { if (a) b = 1; while (h()); }",
            ),
            (
                "void f(void) { switch (a) { case 1: x = 1; break; default: y = a ? b : c; } out: z = 1; }",
                "void f(void) { switch (a) { case 1: ; default: ; } out: ; }",
            ),
            (
                "void f(void) { enum { A, B } e; struct s v = { 1 }; T w = (T) { 1 }; x = 1; }",
                "void f(void) { enum { A, B } e; struct s v = { 1 }; T w = (T) { 1 }; }",
            ),
            (
                "void f(void) { for (i = 0; i < 3; i++) { x = i; } EACH(p) { y = p; h(); } }",
                "void f(void) { for (i = 0; i < 3; i++) { } EACH(p) { h(); } }",
            ),
            (
                "void f(void) { return (T) { g(1) }; }\nstruct s { int a; };",
                "void f(void) { return (T) { g(1) }; } struct s { int a; };",
            ),
            (
                "void f(void) { asm volatile (\"nop\" : \"=r\" (x) : \"r\" (y)); asm(\"\" : \"=r\" (g(1))); }",
                "void f(void) { asm(\"\" : \"=r\" (g(1))); }",
            ),
            (
                "int f(a) int a; { a = 1; }\nTEST(a, b) { x = 1; }",
                "int f(a) int a; { } TEST(a, b) { x = 1; }",
            ),
            (
                "void f(void) { char *s = \"; g(\"; x = '\\'';\n#if A\n x = 1;\n#endif\n}",
                "void f(void) { #if A ; #endif }",
            ),
        ] {
            assert_eq!(short(src), want, "{src}");
        }
    }

    #[test]
    fn hostile_text() {
        for src in [
            "}}}}",
            "{{{{",
            "((((;;{",
            "f() { ( ; } g() { x = 1; }",
            "#",
            "/*",
            "\"",
            "= {",
            "} = { ;",
        ] {
            for end in 0..=src.len() {
                short(&src[..end]);
            }
        }
        // Many statements that are left out: no work twice.
        let long = "void f(void) {\n".to_string() + &"    /* x */ REG = 1;\n".repeat(50_000);
        assert!(short(&long).len() < 100);
        let deep = "void f(void) { ".to_string() + &"{ ( [ = ".repeat(20000);
        compact(deep.as_bytes(), None, 0);
        short(&deep);
    }
}
