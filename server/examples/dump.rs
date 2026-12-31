//! Offline accuracy helper (not shipped): prints every indexed symbol of the
//! files listed on stdin (one path per line) as tab-separated values:
//! path, kind, definition (1/0), name, container, type, line, column (1-based).
//! Arguments are extra keywords. Used by `scripts/accuracy.py`.
//! With `--text` as the only argument: the text as the parser gets it.
use std::io::{BufRead, Write};
use std::sync::atomic::AtomicBool;

use c_nav_lite::extract::{extract, lang_for_path, ExtractOptions, Parsers};
use c_nav_lite::lexer::KeywordSet;
use c_nav_lite::text::lossy;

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
