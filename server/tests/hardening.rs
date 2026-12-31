//! Input nobody wrote on purpose: cut-off files, random bytes, endless
//! nesting, huge lines, damaged caches, a storage folder that cannot be
//! written, and a checkout of another branch. No crash, no hang, no jump to a
//! wrong place.
mod common;
use common::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use c_nav_lite::extract::{extract_with, lang_for_path, ExtractOptions, FileSymbols, Parsers};
use c_nav_lite::text::LineIndex;

struct Rng(u64);

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

fn sources() -> Vec<(PathBuf, Vec<u8>)> {
    let mut dirs = vec![testdata()];
    let mut out = Vec::new();
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else {
                let text = std::fs::read(&p).unwrap();
                out.push((p, text));
            }
        }
    }
    out.sort();
    assert!(out.len() > 20);
    out
}

/// Extract the symbols of `text`, for the index and for an open document, and
/// check that every position lies in the text.
fn survive(parsers: &mut Parsers, path: &Path, text: &[u8]) -> FileSymbols {
    let t = Instant::now();
    let opts = ExtractOptions::default();
    let lang = lang_for_path(&path.to_string_lossy());
    let li = LineIndex::new(text);
    let mut both = [false, true].map(|whole| {
        let mut buf = text.to_vec();
        let never = AtomicBool::new(false);
        let e = extract_with(&mut buf, lang, parsers, &opts, &never, true, whole);
        assert_eq!(buf.len(), text.len());
        for s in &e.symbols.syms {
            let (start, name) = (s.start as usize, e.symbols.name(s));
            assert!(!name.is_empty());
            assert!(s.full_start <= s.start && s.start < s.full_end);
            assert!(s.full_end as usize <= text.len());
            assert_eq!(li.position(text, start), (s.line, s.col));
        }
        e.symbols
    });
    assert!(t.elapsed() < Duration::from_secs(20), "{path:?}: too slow");
    std::mem::take(&mut both[0])
}

fn names(s: &FileSymbols) -> Vec<(Vec<u8>, u32, u32)> {
    s.syms
        .iter()
        .map(|x| (s.name(x).to_vec(), x.line, x.col))
        .collect()
}

#[test]
fn truncated_files() {
    let mut p = Parsers::new();
    for (path, text) in sources() {
        let step = (text.len() / 40).max(1);
        for end in (0..text.len()).step_by(step) {
            survive(&mut p, &path, &text[..end]);
            survive(&mut p, &path, &text[end..]);
        }
    }
    // What comes before the cut is still there.
    let text = "typedef enum { ONE, TWO } num_t;\nint first(void) { return 1; }\n\
                struct s { int a; };\nint second(void) { if (x) { call(";
    let found = names(&survive(&mut p, Path::new("a.c"), text.as_bytes()));
    for want in ["ONE", "TWO", "num_t", "first", "s", "a", "second"] {
        assert!(found.iter().any(|f| f.0 == want.as_bytes()), "{want}");
    }
}

#[test]
fn damaged_and_binary_files() {
    let mut p = Parsers::new();
    let mut rng = Rng(0x1234_5678_9ABC_DEF1);
    let bits: [&[u8]; 24] = [
        b"{",
        b"}",
        b"(",
        b")",
        b"\"",
        b"'",
        b"/*",
        b"*/",
        b"//",
        b"\\\n",
        b"#",
        b"\n#if X\n",
        b"\n#else\n",
        b"\n#endif\n",
        b"\n#define ",
        b";",
        b",",
        b"=",
        b"\r",
        b"\0",
        b"\xff\xfe",
        b"\xe3\x81",
        b"R\"x(",
        b"enum struct typedef",
    ];
    for (path, text) in sources() {
        for _ in 0..25 {
            let mut t = text.clone();
            for _ in 0..1 + rng.next(8) {
                let at = rng.next(t.len());
                match rng.next(3) {
                    0 if at < t.len() => t[at] = rng.next(256) as u8,
                    1 => drop(t.splice(at..at, bits[rng.next(bits.len())].iter().copied())),
                    _ => {
                        let end = (at + rng.next(60)).min(t.len());
                        t.drain(at..end);
                    }
                }
            }
            survive(&mut p, &path, &t);
        }
    }
    // Nothing but such pieces, and nothing but bytes.
    for _ in 0..300 {
        let n = rng.next(120);
        let mut t = Vec::new();
        for _ in 0..n {
            match rng.next(3) {
                0 => t.extend_from_slice(b" a"),
                1 => t.extend_from_slice(b" int b"),
                _ => t.extend_from_slice(bits[rng.next(bits.len())]),
            }
        }
        survive(&mut p, Path::new("a.c"), &t);
        survive(&mut p, Path::new("a.cpp"), &t);
        let bytes: Vec<u8> = (0..n * 5).map(|_| rng.next(256) as u8).collect();
        survive(&mut p, Path::new("a.h"), &bytes);
    }
}

