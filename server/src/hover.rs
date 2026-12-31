//! Hover preview: a compact code block built from the definition site.
//!
//! The file is read on demand (open documents from memory, other files from
//! disk, streaming, only up to a few lines past the symbol) and never kept;
//! only the rendered snippets of the last `CACHE_SIZE` hovers are cached.

use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;

use crate::symbols::SymKind;
use crate::text::{is_ident_char, is_ident_start};

/// Lines kept before the symbol (enum bodies, `typedef struct {...} T;`).
const BACK_LINES: u32 = 1500;
/// Lines kept after the symbol.
const AHEAD_LINES: u32 = 24;
/// Bytes kept per line and in the whole window.
const MAX_LINE_BYTES: usize = 16 * 1024;
const MAX_WINDOW_BYTES: usize = 2 * 1024 * 1024;
/// Shown lines of the definition and of the doc comment.
pub const MAX_CODE_LINES: usize = 8;
pub const MAX_DOC_LINES: usize = 6;
const MAX_SHOWN_LINE: usize = 160;
pub const CACHE_SIZE: usize = 64;

/// Lines `first..` of a file around a symbol (terminators removed).
#[derive(Debug, Default)]
pub struct Window {
    pub first: u32,
    pub lines: std::collections::VecDeque<Vec<u8>>,
}

impl Window {
    fn get(&self, line: u32) -> Option<&[u8]> {
        let i = line.checked_sub(self.first)? as usize;
        self.lines.get(i).map(|l| &l[..])
    }
    fn last(&self) -> u32 {
        self.first + self.lines.len() as u32 - 1
    }
}

/// Read the window around `line` from a stream (`\n`, `\r\n` and lone `\r`
/// end a line, as in the index).
pub fn window_from_reader(mut r: impl Read, line: u32) -> io::Result<Window> {
    let from = line.saturating_sub(BACK_LINES);
    let to = line.saturating_add(AHEAD_LINES);
    let mut w = Window {
        first: from,
        lines: Default::default(),
    };
    let mut bytes = 0usize;
    let mut cur: Vec<u8> = Vec::new();
    let mut cur_line = 0u32;
    let mut prev_cr = false;
    let mut buf = vec![0u8; 64 * 1024];
    let push = |w: &mut Window, bytes: &mut usize, l: Vec<u8>| {
        *bytes += l.len();
        w.lines.push_back(l);
        while *bytes > MAX_WINDOW_BYTES && w.lines.len() > 1 {
            if let Some(old) = w.lines.pop_front() {
                *bytes -= old.len();
                w.first += 1;
            }
        }
    };
    'read: loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        let mut pos = 0usize;
        if prev_cr {
            prev_cr = false;
            if chunk[0] == b'\n' {
                pos = 1;
            }
        }
        while pos < chunk.len() {
            match memchr::memchr2(b'\n', b'\r', &chunk[pos..]) {
                None => {
                    if cur_line >= from {
                        let room = MAX_LINE_BYTES.saturating_sub(cur.len());
                        cur.extend_from_slice(&chunk[pos..chunk.len().min(pos + room)]);
                    }
                    break;
                }
                Some(p) => {
                    let at = pos + p;
                    if cur_line >= from {
                        let room = MAX_LINE_BYTES.saturating_sub(cur.len());
                        cur.extend_from_slice(&chunk[pos..at.min(pos + room)]);
                        push(&mut w, &mut bytes, std::mem::take(&mut cur));
                    }
                    cur_line += 1;
                    pos = at + 1;
                    if chunk[at] == b'\r' {
                        if pos < chunk.len() {
                            if chunk[pos] == b'\n' {
                                pos += 1;
                            }
                        } else {
                            prev_cr = true;
                        }
                    }
                    if cur_line > to {
                        break 'read;
                    }
                }
            }
        }
    }
    if cur_line >= from && cur_line <= to {
        push(&mut w, &mut bytes, cur);
    }
    if w.lines.is_empty() {
        w.first = cur_line;
    }
    Ok(w)
}

/// Window of a file on disk, streamed (a header may have tens of MB).
pub fn window_from_file(path: &Path, max: u64, line: u32) -> io::Result<Window> {
    let (mut f, _) = crate::scan::open_file(path, max)?;
    let mut mark = Vec::with_capacity(3);
    f.by_ref().take(3).read_to_end(&mut mark)?;
    match &mark[..] {
        [0xFF, 0xFE, ..] | [0xFE, 0xFF, ..] => {
            drop(f);
            let text = crate::scan::read_text(path, max)?;
            Ok(window_from_bytes(&text, line))
        }
        [0xEF, 0xBB, 0xBF] => window_from_reader(f, line),
        _ => window_from_reader(mark.chain(f), line),
    }
}

pub fn window_from_bytes(text: &[u8], line: u32) -> Window {
    window_from_reader(text, line).unwrap_or_default()
}

