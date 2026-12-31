//! Offline accuracy helper (not shipped): prints every indexed symbol of the
//! files listed on stdin (one path per line) as tab-separated values:
//! path, kind, definition (1/0), name, container, type, line, column (1-based).
//! Arguments are extra keywords. Used by `scripts/accuracy.py`.
//! With `--text` as the only argument: the text as the parser gets it, with
//! `--tree`: the syntax tree of that text.
use std::io::{BufRead, Write};
use std::sync::atomic::AtomicBool;

use c_nav_lite::extract::{extract, lang_for_path, ExtractOptions, Parsers};
use c_nav_lite::lexer::KeywordSet;
use c_nav_lite::text::lossy;

fn show(n: tree_sitter::Node, depth: usize, text: &[u8]) {
    let line = lossy(text[n.byte_range()].split(|&b| b == b'\n').next().unwrap());
    let (row, kind) = (n.start_position().row + 1, n.kind());
    println!("{row:5} {:depth$}{kind} {line}", "");
    for c in (0..n.child_count()).filter_map(|i| n.child(i)) {
        if c.is_named() || c.is_missing() {
            show(c, depth + 2, text);
        }
    }
}

fn main() {
    let extra: Vec<String> = std::env::args().skip(1).collect();
    let opts = ExtractOptions {
        keywords: KeywordSet::new(&extra, true),
        ..ExtractOptions::default()
    };
    let text_only = extra == ["--text"];
    let mut parsers = Parsers::new();
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for path in std::io::stdin().lock().lines().map_while(Result::ok) {
        let Ok(mut buf) = std::fs::read(&path) else {
            continue;
        };
        let e = extract(
            &mut buf,
            lang_for_path(&path),
            &mut parsers,
            &opts,
            &AtomicBool::new(false),
            false,
        );
        if text_only {
            let _ = out.write_all(&buf);
            continue;
        }
        if extra == ["--tree"] {
            let tree = parsers.parse(&buf, e.lang, &opts, &AtomicBool::new(false));
            show(tree.unwrap().0.root_node(), 0, &buf);
            continue;
        }
        let s = &e.symbols;
        for x in &s.syms {
            let _ = writeln!(
                out,
                "{path}\t{:?}\t{}\t{}\t{}\t{}\t{}\t{}",
                x.kind,
                x.def as u8,
                lossy(s.name(x)),
                lossy(s.strings.resolve(x.container)),
                lossy(s.strings.resolve(x.ty)),
                x.line + 1,
                x.col + 1
            );
        }
    }
}