#[test]
fn line_endings_do_not_matter() {
    let mut p = Parsers::new();
    for (path, text) in sources() {
        let lf: Vec<u8> = text.iter().copied().filter(|&b| b != b'\r').collect();
        let with =
            |eol: &[u8]| -> Vec<u8> { lf.split(|&b| b == b'\n').collect::<Vec<_>>().join(eol) };
        let want = names(&survive(&mut p, &path, &lf));
        for eol in [&b"\r\n"[..], b"\r"] {
            assert_eq!(
                names(&survive(&mut p, &path, &with(eol))),
                want,
                "{path:?} {eol:?}"
            );
        }
    }
}

const NESTED: &[(&str, &str, &str)] = &[
    ("", "{", "}"),
    ("int x = ", "(", ")"),
    ("int x[] = ", "{", "}"),
    ("void f(void) ", "{", "}"),
    ("void f(void) { ", "if (a) {", "}"),
    ("void f(void) { x = ", "g(", ")"),
    ("void f(void) { x = ", "a[", "]"),
    ("void f(void) { ", "else if (a) ", ""),
    ("", "struct s { ", "} m;"),
    ("struct s { ", "union { ", "};"),
    ("void f(void) { ", "struct s { ", "} m;"),
    ("void f(void) { ", "switch (a) { case 1: ", "}"),
    ("", "\n#if A\n", "\n#endif\n"),
    ("", "\n#if A\nint a;\n#else\n", ""),
    ("int ", "*", ""),
    ("int ", "(*", ")(int)"),
    ("int a = ", "a->", ""),
    ("int a = ", "a ? b : ", ""),
    ("int a = ", "-", ""),
    ("", "MACRO(", ")"),
    ("", "MACRO ", ""),
    ("#define A ", "(", ")"),
    ("#define A ", "x.", ""),
    ("", "/*", ""),
    ("", "namespace n { ", "}"),
    ("enum e { ", "A,", ""),
];

#[test]
fn endless_nesting() {
    let mut p = Parsers::new();
    for (start, open, close) in NESTED {
        for name in ["a.c", "a.cpp"] {
            let n = 30_000;
            let whole = format!(
                "int before;\n{start}{}{}\nint after;\n",
                open.repeat(n),
                close.repeat(n)
            );
            survive(&mut p, Path::new(name), whole.as_bytes());
            let cut = format!("int before;\n{start}{}", open.repeat(n));
            survive(&mut p, Path::new(name), cut.as_bytes());
        }
    }
}

/// The same in open documents: every request is answered.
#[test]
fn requests_in_endless_nesting() {
    let f = Fixture::with(&[("ok.c", "int alive;\n")]);
    let n = 10_000;
    for (i, (start, open, close)) in NESTED.iter().enumerate() {
        let inner = format!("{start}{}zz{}", open.repeat(n), close.repeat(n));
        f.write(&format!("n{i}.c"), format!("int zz;\n{inner}\n").as_bytes());
    }
    let mut l = f.server(json!({}));
    for (i, nested) in NESTED.iter().enumerate() {
        let rel = format!("n{i}.c");
        l.open(&rel);
        let doc = json!({"uri": l.uri(&rel)});
        let text = l.file_text(&rel);
        let at = text.rfind("zz").unwrap();
        let line = text[..at].matches('\n').count();
        let col = at - text[..at].rfind('\n').unwrap() - 1;
        let pos = json!({"line": line, "character": col});
        let t = Instant::now();
        for m in ["definition", "declaration", "hover", "prepareCallHierarchy"] {
            let p = json!({"textDocument": doc, "position": pos});
            l.request(&format!("textDocument/{m}"), p);
        }
        l.request("textDocument/documentSymbol", json!({"textDocument": doc}));
        let p =
            json!({"textDocument": doc, "position": pos, "context": {"includeDeclaration": true}});
        l.request("textDocument/references", p);
        assert!(t.elapsed() < Duration::from_secs(20), "{nested:?}");
    }
    assert_eq!(symbol_lines(&mut l, "alive"), [0]);
    l.shutdown();
}

