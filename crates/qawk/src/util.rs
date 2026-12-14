//! Small helpers: hashing, UTF-8 character indexing, stack guard.

use std::hash::{BuildHasherDefault, Hasher};

pub use qregex::bytes::{memchr, memchr2, memmem};

/// FxHash-style hasher (fast, non-cryptographic).
#[derive(Default, Clone, Copy)]
pub struct FxHasher {
    hash: u64,
}

const K: u64 = 0xf135_7aea_2e62_a9c5;

impl FxHasher {
    #[inline]
    fn add(&mut self, w: u64) {
        self.hash = (self.hash.rotate_left(5) ^ w).wrapping_mul(K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for c in &mut chunks {
            let mut b = [0u8; 8];
            b.copy_from_slice(c);
            self.add(u64::from_le_bytes(b));
        }
        let r = chunks.remainder();
        if !r.is_empty() {
            let mut b = [0u8; 8];
            b[..r.len()].copy_from_slice(r);
            self.add(u64::from_le_bytes(b));
        }
    }
    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(i as u64);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.hash.rotate_left(26)
    }
}

pub type FxBuild = BuildHasherDefault<FxHasher>;
pub type FxMap<K, V> = std::collections::HashMap<K, V, FxBuild>;

/// Character model of a string: ASCII, valid UTF-8 (char-indexed), or raw
/// bytes (byte-indexed).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Enc {
    Bytes,
    Utf8,
}

#[inline]
pub fn enc(s: &[u8]) -> Enc {
    if s.is_ascii() || std::str::from_utf8(s).is_err() { Enc::Bytes } else { Enc::Utf8 }
}

/// Number of characters (UTF-8 aware for valid UTF-8, else bytes).
pub fn char_count(s: &[u8]) -> usize {
    match enc(s) {
        Enc::Bytes => s.len(),
        Enc::Utf8 => s.iter().filter(|&&b| (b as i8) >= -0x40).count(),
    }
}

/// Byte offset of character index `ci` (clamped to the end).
pub fn char_to_byte(s: &[u8], e: Enc, ci: usize) -> usize {
    match e {
        Enc::Bytes => ci.min(s.len()),
        Enc::Utf8 => {
            let mut n = 0;
            for (i, &b) in s.iter().enumerate() {
                if (b as i8) >= -0x40 {
                    if n == ci {
                        return i;
                    }
                    n += 1;
                }
            }
            s.len()
        }
    }
}

/// Character index of byte offset `bi`.
pub fn byte_to_char(s: &[u8], e: Enc, bi: usize) -> usize {
    match e {
        Enc::Bytes => bi,
        Enc::Utf8 => s[..bi.min(s.len())].iter().filter(|&&b| (b as i8) >= -0x40).count(),
    }
}

/// Length in bytes of the character starting at `s[i]`.
#[inline]
pub fn char_len_at(s: &[u8], i: usize) -> usize {
    if i < s.len() && s[i] < 0x80 { 1 } else { qregex::char_len_at(s, i) }
}

pub fn push_utf8(out: &mut Vec<u8>, c: u32) {
    match char::from_u32(c) {
        Some(ch) => {
            let mut b = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut b).as_bytes());
        }
        None => out.push(c as u8),
    }
}

/// Guards against native stack overflow in deep recursion.
pub struct StackGuard {
    low: usize,
}

#[cfg(windows)]
mod win {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
    }
}

impl StackGuard {
    pub fn new() -> StackGuard {
        let here = Self::sp();
        #[cfg(windows)]
        {
            let mut lo = 0usize;
            let mut hi = 0usize;
            // SAFETY: plain out-parameters.
            unsafe { win::GetCurrentThreadStackLimits(&mut lo, &mut hi) };
            if lo != 0 && lo < here {
                return StackGuard { low: lo + 192 * 1024 };
            }
        }
        StackGuard { low: here.saturating_sub(768 * 1024) }
    }
    #[inline(always)]
    fn sp() -> usize {
        let x = 0u8;
        std::hint::black_box(&x) as *const u8 as usize
    }
    #[inline]
    pub fn ok(&self) -> bool {
        Self::sp() > self.low
    }
}