/// What to show for a resolved symbol.
#[derive(Debug, Clone)]
pub struct Target {
    pub kind: SymKind,
    pub def: bool,
    pub line: u32,
    /// Byte column hint is not known (UTF-16 column): the name is searched
    /// on the line, closest to this UTF-16 column.
    pub col: u32,
    pub name: Vec<u8>,
    pub container: Vec<u8>,
}

/// Snippet: the code block text (doc comment + definition) and an optional
/// one-line note (enum / field container).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snippet {
    pub code: String,
    pub note: Option<String>,
}

/// Copy of the lines with comments and string/char literals blanked
/// (same lengths), for structural scanning.
fn code_view(w: &Window) -> Vec<Vec<u8>> {
    let mut in_block = false;
    let mut out = Vec::with_capacity(w.lines.len());
    for l in &w.lines {
        let mut c = l.clone();
        let mut i = 0;
        while i < c.len() {
            if in_block {
                if c[i] == b'*' && c.get(i + 1) == Some(&b'/') {
                    c[i] = b' ';
                    c[i + 1] = b' ';
                    i += 2;
                    in_block = false;
                } else {
                    c[i] = b' ';
                    i += 1;
                }
                continue;
            }
            match c[i] {
                b'/' if c.get(i + 1) == Some(&b'*') => {
                    in_block = true;
                    c[i] = b' ';
                    c[i + 1] = b' ';
                    i += 2;
                }
                b'/' if c.get(i + 1) == Some(&b'/') => {
                    for b in &mut c[i..] {
                        *b = b' ';
                    }
                    break;
                }
                q @ (b'"' | b'\'') => {
                    let mut j = i + 1;
                    while j < c.len() && c[j] != q {
                        if c[j] == b'\\' {
                            c[j] = b' ';
                            j += 1;
                        }
                        if j < c.len() {
                            c[j] = b' ';
                        }
                        j += 1;
                    }
                    i = j + 1;
                }
                _ => i += 1,
            }
        }
        out.push(c);
    }
    out
}

fn trim(b: &[u8]) -> &[u8] {
    let s = b
        .iter()
        .position(|c| !c.is_ascii_whitespace())
        .unwrap_or(b.len());
    let e = b
        .iter()
        .rposition(|c| !c.is_ascii_whitespace())
        .map_or(s, |e| e + 1);
    &b[s..e.max(s)]
}

/// Byte offset of `name` (as a whole identifier) on `line`, closest to the
/// UTF-16 column `col`.
fn find_name(line: &[u8], name: &[u8], col: u32) -> Option<usize> {
    let guess = crate::text::utf16_col_to_byte(line, col as usize);
    let mut best: Option<usize> = None;
    let mut from = 0;
    while let Some(p) = memchr::memmem::find(&line[from..], name) {
        let at = from + p;
        let end = at + name.len();
        let ok = (at == 0 || !is_ident_char(line[at - 1]))
            && (end >= line.len() || !is_ident_char(line[end]));
        if ok && best.is_none_or(|b| at.abs_diff(guess) < b.abs_diff(guess)) {
            best = Some(at);
        }
        from = at + 1;
    }
    best
}

/// Does a (code view) line end a previous construct, so that the line after
/// it starts a new one?
fn ends_construct(code: &[u8]) -> bool {
    let t = trim(code);
    t.is_empty()
        || t[0] == b'#'
        || matches!(t.last(), Some(b';' | b'{' | b'}' | b',' | b':' | b'\\'))
}

/// First line of the construct whose name is on line `l` at byte `at`:
/// GNU style / AUTOSAR `FUNC(void, CODE)` headers put the name at the start
/// of a line, after the return type line.
fn head_start(w: &Window, code: &[Vec<u8>], l: u32, at: usize) -> u32 {
    let Some(line) = code.get((l - w.first) as usize) else {
        return l;
    };
    let before = &line[..at.min(line.len())];
    if !before
        .iter()
        .all(|c| c.is_ascii_whitespace() || *c == b'*' || *c == b'&')
    {
        return l;
    }
    let mut start = l;
    for _ in 0..2 {
        if start <= w.first {
            break;
        }
        let prev = &code[(start - 1 - w.first) as usize];
        let raw = w.get(start - 1).unwrap_or(b"");
        if ends_construct(prev) || trim(raw).ends_with(b"*/") {
            break;
        }
        start -= 1;
    }
    start
}

/// `///<`, `//!<`, `/**<`, `/*!<`: a comment about what is in front of it.
fn is_trailing_doc(b: &[u8]) -> bool {
    matches!(
        b,
        [b'/', b'/', b'/' | b'!', b'<', ..] | [b'/', b'*', b'*' | b'!', b'<', ..]
    )
}

/// The trailing doc comment of a field, enum constant or macro.
struct TrailingDoc {
    /// Line it starts on.
    line: u32,
    lines: Vec<Vec<u8>>,
}