/// Text the parser needs ages for (it is no code at all) must not block the
/// server: requests are answered from what is known without a syntax tree.
#[test]
fn requests_in_text_that_is_no_code() {
    let garbage = format!("#define LIMIT 4\nint x = {}LIMIT\n", "~->".repeat(15_000));
    let f = Fixture::with(&[("other.c", "int other;\n")]);
    let mut l = f.server(json!({}));
    f.write("a.c", garbage.as_bytes());
    l.open("a.c");
    let t = Instant::now();
    let at = garbage.rfind("LIMIT").unwrap() - garbage.find("int").unwrap();
    let doc = json!({"uri": l.uri("a.c")});
    let d = l.request(
        "textDocument/definition",
        json!({"textDocument": doc, "position": {"line": 1, "character": at}}),
    );
    let first = t.elapsed();
    assert!(first < Duration::from_secs(20), "{first:?}");
    // (The occurrences, as long as the file is not indexed.)
    let define = json!({"line": 0, "character": 8});
    let found = d.as_array().unwrap();
    assert!(found.iter().any(|r| r["range"]["start"] == define), "{d}");
    // Not parsed again for every request.
    let t = Instant::now();
    l.request("textDocument/documentSymbol", json!({"textDocument": doc}));
    assert_eq!(symbol_lines(&mut l, "other"), [0]);
    assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    l.shutdown();
}

#[test]
fn huge_lines_and_huge_files() {
    let mut p = Parsers::new();
    // One line of 3 MB (generated tables) and a file that is parsed in parts.
    let table = format!(
        "const int table[] = {{ {} }}; int after_table;\n",
        "0x1234, ".repeat(380_000)
    );
    let s = survive(&mut p, Path::new("a.c"), table.as_bytes());
    let found = names(&s);
    assert_eq!(found[0], (b"table".to_vec(), 0, 10));
    let col = table.find("after_table").unwrap() as u32;
    assert_eq!(found[1], (b"after_table".to_vec(), 0, col));

    let mut regs = String::new();
    for i in 0..30_000 {
        regs.push_str(&format!(
            "struct st_{i} {{ union {{ unsigned long LONG; struct {{ unsigned long B{i}:3; }} BIT; }} R; }};\r\n\
             #define REG_{i} (*(volatile struct st_{i} *)0xFFF{i:05X})\r\n"
        ));
    }
    let s = survive(&mut p, Path::new("a.h"), regs.as_bytes());
    let found = names(&s);
    for i in [0, 1, 14_999, 29_999u32] {
        for (name, line) in [(format!("st_{i}"), 2 * i), (format!("REG_{i}"), 2 * i + 1)] {
            let hits: Vec<_> = found.iter().filter(|f| f.0 == name.as_bytes()).collect();
            assert_eq!(hits.len(), 1, "{name}");
            assert_eq!(hits[0].1, line);
        }
    }

    // Larger than `maxFileSizeMB`: skipped, the rest works.
    let f = Fixture::with(&[("small.c", "int in_small;\n")]);
    f.write(
        "big.c",
        format!("int in_big;\n{}", " ".repeat(1 << 20)).as_bytes(),
    );
    let mut l = f.server(json!({"maxFileSizeMB": 1}));
    assert_eq!(symbol_lines(&mut l, "in_small"), [0]);
    assert_eq!(symbol_lines(&mut l, "in_big"), [0; 0]);
    l.shutdown();
}

/// Lines of the symbols with exactly this name.
fn symbol_lines(l: &mut Lsp, name: &str) -> Vec<u64> {
    let r = l.request("workspace/symbol", json!({ "query": name }));
    r.as_array()
        .unwrap()
        .iter()
        .filter(|s| s["name"] == name)
        .map(|s| s["location"]["range"]["start"]["line"].as_u64().unwrap())
        .collect()
}

/// Messages shown to the user.
fn shown(l: &Lsp) -> Vec<Value> {
    l.notifications
        .iter()
        .filter(|n| {
            n["method"] == "window/showMessage" || n["method"] == "window/showMessageRequest"
        })
        .cloned()
        .collect()
}

