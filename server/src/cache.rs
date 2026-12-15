//! On-disk cache: one binary file per workspace, in the extension's
//! workspace storage directory (never inside the repository).
//!
//! Format (little endian): magic, format version, server version,
//! configuration fingerprint, roots, interned strings, directories, files,
//! symbols, then a checksum of everything before it. Anything unexpected
//! (other version, other configuration, bad checksum, truncated file) makes
//! the loader return an error and the caller re-indexes from scratch.
//! Writes go to a temporary file in the same directory, which is then
//! atomically renamed over the previous cache.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use crate::hash::Checksum;
use crate::index::{FileRec, Index, Sym};
use crate::symbols::{Bloom, Interner};

const MAGIC: &[u8; 8] = b"CNAVLITE";
pub const FORMAT_VERSION: u32 = 2;
/// Serialized symbol: `Sym::raw` (4 words).
const SYM_BYTES: usize = 16;
pub const CACHE_FILE: &str = "c-nav-lite.index";
const MAX_LEN: u64 = 1 << 34;

pub fn cache_path(storage: &Path) -> PathBuf {
    storage.join(CACHE_FILE)
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".tmp");
    PathBuf::from(s)
}

struct W<T: Write> {
    inner: T,
    sum: Checksum,
}

impl<T: Write> W<T> {
    fn bytes(&mut self, b: &[u8]) -> io::Result<()> {
        self.sum.update(b);
        self.inner.write_all(b)
    }
    fn u8(&mut self, v: u8) -> io::Result<()> {
        self.bytes(&[v])
    }
    fn u32(&mut self, v: u32) -> io::Result<()> {
        self.bytes(&v.to_le_bytes())
    }
    fn u64(&mut self, v: u64) -> io::Result<()> {
        self.bytes(&v.to_le_bytes())
    }
    fn blob(&mut self, b: &[u8]) -> io::Result<()> {
        self.u64(b.len() as u64)?;
        self.bytes(b)
    }
    fn u32s(&mut self, v: &[u32]) -> io::Result<()> {
        self.u64(v.len() as u64)?;
        let mut buf = Vec::with_capacity(v.len().min(1 << 16) * 4);
        for chunk in v.chunks(1 << 16) {
            buf.clear();
            for x in chunk {
                buf.extend_from_slice(&x.to_le_bytes());
            }
            self.bytes(&buf)?;
        }
        Ok(())
    }
}

struct R<T: Read> {
    inner: T,
    sum: Checksum,
    remaining: u64,
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

impl<T: Read> R<T> {
    fn bytes(&mut self, n: usize) -> io::Result<Vec<u8>> {
        if n as u64 > self.remaining {
            return Err(bad("truncated cache"));
        }
        let mut v = vec![0u8; n];
        self.inner.read_exact(&mut v)?;
        self.remaining -= n as u64;
        self.sum.update(&v);
        Ok(v)
    }
    fn arr<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        if N as u64 > self.remaining {
            return Err(bad("truncated cache"));
        }
        let mut a = [0u8; N];
        self.inner.read_exact(&mut a)?;
        self.remaining -= N as u64;
        self.sum.update(&a);
        Ok(a)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.arr::<1>()?[0])
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.arr()?))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.arr()?))
    }
    fn len(&mut self, unit: u64) -> io::Result<usize> {
        let n = self.u64()?;
        if n > MAX_LEN || n.saturating_mul(unit) > self.remaining {
            return Err(bad("bad length"));
        }
        Ok(n as usize)
    }
    fn blob(&mut self) -> io::Result<Vec<u8>> {
        let n = self.len(1)?;
        self.bytes(n)
    }
    fn string(&mut self) -> io::Result<String> {
        String::from_utf8(self.blob()?).map_err(|_| bad("bad string"))
    }
    fn u32s(&mut self) -> io::Result<Vec<u32>> {
        let n = self.len(4)?;
        let mut out = Vec::with_capacity(n);
        let mut left = n;
        while left > 0 {
            let k = left.min(1 << 16);
            let b = self.bytes(k * 4)?;
            out.extend(
                b.chunks_exact(4)
                    .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])),
            );
            left -= k;
        }
        Ok(out)
    }
}

pub struct Header {
    pub fingerprint: u64,
    pub roots: Vec<String>,
}

