//! Symbol kinds, a compact string interner and a bloom filter.

use hashbrown::HashTable;

use crate::hash::hash_bytes;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum SymKind {
    Function = 0,
    Variable = 1,
    Macro = 2,
    MacroFn = 3,
    Struct = 4,
    Union = 5,
    Enum = 6,
    Typedef = 7,
    EnumConst = 8,
    Field = 9,
    Class = 10,
    Namespace = 11,
    /// Identifier argument of a definition-like macro invocation, e.g. the
    /// test name in `TEST(Group, Name) { ... }`.
    MacroDecl = 12,
    /// A call site (name = callee, container = calling function). Never a
    /// definition: used for call hierarchy only.
    Call = 13,
}

impl SymKind {
    pub const ALL: [SymKind; 14] = [
        SymKind::Function,
        SymKind::Variable,
        SymKind::Macro,
        SymKind::MacroFn,
        SymKind::Struct,
        SymKind::Union,
        SymKind::Enum,
        SymKind::Typedef,
        SymKind::EnumConst,
        SymKind::Field,
        SymKind::Class,
        SymKind::Namespace,
        SymKind::MacroDecl,
        SymKind::Call,
    ];

    pub fn from_u8(v: u8) -> Option<SymKind> {
        Self::ALL.get(v as usize).copied()
    }

    pub fn is_tag(self) -> bool {
        matches!(
            self,
            SymKind::Struct | SymKind::Union | SymKind::Enum | SymKind::Class
        )
    }

    pub fn is_macro(self) -> bool {
        matches!(self, SymKind::Macro | SymKind::MacroFn)
    }

    pub fn lsp(self) -> lsp_types::SymbolKind {
        use lsp_types::SymbolKind as K;
        match self {
            SymKind::Function => K::FUNCTION,
            SymKind::Variable => K::VARIABLE,
            SymKind::Macro => K::CONSTANT,
            SymKind::MacroFn => K::FUNCTION,
            SymKind::Struct => K::STRUCT,
            SymKind::Union => K::STRUCT,
            SymKind::Enum => K::ENUM,
            SymKind::Typedef => K::TYPE_PARAMETER,
            SymKind::EnumConst => K::ENUM_MEMBER,
            SymKind::Field => K::FIELD,
            SymKind::Class => K::CLASS,
            SymKind::Namespace => K::NAMESPACE,
            SymKind::MacroDecl => K::FUNCTION,
            SymKind::Call => K::FUNCTION,
        }
    }
}

/// String interner: all strings live in one arena; id 0 is the empty string.
#[derive(Clone)]
pub struct Interner {
    arena: Vec<u8>,
    ends: Vec<u32>,
    table: HashTable<u32>,
}

impl Default for Interner {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Interner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Interner({} strings)", self.len())
    }
}

impl Interner {
    pub fn new() -> Self {
        let mut s = Interner {
            arena: Vec::new(),
            ends: vec![0],
            table: HashTable::new(),
        };
        let h = hash_bytes(b"");
        s.table.insert_unique(h, 0, |_| h);
        s
    }

    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ends.len() <= 1
    }

    pub fn resolve(&self, id: u32) -> &[u8] {
        let i = id as usize;
        if i >= self.ends.len() {
            return b"";
        }
        let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        &self.arena[start..self.ends[i] as usize]
    }

    pub fn get(&self, s: &[u8]) -> Option<u32> {
        let h = hash_bytes(s);
        self.table
            .find(h, |&id| Self::res(&self.arena, &self.ends, id) == s)
            .copied()
    }

    fn res<'a>(arena: &'a [u8], ends: &[u32], id: u32) -> &'a [u8] {
        let i = id as usize;
        let start = if i == 0 { 0 } else { ends[i - 1] as usize };
        &arena[start..ends[i] as usize]
    }

    pub fn intern(&mut self, s: &[u8]) -> u32 {
        let h = hash_bytes(s);
        let Interner { arena, ends, table } = self;
        if let Some(&id) = table.find(h, |&id| Self::res(arena, ends, id) == s) {
            return id;
        }
        let id = ends.len() as u32;
        arena.extend_from_slice(s);
        ends.push(arena.len() as u32);
        table.insert_unique(h, id, |&id| hash_bytes(Self::res(arena, ends, id)));
        id
    }

    /// Approximate heap usage in bytes.
    pub fn heap_bytes(&self) -> usize {
        self.arena.capacity() + self.ends.capacity() * 4 + self.table.capacity() * 5
    }

    /// Raw parts, for the cache.
    pub fn parts(&self) -> (&[u8], &[u32]) {
        (&self.arena, &self.ends)
    }

    /// Rebuild from raw parts (validated).
    pub fn from_parts(arena: Vec<u8>, ends: Vec<u32>) -> Option<Self> {
        if ends.first() != Some(&0) {
            return None;
        }
        let mut prev = 0u32;
        for &e in &ends {
            if e < prev || e as usize > arena.len() {
                return None;
            }
            prev = e;
        }
        if prev as usize != arena.len() {
            return None;
        }
        let mut table = HashTable::with_capacity(ends.len());
        for id in 0..ends.len() as u32 {
            let h = hash_bytes(Self::res(&arena, &ends, id));
            table.insert_unique(h, id, |&id| hash_bytes(Self::res(&arena, &ends, id)));
        }
        Some(Interner { arena, ends, table })
    }

    pub fn shrink_to_fit(&mut self) {
        self.arena.shrink_to_fit();
        self.ends.shrink_to_fit();
        let Interner { arena, ends, table } = self;
        table.shrink_to_fit(|&id| hash_bytes(Self::res(arena, ends, id)));
    }
}