#[test]
fn damaged_or_old_caches_are_rebuilt_silently() {
    let f = Fixture::with(&[("a.c", "int one;\nint two;\n")]);
    f.server(json!({})).shutdown();
    let cache = f.storage.join("c-nav-lite.index");
    let good = std::fs::read(&cache).unwrap();
    let mut versions = vec![Vec::new(), b"junk".to_vec(), vec![0xFF; 5000]];
    for at in (0..good.len()).step_by(good.len() / 8) {
        versions.push(good[..at].to_vec());
        let mut b = good.clone();
        b[at] ^= 0x40;
        versions.push(b);
        // Lengths that promise far too much.
        let mut b = good.clone();
        let end = (at + 8).min(b.len());
        b[at..end].fill(0xFF);
        versions.push(b);
    }
    // The format before this version.
    let mut old = good.clone();
    old[8] = 3;
    versions.push(old);
    for (i, v) in versions.iter().enumerate() {
        std::fs::write(&cache, v).unwrap();
        let mut l = f.server(json!({}));
        assert_eq!(symbol_lines(&mut l, "two"), [1], "version {i}");
        assert_eq!(shown(&l), [Value::Null; 0], "version {i}");
        let s = l.request("cNavLite/stats", json!(null));
        assert_eq!(s["lastIndexFiles"], 1, "version {i}: {s}");
        l.shutdown();
        let now = std::fs::read(&cache).unwrap();
        assert_eq!(now.len(), good.len(), "version {i}");
    }
}

/// No space, no permission, something else in the way: no cache, but
/// everything else works.
#[test]
fn storage_that_cannot_be_written() {
    let f = Fixture::with(&[("a.c", "int one;\n")]);
    std::fs::write(&f.storage, b"a file, not a folder").unwrap();
    let mut l = f.server(json!({}));
    assert_eq!(symbol_lines(&mut l, "one"), [0]);
    l.shutdown();
    assert_eq!(std::fs::read(&f.storage).unwrap(), b"a file, not a folder");

    std::fs::remove_file(&f.storage).unwrap();
    std::fs::create_dir_all(f.storage.join("c-nav-lite.index/sub")).unwrap();
    let mut l = f.server(json!({}));
    assert_eq!(symbol_lines(&mut l, "one"), [0]);
    l.shutdown();
    assert!(f.storage.join("c-nav-lite.index/sub").is_dir());
}

/// `git switch`: many files change, vanish and appear at once.
#[test]
fn switching_branches() {
    let f = Fixture::with(&[(".git/HEAD", "ref: refs/heads/main\n")]);
    let file = |i: usize| format!("src/m{}/f{i}.c", i % 7);
    // Branch A: files 0..200, branch B: files 100..300 with other lines.
    let write = |branch: usize| {
        for i in 0..300 {
            let p = f.root.join(file(i));
            if (branch * 100..branch * 100 + 200).contains(&i) {
                let head = "// moved\n".repeat(branch * (i % 5));
                f.write(
                    &file(i),
                    format!("{head}int var_{i};\nint only_{branch}_{i};\n").as_bytes(),
                );
            } else {
                let _ = std::fs::remove_file(p);
            }
        }
    };
    let wrong = |l: &mut Lsp, branch: usize| -> Vec<String> {
        let mut wrong = Vec::new();
        let mut expect = |name: String, want: Option<u64>| {
            let lines = symbol_lines(l, &name);
            if lines != Vec::from_iter(want) {
                wrong.push(format!("{name}: {lines:?} instead of {want:?}"));
            }
        };
        for i in (0..300).step_by(9) {
            let there = (branch * 100..branch * 100 + 200).contains(&i);
            let line = (branch * (i % 5)) as u64;
            expect(format!("var_{i}"), there.then_some(line));
            for b in 0..2 {
                let on = there && b == branch;
                expect(format!("only_{b}_{i}"), on.then_some(line + 1));
            }
        }
        wrong
    };
    let check = |l: &mut Lsp, branch: usize| {
        assert_eq!(wrong(l, branch), [""; 0], "branch {branch}");
    };
    let settle = |l: &mut Lsp, branch: usize| {
        let t = Instant::now();
        while !wrong(l, branch).is_empty() && t.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(50));
        }
        check(l, branch);
    };
    write(0);
    let mut l = f.server(json!({}));
    check(&mut l, 0);
    for branch in [1, 0, 1] {
        std::thread::sleep(Duration::from_millis(20));
        write(branch);
        let changes: Vec<_> = (0..300)
            .map(|i| {
                let p = f.root.join(file(i));
                let kind = if p.exists() { 2 } else { 3 };
                json!({"uri": path_to_uri(&p), "type": kind})
            })
            .collect();
        // In several parts, as VS Code sends them.
        for part in changes.chunks(70) {
            l.notify(
                "workspace/didChangeWatchedFiles",
                json!({ "changes": part }),
            );
        }
        settle(&mut l, branch);
    }
    l.shutdown();
    // Another branch while VS Code was closed.
    write(0);
    let mut l = f.server(json!({}));
    check(&mut l, 0);
    // Events were lost (they are, for very many changes): "Rebuild Index".
    std::thread::sleep(Duration::from_millis(20));
    write(1);
    l.request("cNavLite/rebuildIndex", json!(null));
    settle(&mut l, 1);
    l.shutdown();
}