/// Look for a trailing doc comment behind the symbol that ends at byte `at`
/// of `line`: before the `,` or `;` that ends it, directly after that, or at
/// the start of the next line.
fn trailing_doc(w: &Window, line: u32, at: usize, is_macro: bool) -> Option<TrailingDoc> {
    let mut ended = false;
    let mut depth = 0i32;
    let mut in_block = false;
    let mut from = at;
    for l in line..=w.last().min(line + AHEAD_LINES) {
        let row = w.get(l)?;
        if ended && !in_block && l > line && !is_trailing_doc(trim(row)) {
            return None;
        }
        let mut i = std::mem::take(&mut from).min(row.len());
        while i < row.len() {
            let rest = &row[i..];
            if in_block {
                let Some(p) = memchr::memmem::find(rest, b"*/") else {
                    break;
                };
                in_block = false;
                i += p + 2;
                continue;
            }
            if is_trailing_doc(rest) {
                return Some(TrailingDoc {
                    line: l,
                    lines: trailing_lines(w, l, i),
                });
            }
            match rest {
                [b'/', b'/', ..] => break,
                [b'/', b'*', ..] => {
                    in_block = true;
                    i += 2;
                    continue;
                }
                [q @ (b'"' | b'\''), ..] => {
                    i += 1;
                    while i < row.len() && row[i] != *q {
                        i += if row[i] == b'\\' { 2 } else { 1 };
                    }
                    i += 1;
                    continue;
                }
                _ => {}
            }
            let c = rest[0];
            i += 1;
            if is_macro || c.is_ascii_whitespace() {
                continue;
            }
            match c {
                _ if ended => return None, // the next member
                b'(' | b'[' | b'{' => depth += 1,
                b'}' if depth == 0 => return None,
                b')' | b']' | b'}' => depth -= 1,
                b',' | b';' if depth <= 0 => ended = true,
                _ => {}
            }
        }
        ended |= is_macro && !trim(row).ends_with(b"\\");
    }
    None
}

/// The comment that starts at byte `at` of `line`, with its other lines.
fn trailing_lines(w: &Window, line: u32, at: usize) -> Vec<Vec<u8>> {
    let first = trim(&w.get(line).unwrap_or(b"")[at..]);
    let block = first.starts_with(b"/*");
    let mut out = Vec::new();
    let mut next = Some(first);
    let mut l = line;
    while let Some(row) = next {
        let end = match memchr::memmem::find(row, b"*/") {
            Some(p) if block => Some(p + 2),
            _ => None,
        };
        out.push(row[..end.unwrap_or(row.len())].to_vec());
        l += 1;
        next = w
            .get(l)
            .map(trim)
            .filter(|r| end.is_none() && (block || is_trailing_doc(r)));
    }
    if out.len() > MAX_DOC_LINES {
        out.truncate(MAX_DOC_LINES - 1);
        out.push(if block {
            b"... */".to_vec()
        } else {
            b"...".to_vec()
        });
    }
    out
}

/// Doc comment directly above line `start` (block or `//` lines).
fn doc_comment(w: &Window, start: u32) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    if start <= w.first {
        return out;
    }
    let p = start - 1;
    let Some(last) = w.get(p) else { return out };
    let t = trim(last);
    if t.ends_with(b"*/") {
        let mut q = p;
        loop {
            let l = w.get(q).unwrap_or(b"");
            if memchr::memmem::find(l, b"/*").is_some() {
                if !trim(l).starts_with(b"/*") || is_trailing_doc(trim(l)) {
                    return Vec::new(); // belongs to the code before it
                }
                break;
            }
            if q == w.first || p - q > 40 {
                return Vec::new();
            }
            q -= 1;
        }
        for k in q..=p {
            out.push(w.get(k).unwrap_or(b"").to_vec());
        }
        if out.len() > MAX_DOC_LINES {
            let close = out.pop().unwrap_or_default();
            out.truncate(MAX_DOC_LINES - 1);
            out.push(close);
        }
    } else if t.starts_with(b"//") && !is_trailing_doc(t) {
        let above = |q: u32| {
            let l = trim(w.get(q).unwrap_or(b""));
            l.starts_with(b"//") && !is_trailing_doc(l)
        };
        let mut q = p;
        while q > w.first && p - q < 40 && above(q - 1) {
            q -= 1;
        }
        for k in q..=p {
            out.push(w.get(k).unwrap_or(b"").to_vec());
        }
        out.truncate(MAX_DOC_LINES);
    }
    out
}

