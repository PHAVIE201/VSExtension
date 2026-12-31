//! Offline profiling helper (not shipped): extract the symbols of the given
//! files and print where the time goes.
//! `cargo run --release --example profile -- [-v] FILE...` (`-v`: every file)
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use c_nav_lite::extract::{extract, lang_for_path, ExtractOptions, Lang, Parsers};
use c_nav_lite::text::LineIndex;
use c_nav_lite::{compact, dialect, lexer};

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let verbose = args.first().is_some_and(|a| a == "-v");
    args.drain(..verbose as usize);
    let mut parsers = Parsers::new();
    let opts = ExtractOptions::default();
    let never = AtomicBool::new(false);
    let mut sum = [Duration::ZERO; 6];
    let (mut bytes, mut short, mut symbols) = (0, 0, 0);
    for path in args {
        let raw = std::fs::read(&path).expect("read");
        let lang = lang_for_path(&path);
        let mut times = Vec::new();
        let mut lap = |t: &mut Instant| {
            times.push(t.elapsed());
            *t = Instant::now();
        };
        let mut buf = raw.clone();
        let mut t = Instant::now();
        let _lines = LineIndex::new(&buf);
        let scan = lexer::scan(&buf, &opts.keywords, |_, _, _, _| {});
        lexer::apply_edits(&mut buf, &scan.edits);
        lap(&mut t);
        let chunk = if buf.len() > 2 << 20 { 512 << 10 } else { 0 };
        let d = dialect::analyze(&buf, lang == Lang::Cpp, chunk);
        lexer::apply_edits(&mut buf, &d.edits);
        lap(&mut t);
        let mut from = 0;
        let mut chunks = Vec::new();
        for to in d.boundaries.iter().copied().chain([buf.len()]) {
            let k = d.functions.partition_point(|f| f.end <= from);
            let functions = (lang != Lang::Cpp).then(|| &d.functions[k..]);
            chunks.push(compact::compact(&buf[from..to], functions, from));
            from = to;
        }
        lap(&mut t);
        for c in &chunks {
            parsers.parse(&c.text, lang, &opts, &never);
            short += c.text.len();
        }
        lap(&mut t);
        let mut buf = raw.clone();
        t = Instant::now();
        let e = extract(&mut buf, lang, &mut parsers, &opts, &never, true);
        lap(&mut t);
        let all = times[4];
        times.push(all.saturating_sub(times[..4].iter().sum()));
        for (s, t) in sum.iter_mut().zip(&times) {
            *s += *t;
        }
        bytes += raw.len();
        symbols += e.symbols.syms.len();
        if verbose || e.incomplete {
            println!("{path}: {times:?}, incomplete: {}", e.incomplete);
        }
    }
    let mb = bytes as f64 / 1048576.0;
    println!(
        "{mb:.1} MB ({:.1} MB parsed), {symbols} symbols, {:.1} MB/s",
        short as f64 / 1048576.0,
        mb / sum[4].as_secs_f64()
    );
    for (name, k) in [
        ("lexer", 0),
        ("dialect", 1),
        ("compact", 2),
        ("parser", 3),
        ("symbols", 5),
    ] {
        println!(
            "{name:8} {:6.0} ms  {:3.0} %",
            sum[k].as_secs_f64() * 1e3,
            sum[k].as_secs_f64() / sum[4].as_secs_f64() * 100.0
        );
    }
}
