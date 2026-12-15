//! Byte-oriented text helpers: line index, LSP (UTF-16) positions, identifiers.
//!
//! Files are handled as raw bytes and never assumed to be UTF-8. Column
//! numbers sent to the client are UTF-16 code units of the *lossy* UTF-8
//! decoding of the line, which is exactly what VS Code shows for a file it
//! opened as UTF-8 (each invalid byte sequence becomes one U+FFFD).
//! Line terminators are `\n`, `\r\n` and a lone `\r`, as in the LSP spec.

/// Byte offsets of line starts.
#[derive(Debug, Clone)]
pub struct LineIndex {
    starts: Vec<u32>,
}

impl LineIndex {
    pub fn new(text: &[u8]) -> Self {
        let mut starts = Vec::with_capacity(text.len() / 32 + 1);
        starts.push(0u32);
        let mut i = 0usize;
        let n = text.len();
        while i < n {
            // Fast skip to the next CR or LF.
            match memchr::memchr2(b'\n', b'\r', &text[i..]) {
                None => break,
                Some(p) => {
                    let at = i + p;
                    let next = if text[at] == b'\r' && at + 1 < n && text[at + 1] == b'\n' {
                        at + 2
                    } else {
                        at + 1
                    };
                    starts.push(clamp_u32(next));
                    i = next;
                }
            }
        }
        LineIndex { starts }
    }

    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    /// Line number (0-based) that contains `offset`.
    pub fn line_of(&self, offset: usize) -> usize {
        let off = clamp_u32(offset);
        match self.starts.binary_search(&off) {
            Ok(l) => l,
            Err(l) => l.saturating_sub(1),
        }
    }

    pub fn line_start(&self, line: usize) -> usize {
        self.starts.get(line).copied().unwrap_or(0) as usize
    }

    /// End of the line content (excluding the terminator).
    pub fn line_end(&self, text: &[u8], line: usize) -> usize {
        let end = match self.starts.get(line + 1) {
            Some(&s) => s as usize,
            None => return text.len(),
        };
        let mut e = end.min(text.len());
        if e > 0 && text[e - 1] == b'\n' {
            e -= 1;
        }
        if e > 0 && text[e - 1] == b'\r' {
            e -= 1;
        }
        e.max(self.line_start(line))
    }

    /// (line, UTF-16 column) of a byte offset.
    pub fn position(&self, text: &[u8], offset: usize) -> (u32, u32) {
        let offset = offset.min(text.len());
        let line = self.line_of(offset);
        let start = self.line_start(line).min(offset);
        (clamp_u32(line), clamp_u32(utf16_len(&text[start..offset])))
    }

    /// Byte offset for an LSP (line, UTF-16 column) position. Clamped to the
    /// line; a column in the middle of a character snaps to its start.
    pub fn offset(&self, text: &[u8], line: u32, col: u32) -> usize {
        let line = line as usize;
        if line >= self.starts.len() {
            return text.len();
        }
        let start = self.line_start(line).min(text.len());
        let end = self.line_end(text, line);
        start + utf16_col_to_byte(&text[start..end], col as usize)
    }
}

pub fn clamp_u32(v: usize) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// Number of UTF-16 code units of the lossy decoding of `bytes`.
pub fn utf16_len(bytes: &[u8]) -> usize {
    if bytes.is_ascii() {
        return bytes.len();
    }
    let mut n = 0usize;
    for chunk in bytes.utf8_chunks() {
        n += chunk.valid().chars().map(char::len_utf16).sum::<usize>();
        if !chunk.invalid().is_empty() {
            n += 1; // one U+FFFD per maximal invalid subpart
        }
    }
    n
}

/// Byte length of the prefix of `line` that spans `col` UTF-16 units.
fn utf16_col_to_byte(line: &[u8], col: usize) -> usize {
    if line.is_ascii() {
        return col.min(line.len());
    }
    let mut units = 0usize;
    let mut pos = 0usize;
    for chunk in line.utf8_chunks() {
        for ch in chunk.valid().chars() {
            let u = ch.len_utf16();
            if units + u > col {
                return pos;
            }
            units += u;
            pos += ch.len_utf8();
        }
        let inv = chunk.invalid().len();
        if inv > 0 {
            if units + 1 > col {
                return pos;
            }
            units += 1;
            pos += inv;
        }
    }
    pos
}

#[inline]
pub fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[inline]
pub fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Identifier byte range touching `offset` (cursor may be right after it).
pub fn word_at(text: &[u8], offset: usize) -> Option<std::ops::Range<usize>> {
    let offset = offset.min(text.len());
    let mut start = offset;
    while start > 0 && is_ident_char(text[start - 1]) {
        start -= 1;
    }
    let mut end = offset;
    while end < text.len() && is_ident_char(text[end]) {
        end += 1;
    }
    if start == end || !is_ident_start(text[start]) {
        return None;
    }
    Some(start..end)
}

/// Lossy display string for bytes.
pub fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_index_handles_all_terminators() {
        let t = b"a\r\nbb\ncc\rd";
        let li = LineIndex::new(t);
        assert_eq!(li.line_count(), 4);
        assert_eq!(li.position(t, 0), (0, 0));
        assert_eq!(li.position(t, 3), (1, 0));
        assert_eq!(li.position(t, 4), (1, 1));
        assert_eq!(li.position(t, 6), (2, 0));
        assert_eq!(li.position(t, 9), (3, 0));
        assert_eq!(li.line_end(t, 0), 1);
        assert_eq!(li.line_end(t, 2), 8);
        assert_eq!(li.offset(t, 1, 1), 4);
        assert_eq!(li.offset(t, 1, 99), 5);
        assert_eq!(li.offset(t, 99, 0), t.len());
    }

    #[test]
    fn utf16_columns_outside_bmp() {
        // "😀" is 4 bytes UTF-8 and 2 UTF-16 units; "é" is 2 bytes / 1 unit.
        let t = "/*😀é*/ int x;".as_bytes();
        let li = LineIndex::new(t);
        let x = t.iter().position(|&b| b == b'x').unwrap();
        assert_eq!(li.position(t, x), (0, 12));
        assert_eq!(li.offset(t, 0, 12), x);
        // Column inside the surrogate pair snaps to the character start.
        assert_eq!(li.offset(t, 0, 3), 2);
    }

    #[test]
    fn utf16_columns_invalid_utf8() {
        // Shift-JIS bytes for "日本" (0x93 0xFA 0x96 0x7B) are invalid UTF-8.
        let mut t = b"// ".to_vec();
        t.extend_from_slice(&[0x93, 0xFA, 0x96, 0x7B]);
        t.extend_from_slice(b" x");
        let li = LineIndex::new(&t);
        let x = t.len() - 1;
        let expected = String::from_utf8_lossy(&t[..x]).encode_utf16().count() as u32;
        assert_eq!(li.position(&t, x), (0, expected));
        assert_eq!(li.offset(&t, 0, expected), x);
    }

    #[test]
    fn word_at_works() {
        let t = b"a = foo_1(b);";
        assert_eq!(word_at(t, 4), Some(4..9));
        assert_eq!(word_at(t, 9), Some(4..9));
        assert_eq!(word_at(t, 2), None);
        assert_eq!(word_at(b"123", 1), None);
    }
}