/// Line and byte of the `{` that opens the block containing (`line`, `at`).
fn enclosing_open_brace(
    code: &[Vec<u8>],
    first: u32,
    line: u32,
    at: usize,
) -> Option<(u32, usize)> {
    let mut depth = 0i32;
    let mut l = line;
    let mut end = at;
    loop {
        let row = &code[(l - first) as usize];
        for i in (0..end.min(row.len())).rev() {
            match row[i] {
                b'}' => depth += 1,
                b'{' => {
                    if depth == 0 {
                        return Some((l, i));
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
        if l == first {
            return None;
        }
        l -= 1;
        end = usize::MAX;
    }
}

/// Parse a simple integer constant: `12`, `0x1Fu`, `-3`, `(4UL)`, `0b101`.
fn parse_int(e: &[u8]) -> Option<i128> {
    let mut e = trim(e);
    while e.len() >= 2 && e[0] == b'(' && e[e.len() - 1] == b')' {
        e = trim(&e[1..e.len() - 1]);
    }
    let (neg, e) = match e.first() {
        Some(b'-') => (true, trim(&e[1..])),
        Some(b'+') => (false, trim(&e[1..])),
        _ => (false, e),
    };
    let mut d = e;
    while let Some(&c) = d.last() {
        if matches!(c, b'u' | b'U' | b'l' | b'L') {
            d = &d[..d.len() - 1];
        } else {
            break;
        }
    }
    if d.is_empty() {
        return None;
    }
    let s = std::str::from_utf8(d).ok()?;
    let v = if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        i128::from_str_radix(h, 16).ok()?
    } else if let Some(b) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) {
        i128::from_str_radix(b, 2).ok()?
    } else if s.len() > 1 && s.starts_with('0') {
        i128::from_str_radix(&s[1..], 8).ok()?
    } else {
        s.parse::<i128>().ok()?
    };
    if neg {
        v.checked_neg()
    } else {
        Some(v)
    }
}

fn is_ident(b: &[u8]) -> bool {
    !b.is_empty() && is_ident_start(b[0]) && b.iter().all(|&c| is_ident_char(c))
}

/// `NAME = value` for an enum constant: the explicit value as written, or
/// the value computed from a simple sequence of literals.
fn enum_value(w: &Window, code: &[Vec<u8>], line: u32, at: usize, name: &[u8]) -> Option<String> {
    let (bl, bc) = enclosing_open_brace(code, w.first, line, at)?;
    // Text of the enum body up to the end of our enumerator, preprocessor
    // lines removed (they make the sequence unknown).
    let mut text: Vec<u8> = Vec::new();
    let mut unsure_from: Option<usize> = None;
    let mut l = bl;
    loop {
        let row = &code[(l - w.first) as usize];
        let part: &[u8] = if l == bl { &row[bc + 1..] } else { &row[..] };
        if trim(part).starts_with(b"#") {
            unsure_from.get_or_insert(text.len());
        } else {
            text.extend_from_slice(part);
            text.push(b' ');
        }
        if l >= line || l >= w.last() {
            break;
        }
        l += 1;
    }
    // Cut after our enumerator.
    let mut depth = 0i32;
    let mut items: Vec<(usize, &[u8])> = Vec::new();
    let mut s = 0;
    for (i, &c) in text.iter().enumerate() {
        match c {
            b'(' => depth += 1,
            b')' => depth -= 1,
            b',' | b'}' if depth == 0 => {
                items.push((s, &text[s..i]));
                s = i + 1;
                if c == b'}' {
                    break;
                }
            }
            _ => {}
        }
    }
    if s < text.len() {
        items.push((s, &text[s..]));
    }
    let mut known: Vec<(&[u8], Option<i128>)> = Vec::new();
    let mut prev: Option<i128> = None;
    for (start, it) in items {
        let it = trim(it);
        if it.is_empty() {
            continue;
        }
        let (n, expr) = match memchr::memchr(b'=', it) {
            Some(p) => (trim(&it[..p]), Some(trim(&it[p + 1..]))),
            None => (it, None),
        };
        let unsure = unsure_from.is_some_and(|u| start >= u);
        let val = match expr {
            Some(e) => parse_int(e).or_else(|| {
                if is_ident(e) {
                    known.iter().rev().find(|k| k.0 == e).and_then(|k| k.1)
                } else {
                    None
                }
            }),
            None if unsure => None,
            None if known.is_empty() => Some(0),
            None => prev.and_then(|p| p.checked_add(1)),
        };
        prev = val;
        known.push((n, val));
        if n == name {
            let ns = crate::text::lossy(name);
            return Some(match (expr, val) {
                (Some(e), Some(v)) if parse_int(e).is_none() => {
                    format!("{ns} = {} /* = {v} */", crate::text::lossy(e))
                }
                (Some(e), _) => format!("{ns} = {}", crate::text::lossy(e)),
                (None, Some(v)) => format!("{ns} = {v}"),
                (None, None) => ns,
            });
        }
    }
    None
}

/// Lines `a..=b` of the window, dedented and shortened, as text.
fn render_lines(lines: &[Vec<u8>]) -> Vec<String> {
    let strs: Vec<String> = lines
        .iter()
        .map(|l| crate::text::lossy(l).replace('\t', "    "))
        .collect();
    let indent = strs
        .iter()
        .filter(|s| !s.trim().is_empty() && s.trim() != "…")
        .map(|s| s.len() - s.trim_start().len())
        .min()
        .unwrap_or(0);
    strs.into_iter()
        .map(|s| {
            let s =
                if s.len() >= indent && s.is_char_boundary(indent) && s[..indent].trim().is_empty()
                {
                    s[indent..].trim_end().to_string()
                } else {
                    s.trim().to_string()
                };
            if s.chars().count() > MAX_SHOWN_LINE {
                let mut t: String = s.chars().take(MAX_SHOWN_LINE).collect();
                t.push_str(" …");
                t
            } else {
                s
            }
        })
        .collect()
}

/// Build the snippet for `t` from the lines around it.
pub fn snippet(w: &Window, t: &Target) -> Option<Snippet> {
    let raw = w.get(t.line)?;
    let at = find_name(raw, &t.name, t.col).unwrap_or(0);
    let code = code_view(w);
    let rel = |l: u32| (l - w.first) as usize;
    let last = w.last();
    let note = match t.kind {
        SymKind::EnumConst if !t.container.is_empty() => {
            Some(format!("enum {}", crate::text::lossy(&t.container)))
        }
        SymKind::Field if !t.container.is_empty() => {
            Some(format!("field of {}", crate::text::lossy(&t.container)))
        }
        SymKind::MacroDecl if !t.container.is_empty() => {
            Some(format!("declared by {}", crate::text::lossy(&t.container)))
        }
        _ => None,
    };
    let mut body: Vec<Vec<u8>> = Vec::new();
    let start;
    match t.kind {
        SymKind::Macro | SymKind::MacroFn => {
            start = t.line;
            let mut l = t.line;
            loop {
                let r = w.get(l).unwrap_or(b"");
                body.push(r.to_vec());
                let cont = trim(r).ends_with(b"\\");
                if !cont || l >= last {
                    break;
                }
                if body.len() >= MAX_CODE_LINES {
                    body.push(b"    ...".to_vec());
                    break;
                }
                l += 1;
            }
        }
        SymKind::EnumConst => {
            start = t.line;
            let v = enum_value(w, &code, t.line, at, &t.name)
                .unwrap_or_else(|| crate::text::lossy(trim(raw)));
            body.push(v.into_bytes());
        }
        SymKind::Typedef if trim(&code[rel(t.line)]).starts_with(b"}") => {
            // `typedef struct { ... } Name;`: from the head of the body.
            let close = code[rel(t.line)]
                .iter()
                .position(|&c| c == b'}')
                .unwrap_or(0);
            let Some((bl, _)) = enclosing_open_brace(&code, w.first, t.line, close) else {
                return Some(Snippet {
                    code: render_lines(&[raw.to_vec()]).join("\n"),
                    note,
                });
            };
            let mut s = bl;
            if trim(&code[rel(bl)]).starts_with(b"{") && s > w.first {
                s -= 1;
            }
            start = s;
            let all: Vec<Vec<u8>> = (s..=t.line)
                .map(|l| w.get(l).unwrap_or(b"").to_vec())
                .collect();
            if all.len() > MAX_CODE_LINES {
                body.extend_from_slice(&all[..MAX_CODE_LINES - 2]);
                body.push(b"    ...".to_vec());
                body.push(all[all.len() - 1].clone());
            } else {
                body = all;
            }
        }
        _ => {
            start = head_start(w, &code, t.line, at);
            let tag = matches!(
                t.kind,
                SymKind::Struct | SymKind::Union | SymKind::Enum | SymKind::Class
            ) && t.def;
            let mut paren = 0i32;
            let mut brace = 0i32;
            let mut l = start;
            'lines: loop {
                let row = &code[rel(l)];
                let from = if l == t.line { at } else { 0 };
                let mut cut: Option<usize> = None;
                let mut done = false;
                for (i, &c) in row.iter().enumerate().skip(from) {
                    match c {
                        b'(' => paren += 1,
                        b')' => paren -= 1,
                        b'{' if paren <= 0 => {
                            if tag || t.kind == SymKind::Variable || brace > 0 {
                                brace += 1;
                            } else {
                                // Function (or macro-declared) body: stop.
                                cut = Some(i);
                                done = true;
                                break;
                            }
                        }
                        b'}' if paren <= 0 => {
                            brace -= 1;
                            if brace <= 0 && tag {
                                done = true;
                            }
                        }
                        b';' if paren <= 0 && brace <= 0 => {
                            done = true;
                            break;
                        }
                        _ => {}
                    }
                }
                let raw_l = w.get(l).unwrap_or(b"");
                match cut {
                    Some(c) => {
                        let part = &raw_l[..c.min(raw_l.len())];
                        if !trim(part).is_empty() {
                            body.push(part.to_vec());
                        }
                    }
                    None => body.push(raw_l.to_vec()),
                }
                if done || l >= last {
                    break 'lines;
                }
                if body.len() >= MAX_CODE_LINES {
                    body.push(b"    ...".to_vec());
                    break 'lines;
                }
                l += 1;
            }
        }
    }
    let mut lines = doc_comment(w, start);
    if let (SymKind::EnumConst, Some(d)) = (t.kind, lines.first()) {
        // The value was put together without its indentation.
        let n = d.len() - d.trim_ascii_start().len();
        for b in &mut body {
            b.splice(0..0, d[..n].iter().copied());
        }
    }
    let is_macro = matches!(t.kind, SymKind::Macro | SymKind::MacroFn);
    if is_macro || matches!(t.kind, SymKind::Field | SymKind::EnumConst) {
        if let Some(doc) = trailing_doc(w, t.line, at + t.name.len(), is_macro) {
            let mut more = doc.lines.into_iter();
            let shown = start + body.len() as u32;
            if t.kind == SymKind::EnumConst {
                // `NAME = value ///< text`
                if let (Some(v), Some(d)) = (body.last_mut(), more.next()) {
                    v.push(b' ');
                    v.extend_from_slice(&d);
                }
            } else if doc.line < shown {
                more.next(); // part of the code shown
            }
            let indent = body.first().map_or(0, |b| {
                b.iter().take_while(|c| c.is_ascii_whitespace()).count()
            });
            body.extend(more.map(|d| [&b" ".repeat(indent + 4)[..], &d[..]].concat()));
        }
    }
    lines.extend(body);
    let text = render_lines(&lines).join("\n");
    Some(Snippet {
        code: text.trim_end().to_string(),
        note,
    })
}

/// Markdown for a hover: code block, then a line with the note, the
/// location and the number of other matches.
pub fn render(s: &Snippet, lang: &str, location: &str, more: usize) -> String {
    let mut fence = String::from("```");
    while s.code.contains(&fence) {
        fence.push('`');
    }
    let mut out = format!("{fence}{lang}\n{}\n{fence}\n", s.code);
    let mut tail: Vec<String> = Vec::new();
    if let Some(n) = &s.note {
        tail.push(n.replace('`', "'"));
    }
    if !location.is_empty() {
        tail.push(format!("`{}`", location.replace('`', "'")));
    }
    if more > 0 {
        tail.push(format!("+{more} more"));
    }
    if !tail.is_empty() {
        out.push_str(&tail.join(" · "));
        out.push('\n');
    }
    out
}

/// Small LRU of rendered snippets: key = (file, line, column, kind) and a
/// stamp of the file state (mtime/size, or document version).
#[derive(Default)]
pub struct Cache {
    entries: Vec<(String, u64, u64, Arc<Snippet>)>,
    tick: u64,
}

impl Cache {
    pub fn get(&mut self, key: &str, stamp: u64) -> Option<Arc<Snippet>> {
        self.tick += 1;
        let tick = self.tick;
        let e = self
            .entries
            .iter_mut()
            .find(|e| e.0 == key && e.1 == stamp)?;
        e.2 = tick;
        Some(e.3.clone())
    }

    pub fn put(&mut self, key: String, stamp: u64, s: Arc<Snippet>) {
        self.tick += 1;
        self.entries.retain(|e| e.0 != key);
        if self.entries.len() >= CACHE_SIZE {
            if let Some(i) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.2)
                .map(|(i, _)| i)
            {
                self.entries.swap_remove(i);
            }
        }
        self.entries.push((key, stamp, self.tick, s));
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snip(src: &str, line: u32, name: &str, kind: SymKind, container: &str) -> Snippet {
        let w = window_from_bytes(src.as_bytes(), line);
        let col = src.lines().nth(line as usize).unwrap().find(name).unwrap() as u32;
        snippet(
            &w,
            &Target {
                kind,
                def: true,
                line,
                col,
                name: name.as_bytes().to_vec(),
                container: container.as_bytes().to_vec(),
            },
        )
        .unwrap()
    }

    #[test]
    fn trailing_doc_comments() {
        let src = "\
typedef enum e_err
{
    ERR_NONE = 0,                  ///< Everything is fine
    ERR_ASSERT,                    /**< A check
                                    *   failed */
    ERR_BUSY = 5 /*!< Still working */, ERR_LAST, ///< One line
    ERR_MULTI = ERR_BUSY + 1,      //!< First
                                   //!< second
    ERR_NEXT,
    ///< On the next line
    ERR_NO_DOC,
    /** Above */
    ERR_ABOVE,                     // plain
    ERR_END                        ///< The end
} err_t; ///< not of ERR_END
struct s
{
    int first;                     ///< Number one
    int number_two;
    unsigned long flags : 3;       /*!< Three
                                        bits */
    int arr[4], other;             /**< Of both */
    char *text;                    /* \"///<\" */
};
#define LIMIT (3u)                 ///< Upper limit
#define WIDE(a, b)  \\
    ((a) << \\
     (b))                          /**< Shifts
                                        a */
#define PLAIN 1
#define AFTER 2
";
        let line = |name: &str| {
            let has = |l: &str| {
                l.split(|c: char| !c.is_alphanumeric() && c != '_')
                    .any(|w| w == name)
            };
            src.lines().position(has).unwrap() as u32
        };
        let show = |name: &str, kind| snip(src, line(name), name, kind, "").code;
        use SymKind::*;
        for (name, kind, want) in [
            ("ERR_NONE", EnumConst, "ERR_NONE = 0 ///< Everything is fine"),
            ("ERR_ASSERT", EnumConst, "ERR_ASSERT = 1 /**< A check\n    *   failed */"),
            ("ERR_LAST", EnumConst, "ERR_LAST = 6 ///< One line"),
            ("ERR_MULTI", EnumConst, "ERR_MULTI = ERR_BUSY + 1 //!< First\n    //!< second"),
            ("ERR_NEXT", EnumConst, "ERR_NEXT ///< On the next line"),
            ("ERR_NO_DOC", EnumConst, "ERR_NO_DOC"),
            ("ERR_ABOVE", EnumConst, "/** Above */\nERR_ABOVE"),
            ("ERR_END", EnumConst, "ERR_END ///< The end"),
            ("first", Field, "int first;                     ///< Number one"),
            ("number_two", Field, "int number_two;"),
            ("flags", Field, "unsigned long flags : 3;       /*!< Three\n    bits */"),
            ("other", Field, "int arr[4], other;             /**< Of both */"),
            ("LIMIT", Macro, "#define LIMIT (3u)                 ///< Upper limit"),
            (
                "WIDE",
                MacroFn,
                "#define WIDE(a, b)  \\\n    ((a) << \\\n     (b))                          /**< Shifts\n    a */",
            ),
            ("PLAIN", Macro, "#define PLAIN 1"),
        ] {
            assert_eq!(show(name, kind), want, "{name}");
        }
        let busy = snip(src, line("ERR_BUSY"), "ERR_BUSY", EnumConst, "").code;
        assert_eq!(busy, "ERR_BUSY = 5 /*!< Still working */");
        // Long comments are cut.
        let long = format!("#define A 1 /**< 1\n{} */\n", "x\n".repeat(30));
        let code = snip(&long, 0, "A", Macro, "").code;
        assert_eq!(code.lines().count(), 6, "{code}");
        assert!(code.ends_with("... */"), "{code}");
    }

    #[test]
    fn windows_split_all_line_endings() {
        let w = window_from_bytes(b"a\r\nb\rc\nd", 2);
        assert_eq!(w.first, 0);
        let v: Vec<&[u8]> = w.lines.iter().map(|l| &l[..]).collect();
        assert_eq!(v, vec![&b"a"[..], b"b", b"c", b"d"]);
        // CR LF split across read() calls.
        struct Two<'a>(Vec<&'a [u8]>);
        impl Read for Two<'_> {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                if self.0.is_empty() {
                    return Ok(0);
                }
                let c = self.0.remove(0);
                b[..c.len()].copy_from_slice(c);
                Ok(c.len())
            }
        }
        let w = window_from_reader(Two(vec![b"x\r", b"\ny\n"]), 0).unwrap();
        assert_eq!(w.lines.len(), 3);
        assert_eq!(w.get(1), Some(&b"y"[..]));
        // Far lines are not kept; reading stops after the window.
        let big: String = (0..5000).map(|i| format!("l{i}\n")).collect();
        let w = window_from_bytes(big.as_bytes(), 4000);
        assert_eq!(w.first, 2500);
        assert_eq!(w.get(4000), Some(&b"l4000"[..]));
        assert_eq!(w.last(), 4024);
    }

    #[test]
    fn function_with_doc_comment() {
        let src = "int x;\n/**\n * Initialise a channel.\n * @param ch channel\n */\nstatic Std_ReturnType\nCan_Init(uint8 ch,\n         uint8 mode)\n{\n    return 0;\n}\n";
        let s = snip(src, 6, "Can_Init", SymKind::Function, "");
        assert_eq!(
            s.code,
            "/**\n * Initialise a channel.\n * @param ch channel\n */\nstatic Std_ReturnType\nCan_Init(uint8 ch,\n         uint8 mode)"
        );
        // Same-line brace, // comments, prototype.
        let src = "// one\n// two\nvoid f(void) { g(); }\nvoid p(int a);\n";
        assert_eq!(
            snip(src, 2, "f", SymKind::Function, "").code,
            "// one\n// two\nvoid f(void)"
        );
        assert_eq!(
            snip(src, 3, "p", SymKind::Function, "").code,
            "void p(int a);"
        );
        // A trailing comment of other code is not a doc comment.
        let src = "int a; /* x */\nint b;\n";
        assert_eq!(snip(src, 1, "b", SymKind::Variable, "").code, "int b;");
    }

    #[test]
    fn long_doc_comments_are_shortened() {
        let mut src = String::from("/*\n");
        for i in 0..10 {
            src.push_str(&format!(" * line {i}\n"));
        }
        src.push_str(" */\nint v;\n");
        let s = snip(&src, 12, "v", SymKind::Variable, "");
        assert_eq!(s.code.lines().count(), MAX_DOC_LINES + 1);
        assert!(s.code.ends_with("*/\nint v;"), "{}", s.code);
    }

    #[test]
    fn multi_line_macros() {
        let src = "/* Max of two. */\n#define MAX(a, b) \\\n    ((a) > (b) \\\n     ? (a) : (b))\nint after;\n";
        let s = snip(src, 1, "MAX", SymKind::MacroFn, "");
        assert_eq!(
            s.code,
            "/* Max of two. */\n#define MAX(a, b) \\\n    ((a) > (b) \\\n     ? (a) : (b))"
        );
        let mut long = String::from("#define LONG \\\n");
        for _ in 0..20 {
            long.push_str("  x \\\n");
        }
        long.push_str("  y\n");
        let s = snip(&long, 0, "LONG", SymKind::Macro, "");
        assert_eq!(s.code.lines().count(), MAX_CODE_LINES + 1);
    }

    #[test]
    fn enum_values() {
        let src = "typedef enum\n{\n    C_RED,          /* 0 */\n    C_GREEN = 5u,\n    C_BLUE,\n    C_ALIAS = C_GREEN,\n    C_NEXT,\n    C_MASK = (1 << 3),\n    C_AFTER\n#if X\n    , C_COND\n#endif\n} Color;\n";
        let e = |l: u32, n: &str| snip(src, l, n, SymKind::EnumConst, "Color");
        assert_eq!(e(2, "C_RED").code, "C_RED = 0");
        assert_eq!(e(2, "C_RED").note.as_deref(), Some("enum Color"));
        assert_eq!(e(3, "C_GREEN").code, "C_GREEN = 5u");
        assert_eq!(e(4, "C_BLUE").code, "C_BLUE = 6");
        assert_eq!(e(5, "C_ALIAS").code, "C_ALIAS = C_GREEN /* = 5 */");
        assert_eq!(e(6, "C_NEXT").code, "C_NEXT = 6");
        assert_eq!(e(7, "C_MASK").code, "C_MASK = (1 << 3)");
        assert_eq!(e(8, "C_AFTER").code, "C_AFTER");
        assert_eq!(e(10, "C_COND").code, "C_COND");
        let one = "enum E { A = -2, B, C = 0x10, D };";
        assert_eq!(snip(one, 0, "B", SymKind::EnumConst, "E").code, "B = -1");
        assert_eq!(snip(one, 0, "D", SymKind::EnumConst, "E").code, "D = 17");
    }

    #[test]
    fn fields_and_types() {
        let src = "struct st_r\n{\n    union\n    {\n        struct\n        {\n            uint32 BRP:10;  /* prescaler */\n            uint32 :6;\n        } BIT;\n    } CFG;\n};\n";
        let s = snip(src, 6, "BRP", SymKind::Field, "st_r::CFG::BIT");
        assert_eq!(s.code, "uint32 BRP:10;  /* prescaler */");
        assert_eq!(s.note.as_deref(), Some("field of st_r::CFG::BIT"));
        let s = snip(src, 0, "st_r", SymKind::Struct, "");
        assert_eq!(s.code.lines().count(), MAX_CODE_LINES + 1);
        assert!(
            s.code.starts_with("struct st_r\n{\n    union"),
            "{}",
            s.code
        );
        let td = "typedef struct Tag\n{\n    int a;\n    int b;\n} Tag_t;\n";
        assert_eq!(
            snip(td, 4, "Tag_t", SymKind::Typedef, "").code,
            "typedef struct Tag\n{\n    int a;\n    int b;\n} Tag_t;"
        );
        let mut big = String::from("typedef struct {\n");
        for i in 0..30 {
            big.push_str(&format!("    int f{i};\n"));
        }
        big.push_str("} Big_t;\n");
        let s = snip(&big, 31, "Big_t", SymKind::Typedef, "");
        assert_eq!(s.code.lines().count(), MAX_CODE_LINES);
        assert!(s.code.starts_with("typedef struct {") && s.code.ends_with("} Big_t;"));
        let var = "static const uint8 table[3] =\n{\n    1, 2, 3\n};\nint z;\n";
        assert_eq!(
            snip(var, 0, "table", SymKind::Variable, "").code,
            "static const uint8 table[3] =\n{\n    1, 2, 3\n};"
        );
    }

    #[test]
    fn non_utf8_and_crlf() {
        let mut src = b"/* \x93\xfa\x96\x7b */\r\nint sjis_var = 1;\r\n".to_vec();
        let w = window_from_bytes(&src, 1);
        let t = Target {
            kind: SymKind::Variable,
            def: true,
            line: 1,
            col: 4,
            name: b"sjis_var".to_vec(),
            container: Vec::new(),
        };
        let s = snippet(&w, &t).unwrap();
        assert!(s.code.ends_with("int sjis_var = 1;"), "{:?}", s.code);
        assert!(!s.code.contains('\r'));
        src.extend_from_slice(b"\xff\xfe broken\r\n");
        assert!(snippet(&window_from_bytes(&src, 1), &t).is_some());
    }

    #[test]
    fn render_and_cache() {
        let s = Snippet {
            code: "int a; /* ``` */".into(),
            note: Some("field of X".into()),
        };
        let md = render(&s, "c", "a/b.c:3", 2);
        assert!(md.starts_with("````c\n"), "{md}");
        assert!(md.ends_with("field of X · `a/b.c:3` · +2 more\n"), "{md}");
        let mut c = Cache::default();
        for i in 0..(CACHE_SIZE + 10) {
            c.put(format!("k{i}"), 1, Arc::new(s.clone()));
        }
        assert_eq!(c.len(), CACHE_SIZE);
        assert!(c.get("k0", 1).is_none());
        assert!(c.get("k70", 1).is_some());
        assert!(c.get("k70", 2).is_none(), "stale stamp");
    }
}