/// Bloom filter of the identifiers used in a file (references pre-filter).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bloom {
    pub bits: Box<[u64]>,
}

const BLOOM_K: u64 = 4;

impl Bloom {
    pub fn from_hashes<'a>(hashes: impl ExactSizeIterator<Item = &'a u64>) -> Bloom {
        let n = hashes.len();
        if n == 0 {
            return Bloom::default();
        }
        let words = (n * 10).div_ceil(64).max(1);
        let mut bits = vec![0u64; words].into_boxed_slice();
        let m = (words * 64) as u64;
        for &h in hashes {
            let (a, b) = (h, (h >> 32) | 1);
            for j in 0..BLOOM_K {
                let bit = a.wrapping_add(j.wrapping_mul(b)) % m;
                bits[(bit / 64) as usize] |= 1 << (bit % 64);
            }
        }
        Bloom { bits }
    }

    pub fn may_contain(&self, h: u64) -> bool {
        if self.bits.is_empty() {
            return false;
        }
        let m = (self.bits.len() * 64) as u64;
        let (a, b) = (h, (h >> 32) | 1);
        (0..BLOOM_K).all(|j| {
            let bit = a.wrapping_add(j.wrapping_mul(b)) % m;
            self.bits[(bit / 64) as usize] & (1 << (bit % 64)) != 0
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interner_roundtrip() {
        let mut i = Interner::new();
        let a = i.intern(b"alpha");
        let b = i.intern(b"beta");
        assert_eq!(i.intern(b"alpha"), a);
        assert_ne!(a, b);
        assert_eq!(i.resolve(b), b"beta");
        assert_eq!(i.get(b"gamma"), None);
        assert_eq!(i.get(b""), Some(0));
        for k in 0..10000 {
            i.intern(format!("n{k}").as_bytes());
        }
        assert_eq!(
            i.get(b"n9999").map(|id| i.resolve(id).to_vec()),
            Some(b"n9999".to_vec())
        );
        let (ar, en) = i.parts();
        let j = Interner::from_parts(ar.to_vec(), en.to_vec()).unwrap();
        assert_eq!(j.get(b"n123"), i.get(b"n123"));
        assert!(Interner::from_parts(vec![1, 2], vec![0, 5]).is_none());
    }

    #[test]
    fn bloom_no_false_negatives() {
        let hs: Vec<u64> = (0..1000)
            .map(|k| hash_bytes(format!("id{k}").as_bytes()))
            .collect();
        let b = Bloom::from_hashes(hs.iter());
        assert!(hs.iter().all(|&h| b.may_contain(h)));
        let fp = (0..10000)
            .filter(|k| b.may_contain(hash_bytes(format!("other{k}").as_bytes())))
            .count();
        assert!(fp < 400, "false positives: {fp}");
        assert!(!Bloom::default().may_contain(1));
    }
}
