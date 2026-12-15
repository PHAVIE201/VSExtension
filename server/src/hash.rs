//! Small deterministic hashing helpers (stable across runs and platforms,
//! because hashes are persisted in the cache).

use std::hash::{BuildHasher, Hasher};

const K: u64 = 0x9E37_79B9_7F4A_7C15;

#[inline]
fn mix(a: u64, b: u64) -> u64 {
    let r = (a as u128).wrapping_mul(b as u128);
    (r as u64) ^ ((r >> 64) as u64)
}

/// Fast 64-bit hash of a byte string.
pub fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = K ^ (bytes.len() as u64).wrapping_mul(0xA076_1D64_78BD_642F);
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        let mut w = [0u8; 8];
        w.copy_from_slice(c);
        h = mix(h ^ u64::from_le_bytes(w), 0xE703_7ED1_A0B4_28DB);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut w = [0u8; 8];
        w[..rem.len()].copy_from_slice(rem);
        h = mix(h ^ u64::from_le_bytes(w), 0x8EBC_6AF0_9C88_C6E3);
    }
    mix(h, K)
}

/// Streaming checksum used for the cache file.
#[derive(Clone)]
pub struct Checksum {
    h: u64,
    buf: [u8; 8],
    len: usize,
    total: u64,
}

impl Default for Checksum {
    fn default() -> Self {
        Checksum {
            h: K,
            buf: [0; 8],
            len: 0,
            total: 0,
        }
    }
}

impl Checksum {
    pub fn update(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        if self.len > 0 {
            let take = (8 - self.len).min(data.len());
            self.buf[self.len..self.len + take].copy_from_slice(&data[..take]);
            self.len += take;
            data = &data[take..];
            if self.len == 8 {
                self.h = mix(self.h ^ u64::from_le_bytes(self.buf), 0xE703_7ED1_A0B4_28DB);
                self.len = 0;
            }
        }
        let mut chunks = data.chunks_exact(8);
        for c in &mut chunks {
            let mut w = [0u8; 8];
            w.copy_from_slice(c);
            self.h = mix(self.h ^ u64::from_le_bytes(w), 0xE703_7ED1_A0B4_28DB);
        }
        let rem = chunks.remainder();
        self.buf[..rem.len()].copy_from_slice(rem);
        self.len = rem.len();
    }

    pub fn finish(&self) -> u64 {
        let mut h = self.h;
        if self.len > 0 {
            let mut w = [0u8; 8];
            w[..self.len].copy_from_slice(&self.buf[..self.len]);
            h = mix(h ^ u64::from_le_bytes(w), 0x8EBC_6AF0_9C88_C6E3);
        }
        mix(h ^ self.total, K)
    }
}

/// Hasher for keys that already are good 64-bit hashes (or small ids).
#[derive(Default, Clone, Copy)]
pub struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        self.0 = hash_bytes(bytes);
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
    fn write_u32(&mut self, n: u32) {
        self.0 = mix(n as u64, K);
    }
    fn write_usize(&mut self, n: usize) {
        self.0 = mix(n as u64, K);
    }
}

#[derive(Default, Clone, Copy)]
pub struct BuildIdHasher;

impl BuildHasher for BuildIdHasher {
    type Hasher = IdHasher;
    fn build_hasher(&self) -> IdHasher {
        IdHasher(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_streaming_equals_oneshot() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7 % 251) as u8).collect();
        let mut a = Checksum::default();
        a.update(&data);
        let mut b = Checksum::default();
        for c in data.chunks(13) {
            b.update(c);
        }
        assert_eq!(a.finish(), b.finish());
        let mut c = Checksum::default();
        c.update(&data[..999]);
        assert_ne!(a.finish(), c.finish());
    }

    #[test]
    fn hash_is_stable() {
        assert_eq!(hash_bytes(b"abc"), hash_bytes(b"abc"));
        assert_ne!(hash_bytes(b"abc"), hash_bytes(b"abd"));
        assert_ne!(hash_bytes(b""), hash_bytes(b"\0"));
    }
}
