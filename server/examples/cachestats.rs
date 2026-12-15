//! Offline analysis helper (not shipped): memory breakdown of a cache file.
//! `cargo run --release --example cachestats -- PATH/c-nav-lite.index`
use std::collections::HashMap;

fn main() {
    let path = std::env::args().nth(1).expect("path");
    let raw = std::fs::read(&path).expect("read");
    // magic(8) version(4) blob(8+n) fingerprint(8)
    let vlen = u64::from_le_bytes(raw[12..20].try_into().unwrap()) as usize;
    let fp_at = 20 + vlen;
    let fp = u64::from_le_bytes(raw[fp_at..fp_at + 8].try_into().unwrap());
    drop(raw);
    let (ix, _) = c_nav_lite::cache::load(std::path::Path::new(&path), fp).expect("load");
    let st = ix.stats();
    println!("{st:?}");
    let n = ix.names.len();
    let total_len: usize = (0..n as u32).map(|i| ix.names.resolve(i).len()).sum();
    let synth = (0..n as u32)
        .filter(|&i| ix.names.resolve(i).contains(&b':'))
        .count();
    let synth_len: usize = (0..n as u32)
        .map(|i| ix.names.resolve(i))
        .filter(|s| s.contains(&b':'))
        .map(|s| s.len())
        .sum();
    println!(
        "names {n}, bytes {total_len}, avg {:.1}, synthetic {synth} ({synth_len} bytes)",
        total_len as f64 / n as f64
    );
    let mut kinds: HashMap<String, usize> = HashMap::new();
    let (mut with_ty, mut with_cont) = (0, 0);
    let mut refs = vec![0u32; n];
    for i in 0..ix.syms.len() as u32 {
        if let Some(s) = ix.syms.get(i) {
            *kinds.entry(format!("{:?}", s.kind())).or_default() += 1;
            if s.ty() != 0 {
                with_ty += 1;
            }
            if s.container() != 0 {
                with_cont += 1;
            }
            if let Some(r) = refs.get_mut(s.name() as usize) {
                *r += 1;
            }
        }
    }
    println!("kinds {kinds:?}\nwith ty {with_ty}, with container {with_cont}");
    let unused = refs.iter().filter(|&&r| r == 0).count();
    let single = refs.iter().filter(|&&r| r == 1).count();
    println!("names never a symbol name: {unused}, names with 1 symbol: {single}");
}