/// Write the index atomically to `path`.
pub fn save(path: &Path, index: &Index, header: &Header) -> io::Result<u64> {
    let tmp = tmp_path(path);
    let result = (|| {
        let f = File::create(&tmp)?;
        let mut w = W {
            inner: BufWriter::with_capacity(1 << 20, f),
            sum: Checksum::default(),
        };
        w.bytes(MAGIC)?;
        w.u32(FORMAT_VERSION)?;
        w.blob(env!("CARGO_PKG_VERSION").as_bytes())?;
        w.u64(header.fingerprint)?;
        w.u64(header.roots.len() as u64)?;
        for r in &header.roots {
            w.blob(r.as_bytes())?;
        }
        for interner in [&index.names, &index.dirs] {
            let (arena, ends) = interner.parts();
            w.blob(arena)?;
            w.u32s(ends)?;
        }
        // Only live files are written; symbols are renumbered accordingly.
        let live: Vec<(u32, &FileRec)> = index.live_files().collect();
        w.u64(live.len() as u64)?;
        let mut start = 0u32;
        for (_, f) in &live {
            w.blob(f.path.as_bytes())?;
            w.blob(f.key.as_bytes())?;
            w.u64(f.mtime)?;
            w.u64(f.size)?;
            w.u32(start)?;
            w.u32(f.sym_len)?;
            w.u32(f.dir)?;
            w.u8(f.deprioritized as u8)?;
            w.u64(f.bloom.bits.len() as u64)?;
            let mut buf = Vec::with_capacity(f.bloom.bits.len() * 8);
            for x in f.bloom.bits.iter() {
                buf.extend_from_slice(&x.to_le_bytes());
            }
            w.bytes(&buf)?;
            start += f.sym_len;
        }
        w.u64(start as u64)?;
        let mut buf = Vec::with_capacity(SYM_BYTES * 4096);
        for (_, f) in &live {
            for s in index.syms.range(f.sym_start, f.sym_len) {
                for v in s.raw() {
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                if buf.len() >= SYM_BYTES * 4096 {
                    w.bytes(&buf)?;
                    buf.clear();
                }
            }
        }
        w.bytes(&buf)?;
        let sum = w.sum.finish();
        w.inner.write_all(&sum.to_le_bytes())?;
        let f = w.inner.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()?;
        let size = f.metadata().map(|m| m.len()).unwrap_or(0);
        drop(f);
        std::fs::rename(&tmp, path)?;
        Ok(size)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Load the cache. Errors mean "no usable cache".
pub fn load(path: &Path, expected_fingerprint: u64) -> io::Result<(Index, Header)> {
    let f = File::open(path)?;
    let total = f.metadata()?.len();
    if total < 16 {
        return Err(bad("too small"));
    }
    let mut r = R {
        inner: BufReader::with_capacity(1 << 20, f),
        sum: Checksum::default(),
        remaining: total - 8,
    };
    if &r.arr::<8>()? != MAGIC {
        return Err(bad("not a cache file"));
    }
    if r.u32()? != FORMAT_VERSION {
        return Err(bad("format version changed"));
    }
    if r.blob()? != env!("CARGO_PKG_VERSION").as_bytes() {
        return Err(bad("server version changed"));
    }
    let fingerprint = r.u64()?;
    if fingerprint != expected_fingerprint {
        return Err(bad("configuration changed"));
    }
    let nroots = r.len(8)?;
    let mut roots = Vec::with_capacity(nroots);
    for _ in 0..nroots {
        roots.push(r.string()?);
    }
    // The names hash table (millions of entries) is built on a helper
    // thread while the rest of the file is read.
    let names_arena = r.blob()?;
    let names_ends = r.u32s()?;
    let names_len = names_ends.len();
    let (names, rest) = std::thread::scope(|scope| {
        let names = std::thread::Builder::new()
            .name("cache-names".into())
            .spawn_scoped(scope, move || Interner::from_parts(names_arena, names_ends));
        let rest = read_rest(&mut r, names_len);
        let names = match names {
            Ok(h) => h.join().ok().flatten(),
            Err(_) => None,
        };
        (names, rest)
    });
    let (dirs, files, syms) = rest?;
    let names = names.ok_or_else(|| bad("bad strings"))?;
    let index =
        Index::from_parts(names, dirs, syms, files).ok_or_else(|| bad("inconsistent index"))?;
    Ok((index, Header { fingerprint, roots }))
}

type Rest = (Interner, Vec<FileRec>, crate::index::SymStore);

/// Everything after the names: dirs, files, symbols, checksum.
fn read_rest<T: Read>(r: &mut R<T>, names_len: usize) -> io::Result<Rest> {
    let arena = r.blob()?;
    let ends = r.u32s()?;
    let dirs = Interner::from_parts(arena, ends).ok_or_else(|| bad("bad strings"))?;
    let nfiles = r.len(40)?;
    let mut files = Vec::with_capacity(nfiles);
    for _ in 0..nfiles {
        let path = r.string()?;
        let key = r.string()?;
        let mtime = r.u64()?;
        let size = r.u64()?;
        let sym_start = r.u32()?;
        let sym_len = r.u32()?;
        let dir = r.u32()?;
        let deprioritized = r.u8()? != 0;
        let nb = r.len(8)?;
        let raw = r.bytes(nb * 8)?;
        let bits: Box<[u64]> = raw
            .chunks_exact(8)
            .map(|c| u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]))
            .collect();
        if dir as usize >= dirs.len() {
            return Err(bad("bad dir"));
        }
        files.push(FileRec {
            path,
            key,
            mtime,
            size,
            sym_start,
            sym_len,
            bloom: Bloom { bits },
            dir,
            deprioritized,
            live: true,
        });
    }
    let nsyms = r.len(SYM_BYTES as u64)?;
    let mut syms = crate::index::SymStore::default();
    let mut left = nsyms;
    while left > 0 {
        let k = left.min(4096);
        let b = r.bytes(k * SYM_BYTES)?;
        for c in b.chunks_exact(SYM_BYTES) {
            let v = |i: usize| u32::from_le_bytes([c[i], c[i + 1], c[i + 2], c[i + 3]]);
            let s = Sym::from_raw([v(0), v(4), v(8), v(12)], names_len)
                .ok_or_else(|| bad("bad symbol"))?;
            syms.push(s);
        }
        left -= k;
    }
    let expected = r.sum.finish();
    if r.remaining != 0 {
        return Err(bad("trailing data"));
    }
    let mut tail = [0u8; 8];
    r.inner.read_exact(&mut tail)?;
    if u64::from_le_bytes(tail) != expected {
        return Err(bad("checksum mismatch"));
    }
    Ok((dirs, files, syms))
}

/// Remove a leftover temporary file from an interrupted write.
pub fn cleanup_tmp(path: &Path) {
    let _ = std::fs::remove_file(tmp_path(path));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::NewFile;

    fn sample() -> Index {
        let mut ix = Index::new();
        for (k, src) in [
            ("/r/a.c", "int foo; void bar(void) {}\n#define M 1"),
            ("/r/b.h", "struct S { int x; };"),
            ("/r/c.c", "int gone;"),
        ] {
            let s = crate::index::tests_support::fs(src);
            let bloom = Bloom::from_hashes([crate::hash::hash_bytes(b"foo")].iter());
            ix.add_file(NewFile {
                path: k,
                key: k,
                dir_key: "/r",
                mtime: 7,
                size: 9,
                deprioritized: k.ends_with(".h"),
                symbols: &s,
                bloom,
            });
        }
        ix.remove_file("/r/c.c");
        ix
    }

    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let p = cache_path(dir.path());
        let ix = sample();
        save(
            &p,
            &ix,
            &Header {
                fingerprint: 42,
                roots: vec!["/r".into()],
            },
        )
        .unwrap();
        let (back, h) = load(&p, 42).unwrap();
        assert_eq!(h.roots, vec!["/r".to_string()]);
        assert_eq!(back.file_count(), 2);
        assert_eq!(back.lookup(b"foo").len(), 1);
        assert_eq!(back.lookup(b"x").len(), 1);
        assert_eq!(back.lookup(b"gone").len(), 0);
        let xi = back.lookup(b"x")[0];
        let s = *back.syms.get(xi).unwrap();
        assert_eq!(back.name_str(s.container()), b"S");
        let f = back.file_of(xi).unwrap();
        assert!(f.deprioritized);
        assert_eq!((f.mtime, f.size), (7, 9));
        let a = back.file(back.file_id("/r/a.c").unwrap()).unwrap();
        assert!(a.bloom.may_contain(crate::hash::hash_bytes(b"foo")));
        // Only the cache file is left in the storage directory.
        let entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn rejects_wrong_fingerprint_corruption_and_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let p = cache_path(dir.path());
        save(
            &p,
            &sample(),
            &Header {
                fingerprint: 1,
                roots: vec![],
            },
        )
        .unwrap();
        assert!(load(&p, 2).is_err());
        let mut bytes = std::fs::read(&p).unwrap();
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0x55;
        std::fs::write(&p, &bytes).unwrap();
        assert!(load(&p, 1).is_err());
        bytes[mid] ^= 0x55;
        std::fs::write(&p, &bytes[..bytes.len() - 3]).unwrap();
        assert!(load(&p, 1).is_err());
        std::fs::write(&p, b"garbage garbage garbage").unwrap();
        assert!(load(&p, 1).is_err());
        // Version field changed.
        bytes[8] = 99;
        std::fs::write(&p, &bytes).unwrap();
        assert!(load(&p, 1).is_err());
    }
}
