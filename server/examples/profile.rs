//! Offline profiling helper (not shipped): extract symbols of the given
//! files and print timings / counts.
//! `cargo run --release --example profile -- FILE...`
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use c_nav_lite::extract::{extract, lang_for_path, ExtractOptions, Parsers};

fn main() {
    let mut parsers = Parsers::new();
    let opts = ExtractOptions::default();
    for path in std::env::args().skip(1) {
        let mut buf = std::fs::read(&path).expect("read");
        let len = buf.len();
        let t = Instant::now();
        let e = extract(
            &mut buf,
            lang_for_path(&path),
            &mut parsers,
            &opts,
            &AtomicBool::new(false),
            true,
        );
        let dt = t.elapsed();
        println!(
            "{path}: {:.1} MB, {} symbols, {} strings, bloom {} KB, {:?} ({:.1} MB/s){}",
            len as f64 / 1048576.0,
            e.symbols.syms.len(),
            e.symbols.strings.len(),
            e.bloom.bits.len() * 8 / 1024,
            dt,
            len as f64 / 1048576.0 / dt.as_secs_f64(),
            if e.incomplete { " INCOMPLETE" } else { "" }
        );
    }
}
