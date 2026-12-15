//! `file://` URI <-> filesystem path conversion, Windows aware.
//!
//! Implemented by hand (instead of pulling the `url` crate) so that the
//! Windows rules can be unit tested on any platform: drive letters
//! (`file:///c%3A/x` <-> `c:\x`), UNC paths (`file://server/share` <->
//! `\\server\share`) and percent encoding.

use std::path::{Path, PathBuf};

#[cfg(windows)]
const WINDOWS: bool = true;
#[cfg(not(windows))]
const WINDOWS: bool = false;

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    uri_to_path_str(uri, WINDOWS).map(PathBuf::from)
}

pub fn path_to_uri(path: &Path) -> String {
    path_str_to_uri(&path.to_string_lossy(), WINDOWS)
}

/// Normalized key used to compare paths (case-insensitive on Windows).
pub fn path_key(path: &Path) -> String {
    key_of(&path.to_string_lossy(), WINDOWS)
}

pub fn key_of(p: &str, windows: bool) -> String {
    if windows {
        let s = strip_verbatim(p).replace('/', "\\");
        s.to_lowercase()
    } else {
        p.to_string()
    }
}

/// Remove a `\\?\` prefix (as produced by `canonicalize` on Windows).
pub fn strip_verbatim(p: &str) -> String {
    if let Some(rest) = p.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = p.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        p.to_string()
    }
}

pub fn uri_to_path_str(uri: &str, windows: bool) -> Option<String> {
    let rest = uri.strip_prefix("file://").or_else(|| {
        // Scheme is case-insensitive.
        if uri.len() > 7 && uri[..7].eq_ignore_ascii_case("file://") {
            Some(&uri[7..])
        } else {
            None
        }
    })?;
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let path = percent_decode(path)?;
    let authority = percent_decode(authority)?;
    if windows {
        let p = path.replace('/', "\\");
        if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
            return Some(format!(r"\\{authority}{p}"));
        }
        let b = p.as_bytes();
        // "\c:\x" -> "c:\x"
        if b.len() >= 3 && b[0] == b'\\' && b[1].is_ascii_alphabetic() && b[2] == b':' {
            let mut s = p[1..].to_string();
            if s.len() == 2 {
                s.push('\\');
            }
            return Some(s);
        }
        Some(p)
    } else {
        if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
            return None;
        }
        Some(path)
    }
}

pub fn path_str_to_uri(path: &str, windows: bool) -> String {
    let mut out = String::from("file://");
    if windows {
        let p = strip_verbatim(path).replace('\\', "/");
        if let Some(unc) = p.strip_prefix("//") {
            let (host, rest) = match unc.find('/') {
                Some(i) => (&unc[..i], &unc[i..]),
                None => (unc, "/"),
            };
            out.push_str(&encode(host, false));
            out.push_str(&encode(rest, true));
            return out;
        }
        let b = p.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            out.push('/');
            out.push((b[0] as char).to_ascii_lowercase());
            out.push_str("%3A");
            out.push_str(&encode(&p[2..], true));
            return out;
        }
        if !p.starts_with('/') {
            out.push('/');
        }
        out.push_str(&encode(&p, true));
        out
    } else {
        if !path.starts_with('/') {
            out.push('/');
        }
        out.push_str(&encode(path, true));
        out
    }
}

fn encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'.' | b'_' | b'~')
            || (keep_slash && b == b'/');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let h = std::str::from_utf8(&b[i + 1..i + 3]).ok()?;
            match u8::from_str_radix(h, 16) {
                Ok(v) => {
                    out.push(v);
                    i += 3;
                    continue;
                }
                Err(_) => out.push(b'%'),
            }
        } else {
            out.push(b[i]);
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// Whether `path` lies inside `root` (lexical check on normalized keys).
pub fn is_within(path_key: &str, root_key: &str, windows: bool) -> bool {
    let sep = if windows { '\\' } else { '/' };
    if path_key == root_key {
        return true;
    }
    let root = root_key.trim_end_matches(sep);
    path_key.len() > root.len()
        && path_key.starts_with(root)
        && path_key[root.len()..].starts_with(sep)
}

pub fn is_within_native(path_key: &str, root_key: &str) -> bool {
    is_within(path_key, root_key, WINDOWS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_drive_paths() {
        assert_eq!(
            uri_to_path_str("file:///c%3A/Users/a%20b/x.c", true).unwrap(),
            r"c:\Users\a b\x.c"
        );
        assert_eq!(uri_to_path_str("file:///C:/x.c", true).unwrap(), r"C:\x.c");
        assert_eq!(uri_to_path_str("file:///c%3A", true).unwrap(), r"c:\");
        assert_eq!(
            path_str_to_uri(r"C:\Users\a b\x.c", true),
            "file:///c%3A/Users/a%20b/x.c"
        );
        assert_eq!(path_str_to_uri(r"\\?\C:\x\y.h", true), "file:///c%3A/x/y.h");
        let p = r"d:\work\プロジェクト\can.c";
        assert_eq!(uri_to_path_str(&path_str_to_uri(p, true), true).unwrap(), p);
    }

    #[test]
    fn windows_unc_paths() {
        assert_eq!(
            uri_to_path_str("file://server/share/a.c", true).unwrap(),
            r"\\server\share\a.c"
        );
        assert_eq!(
            path_str_to_uri(r"\\server\share\a.c", true),
            "file://server/share/a.c"
        );
        assert_eq!(
            key_of(r"\\?\UNC\server\Share\A.c", true),
            r"\\server\share\a.c"
        );
    }

    #[test]
    fn unix_paths() {
        assert_eq!(
            uri_to_path_str("file:///home/u/a%23b.c", false).unwrap(),
            "/home/u/a#b.c"
        );
        assert_eq!(
            path_str_to_uri("/home/u/a#b c.c", false),
            "file:///home/u/a%23b%20c.c"
        );
        assert!(uri_to_path_str("file://host/x", false).is_none());
        assert!(uri_to_path_str("untitled:Untitled-1", false).is_none());
        assert_eq!(uri_to_path_str("FILE:///x", false).unwrap(), "/x");
    }

    #[test]
    fn within() {
        assert!(is_within("/a/b/c.c", "/a/b", false));
        assert!(is_within("/a/b/c.c", "/a/b/", false));
        assert!(!is_within("/a/bc/c.c", "/a/b", false));
        assert!(is_within(r"c:\repo\x.c", r"c:\repo", true));
        assert!(!is_within(r"c:\repo2\x.c", r"c:\repo", true));
    }
}
