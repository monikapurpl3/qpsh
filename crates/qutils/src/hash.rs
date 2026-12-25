//! Checksum applets: md5sum sha1sum sha224sum sha256sum sha384sum
//! sha512sum b2sum — hash implementations included (SHA-NI accelerated
//! SHA-256 when available).

use std::io::{self, BufWriter, Read, Write};

use crate::cat::open_in;
use crate::common::*;
use qcore::stream::{self, Error};
use qcore::Ctx;

pub const APPLETS: &[(&str, Applet)] = &[
    ("md5sum", md5sum),
    ("sha1sum", sha1sum),
    ("sha224sum", sha224sum),
    ("sha256sum", sha256sum),
    ("sha384sum", sha384sum),
    ("sha512sum", sha512sum),
    ("b2sum", b2sum),
];

// ===========================================================================
// Digest plumbing
// ===========================================================================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Algo {
    Md5,
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
    /// Output length in bytes (1..=64).
    Blake2b(usize),
}

pub trait Digest {
    fn update(&mut self, data: &[u8]);
    fn finish(self: Box<Self>) -> Vec<u8>;
}

impl Algo {
    pub fn hasher(self) -> Box<dyn Digest> {
        match self {
            Algo::Md5 => Box::new(Buffered::<Md5>::default()),
            Algo::Sha1 => Box::new(Buffered::<Sha1>::default()),
            Algo::Sha224 => Box::new(Buffered { core: Sha256::new224(), ..Default::default() }),
            Algo::Sha256 => Box::new(Buffered::<Sha256>::default()),
            Algo::Sha384 => Box::new(Buffered { core: Sha512::new384(), ..Default::default() }),
            Algo::Sha512 => Box::new(Buffered::<Sha512>::default()),
            Algo::Blake2b(n) => Box::new(Blake2b::new(n)),
        }
    }
    /// Digest size in bytes.
    pub fn size(self) -> usize {
        match self {
            Algo::Md5 => 16,
            Algo::Sha1 => 20,
            Algo::Sha224 => 28,
            Algo::Sha256 => 32,
            Algo::Sha384 => 48,
            Algo::Sha512 => 64,
            Algo::Blake2b(n) => n,
        }
    }
    /// Name used in `--tag` output and messages.
    pub fn tag(self) -> String {
        match self {
            Algo::Md5 => "MD5".into(),
            Algo::Sha1 => "SHA1".into(),
            Algo::Sha224 => "SHA224".into(),
            Algo::Sha256 => "SHA256".into(),
            Algo::Sha384 => "SHA384".into(),
            Algo::Sha512 => "SHA512".into(),
            Algo::Blake2b(64) => "BLAKE2b".into(),
            Algo::Blake2b(n) => format!("BLAKE2b-{}", n * 8),
        }
    }
    fn base_name(self) -> &'static str {
        match self {
            Algo::Md5 => "MD5",
            Algo::Sha1 => "SHA1",
            Algo::Sha224 => "SHA224",
            Algo::Sha256 => "SHA256",
            Algo::Sha384 => "SHA384",
            Algo::Sha512 => "SHA512",
            Algo::Blake2b(_) => "BLAKE2b",
        }
    }
}

/// One-shot digest.
pub fn digest(algo: Algo, data: &[u8]) -> Vec<u8> {
    let mut h = algo.hasher();
    h.update(data);
    h.finish()
}

pub fn hex(d: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(d.len() * 2);
    for &b in d {
        s.push(H[(b >> 4) as usize] as char);
        s.push(H[(b & 15) as usize] as char);
    }
    s
}

/// Merkle–Damgård block function.
trait BlockFn: Default {
    const BLOCK: usize;
    /// Length field size in bytes (8 or 16) and endianness.
    const LEN_BYTES: usize;
    const BIG_ENDIAN: bool;
    fn blocks(&mut self, data: &[u8]);
    fn output(&self) -> Vec<u8>;
}

struct Buffered<T: BlockFn> {
    core: T,
    buf: [u8; 128],
    blen: usize,
    len: u128,
}

impl<T: BlockFn> Default for Buffered<T> {
    fn default() -> Self {
        Buffered { core: T::default(), buf: [0; 128], blen: 0, len: 0 }
    }
}

impl<T: BlockFn> Digest for Buffered<T> {
    fn update(&mut self, mut data: &[u8]) {
        let b = T::BLOCK;
        self.len += data.len() as u128;
        if self.blen > 0 {
            let take = (b - self.blen).min(data.len());
            self.buf[self.blen..self.blen + take].copy_from_slice(&data[..take]);
            self.blen += take;
            data = &data[take..];
            if self.blen < b {
                return;
            }
            let blk = self.buf;
            self.core.blocks(&blk[..b]);
            self.blen = 0;
        }
        let full = data.len() / b * b;
        if full > 0 {
            self.core.blocks(&data[..full]);
        }
        let rest = &data[full..];
        self.buf[..rest.len()].copy_from_slice(rest);
        self.blen = rest.len();
    }

    fn finish(mut self: Box<Self>) -> Vec<u8> {
        let b = T::BLOCK;
        let bits = self.len.wrapping_mul(8);
        let mut tail = [0u8; 256];
        tail[..self.blen].copy_from_slice(&self.buf[..self.blen]);
        tail[self.blen] = 0x80;
        let total = if self.blen + 1 + T::LEN_BYTES <= b { b } else { 2 * b };
        let lb: [u8; 16] = if T::BIG_ENDIAN { bits.to_be_bytes() } else { bits.to_le_bytes() };
        if T::BIG_ENDIAN {
            tail[total - T::LEN_BYTES..total].copy_from_slice(&lb[16 - T::LEN_BYTES..]);
        } else {
            tail[total - T::LEN_BYTES..total].copy_from_slice(&lb[..T::LEN_BYTES]);
        }
        self.core.blocks(&tail[..total]);
        self.core.output()
    }
}

// ===========================================================================
// MD5
// ===========================================================================

struct Md5 {
    s: [u32; 4],
}

impl Default for Md5 {
    fn default() -> Self {
        Md5 { s: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476] }
    }
}

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501, 0x698098d8, 0x8b44f7af,
    0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa,
    0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8,
    0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244, 0x432aff97,
    0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1, 0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
    0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

/// The same value, computed before what follows: the compiler would put
/// sums in another order, and MD5 and SHA-512 are slower that way (MD5 by a
/// quarter).
macro_rules! hold {
    ($x:expr, $reg:literal) => {{
        #[allow(unused_mut)]
        let mut x = $x;
        // SAFETY: no instruction, only a comment that names the register.
        #[cfg(target_arch = "x86_64")]
        unsafe {
            std::arch::asm!($reg, inout(reg) x, options(pure, nomem, nostack, preserves_flags))
        };
        x
    }};
}

impl BlockFn for Md5 {
    const BLOCK: usize = 64;
    const LEN_BYTES: usize = 8;
    const BIG_ENDIAN: bool = false;
    fn blocks(&mut self, data: &[u8]) {
        for blk in data.chunks_exact(64) {
            let mut m = [0u32; 16];
            for (i, w) in m.iter_mut().enumerate() {
                *w = u32::from_le_bytes([blk[4 * i], blk[4 * i + 1], blk[4 * i + 2], blk[4 * i + 3]]);
            }
            let [mut a, mut b, mut c, mut d] = self.s;
            // Each step waits for the one before: what doesn't need its
            // result (`b`) is added first.
            macro_rules! step {
                ($f:ident, $a:ident, $b:ident, $c:ident, $d:ident, $i:expr, $g:expr, $r:expr) => {
                    let t = hold!($a.wrapping_add(MD5_K[$i]).wrapping_add(m[$g % 16]), "/* {0:e} */");
                    $a = $f!(t, $b, $c, $d).rotate_left($r).wrapping_add($b);
                };
            }
            macro_rules! four {
                ($f:ident, $i:expr, $mul:expr, $add:expr, $r:expr) => {
                    step!($f, a, b, c, d, $i, $mul * $i + $add, $r[0]);
                    step!($f, d, a, b, c, $i + 1, $mul * ($i + 1) + $add, $r[1]);
                    step!($f, c, d, a, b, $i + 2, $mul * ($i + 2) + $add, $r[2]);
                    step!($f, b, c, d, a, $i + 3, $mul * ($i + 3) + $add, $r[3]);
                };
            }
            macro_rules! round {
                ($f:ident, $i:expr, $mul:expr, $add:expr, $r:expr) => {
                    four!($f, $i, $mul, $add, $r);
                    four!($f, $i + 4, $mul, $add, $r);
                    four!($f, $i + 8, $mul, $add, $r);
                    four!($f, $i + 12, $mul, $add, $r);
                };
            }
            macro_rules! f {
                ($t:expr, $b:expr, $c:expr, $d:expr) => {
                    $t.wrapping_add($d ^ ($b & ($c ^ $d)))
                };
            }
            // (The halves have no bits in common, so they can be added.)
            macro_rules! g {
                ($t:expr, $b:expr, $c:expr, $d:expr) => {
                    hold!($t.wrapping_add($c & !$d), "/* {0:e} */").wrapping_add($b & $d)
                };
            }
            macro_rules! h {
                ($t:expr, $b:expr, $c:expr, $d:expr) => {
                    $t.wrapping_add($b ^ ($c ^ $d))
                };
            }
            macro_rules! i {
                ($t:expr, $b:expr, $c:expr, $d:expr) => {
                    $t.wrapping_add($c ^ ($b | !$d))
                };
            }
            round!(f, 0, 1, 0, [7, 12, 17, 22]);
            round!(g, 16, 5, 1, [5, 9, 14, 20]);
            round!(h, 32, 3, 5, [4, 11, 16, 23]);
            round!(i, 48, 7, 0, [6, 10, 15, 21]);
            self.s[0] = self.s[0].wrapping_add(a);
            self.s[1] = self.s[1].wrapping_add(b);
            self.s[2] = self.s[2].wrapping_add(c);
            self.s[3] = self.s[3].wrapping_add(d);
        }
    }
    fn output(&self) -> Vec<u8> {
        self.s.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
}

// ===========================================================================
// SHA-1
// ===========================================================================

struct Sha1 {
    s: [u32; 5],
}

impl Default for Sha1 {
    fn default() -> Self {
        Sha1 { s: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0] }
    }
}

impl BlockFn for Sha1 {
    const BLOCK: usize = 64;
    const LEN_BYTES: usize = 8;
    const BIG_ENDIAN: bool = true;
    fn blocks(&mut self, data: &[u8]) {
        #[cfg(target_arch = "x86_64")]
        if sha_ni_available() {
            // SAFETY: the features were just checked; `data` is whole blocks.
            return unsafe { sha1_ni(&mut self.s, data) };
        }
        let mut w = [0u32; 80];
        for blk in data.chunks_exact(64) {
            for i in 0..16 {
                w[i] = u32::from_be_bytes([blk[4 * i], blk[4 * i + 1], blk[4 * i + 2], blk[4 * i + 3]]);
            }
            for i in 16..80 {
                w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
            }
            let [mut a, mut b, mut c, mut d, mut e] = self.s;
            for (i, &wi) in w.iter().enumerate() {
                let (f, k) = match i / 20 {
                    0 => ((b & c) | (!b & d), 0x5A827999),
                    1 => (b ^ c ^ d, 0x6ED9EBA1),
                    2 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                    _ => (b ^ c ^ d, 0xCA62C1D6u32),
                };
                let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
                e = d;
                d = c;
                c = b.rotate_left(30);
                b = a;
                a = t;
            }
            self.s[0] = self.s[0].wrapping_add(a);
            self.s[1] = self.s[1].wrapping_add(b);
            self.s[2] = self.s[2].wrapping_add(c);
            self.s[3] = self.s[3].wrapping_add(d);
            self.s[4] = self.s[4].wrapping_add(e);
        }
    }
    fn output(&self) -> Vec<u8> {
        self.s.iter().flat_map(|w| w.to_be_bytes()).collect()
    }
}

/// SHA-1 compression with the x86 SHA extensions.
///
/// # Safety
/// The CPU must support SHA, SSSE3 and SSE4.1; `data.len()` must be a
/// multiple of 64.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sha,sse2,ssse3,sse4.1")]
unsafe fn sha1_ni(state: &mut [u32; 5], data: &[u8]) {
    use std::arch::x86_64::*;
    let mask = _mm_set_epi64x(0x00010203_04050607, 0x08090a0b_0c0d0e0f);
    // SAFETY: unaligned loads/stores on valid arrays/slices; feature gate
    // guaranteed by the caller.
    unsafe {
        let mut abcd = _mm_shuffle_epi32(_mm_loadu_si128(state.as_ptr() as *const __m128i), 0x1B);
        let mut e0 = _mm_set_epi32(state[4] as i32, 0, 0, 0);
        for blk in data.chunks_exact(64) {
            let (abcd_save, e_save) = (abcd, e0);
            let p = blk.as_ptr() as *const __m128i;
            let mut w = [_mm_setzero_si128(); 4];
            for (i, w) in w.iter_mut().enumerate() {
                *w = _mm_shuffle_epi8(_mm_loadu_si128(p.add(i)), mask);
            }
            let mut e = _mm_add_epi32(e0, w[0]);
            // Four rounds, then `e` for the next four.
            macro_rules! rounds {
                ($f:literal, $($i:literal)*) => { $(
                    let before = abcd;
                    abcd = _mm_sha1rnds4_epu32(abcd, e, $f);
                    if $i < 19 {
                        let n = $i + 1;
                        if n >= 4 {
                            let x = _mm_xor_si128(_mm_sha1msg1_epu32(w[n % 4], w[(n + 1) % 4]), w[(n + 2) % 4]);
                            w[n % 4] = _mm_sha1msg2_epu32(x, w[(n + 3) % 4]);
                        }
                        e = _mm_sha1nexte_epu32(before, w[n % 4]);
                    } else {
                        e = before;
                    }
                )* };
            }
            rounds!(0, 0 1 2 3 4);
            rounds!(1, 5 6 7 8 9);
            rounds!(2, 10 11 12 13 14);
            rounds!(3, 15 16 17 18 19);
            e0 = _mm_sha1nexte_epu32(e, e_save);
            abcd = _mm_add_epi32(abcd, abcd_save);
        }
        _mm_storeu_si128(state.as_mut_ptr() as *mut __m128i, _mm_shuffle_epi32(abcd, 0x1B));
        state[4] = _mm_extract_epi32(e0, 3) as u32;
    }
}

// ===========================================================================
// SHA-224 / SHA-256
// ===========================================================================

const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01,
    0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc,
    0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
    0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08,
    0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
    0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256 {
    s: [u32; 8],
    out_words: usize,
    ni: bool,
}

impl Default for Sha256 {
    fn default() -> Self {
        Sha256 {
            s: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19],
            out_words: 8,
            ni: sha_ni_available(),
        }
    }
}

impl Sha256 {
    fn new224() -> Self {
        Sha256 {
            s: [0xc1059ed8, 0x367cd507, 0x3070dd17, 0xf70e5939, 0xffc00b31, 0x68581511, 0x64f98fa7, 0xbefa4fa4],
            out_words: 7,
            ni: sha_ni_available(),
        }
    }
}

fn sha_ni_available() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        is_x86_feature_detected!("sha") && is_x86_feature_detected!("sse4.1") && is_x86_feature_detected!("ssse3")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

fn sha256_scalar(s: &mut [u32; 8], data: &[u8]) {
    let mut w = [0u32; 64];
    for blk in data.chunks_exact(64) {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([blk[4 * i], blk[4 * i + 1], blk[4 * i + 2], blk[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *s;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K256[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, v) in s.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *x = x.wrapping_add(v);
        }
    }
}

/// SHA-256 compression with the x86 SHA extensions.
///
/// # Safety
/// The CPU must support SHA, SSSE3 and SSE4.1; `data.len()` must be a
/// multiple of 64.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sha,sse2,ssse3,sse4.1")]
unsafe fn sha256_ni(state: &mut [u32; 8], data: &[u8]) {
    use std::arch::x86_64::*;
    let mask = _mm_set_epi64x(0x0c0d0e0f_08090a0b, 0x04050607_00010203);
    // SAFETY: unaligned loads/stores on valid arrays/slices; feature gate
    // guaranteed by the caller.
    unsafe {
        let mut tmp = _mm_loadu_si128(state.as_ptr() as *const __m128i);
        let mut state1 = _mm_loadu_si128(state.as_ptr().add(4) as *const __m128i);
        tmp = _mm_shuffle_epi32(tmp, 0xB1); // CDAB
        state1 = _mm_shuffle_epi32(state1, 0x1B); // EFGH
        let mut state0 = _mm_alignr_epi8(tmp, state1, 8); // ABEF
        state1 = _mm_blend_epi16(state1, tmp, 0xF0); // CDGH

        for blk in data.chunks_exact(64) {
            let abef_save = state0;
            let cdgh_save = state1;
            let p = blk.as_ptr();
            let mut w = [_mm_setzero_si128(); 4];
            for i in 0..16 {
                let wi = if i < 4 {
                    _mm_shuffle_epi8(_mm_loadu_si128(p.add(16 * i) as *const __m128i), mask)
                } else {
                    let x0 = w[i % 4];
                    let x1 = w[(i + 1) % 4];
                    let x2 = w[(i + 2) % 4];
                    let x3 = w[(i + 3) % 4];
                    let t = _mm_add_epi32(_mm_sha256msg1_epu32(x0, x1), _mm_alignr_epi8(x3, x2, 4));
                    _mm_sha256msg2_epu32(t, x3)
                };
                w[i % 4] = wi;
                let k = _mm_loadu_si128(K256.as_ptr().add(4 * i) as *const __m128i);
                let wk = _mm_add_epi32(wi, k);
                state1 = _mm_sha256rnds2_epu32(state1, state0, wk);
                state0 = _mm_sha256rnds2_epu32(state0, state1, _mm_shuffle_epi32(wk, 0x0E));
            }
            state0 = _mm_add_epi32(state0, abef_save);
            state1 = _mm_add_epi32(state1, cdgh_save);
        }

        tmp = _mm_shuffle_epi32(state0, 0x1B); // FEBA
        state1 = _mm_shuffle_epi32(state1, 0xB1); // DCHG
        state0 = _mm_blend_epi16(tmp, state1, 0xF0); // DCBA
        state1 = _mm_alignr_epi8(state1, tmp, 8); // ABEF -> HGFE
        _mm_storeu_si128(state.as_mut_ptr() as *mut __m128i, state0);
        _mm_storeu_si128(state.as_mut_ptr().add(4) as *mut __m128i, state1);
    }
}

impl BlockFn for Sha256 {
    const BLOCK: usize = 64;
    const LEN_BYTES: usize = 8;
    const BIG_ENDIAN: bool = true;
    fn blocks(&mut self, data: &[u8]) {
        #[cfg(target_arch = "x86_64")]
        if self.ni {
            // SAFETY: feature support checked at construction; data is a
            // whole number of blocks.
            unsafe { sha256_ni(&mut self.s, data) };
            return;
        }
        sha256_scalar(&mut self.s, data);
    }
    fn output(&self) -> Vec<u8> {
        self.s[..self.out_words].iter().flat_map(|w| w.to_be_bytes()).collect()
    }
}

// ===========================================================================
// SHA-384 / SHA-512
// ===========================================================================

const K512: [u64; 80] = [
    0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc, 0x3956c25bf348b538, 0x59f111f1b605d019,
    0x923f82a4af194f9b, 0xab1c5ed5da6d8118, 0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694, 0xe49b69c19ef14ad2, 0xefbe4786384f25e3,
    0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65, 0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
    0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4, 0xc6e00bf33da88fc2, 0xd5a79147930aa725,
    0x06ca6351e003826f, 0x142929670a0e6e70, 0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
    0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b, 0xa2bfe8a14cf10364, 0xa81a664bbc423001,
    0xc24b8b70d0f89791, 0xc76c51a30654be30, 0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8, 0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb,
    0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3, 0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
    0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b, 0xca273eceea26619c, 0xd186b8c721c0c207,
    0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178, 0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
    0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c, 0x4cc5d4becb3e42b6, 0x597f299cfc657e2a,
    0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
];

const IV512: [u64; 8] = [
    0x6a09e667f3bcc908,
    0xbb67ae8584caa73b,
    0x3c6ef372fe94f82b,
    0xa54ff53a5f1d36f1,
    0x510e527fade682d1,
    0x9b05688c2b3e6c1f,
    0x1f83d9abfb41bd6b,
    0x5be0cd19137e2179,
];

struct Sha512 {
    s: [u64; 8],
    out_words: usize,
}

impl Default for Sha512 {
    fn default() -> Self {
        Sha512 { s: IV512, out_words: 8 }
    }
}

impl Sha512 {
    fn new384() -> Self {
        Sha512 {
            s: [
                0xcbbb9d5dc1059ed8,
                0x629a292a367cd507,
                0x9159015a3070dd17,
                0x152fecd8f70e5939,
                0x67332667ffc00b31,
                0x8eb44a8768581511,
                0xdb0c2e0d64f98fa7,
                0x47b5481dbefa4fa4,
            ],
            out_words: 6,
        }
    }
}

impl BlockFn for Sha512 {
    const BLOCK: usize = 128;
    const LEN_BYTES: usize = 16;
    const BIG_ENDIAN: bool = true;
    fn blocks(&mut self, data: &[u8]) {
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.s;
        for blk in data.chunks_exact(128) {
            let before = [a, b, c, d, e, f, g, h];
            let mut w = [0u64; 16];
            for (w, b) in w.iter_mut().zip(blk.chunks_exact(8)) {
                *w = u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
            }
            for k in K512.chunks_exact(16).enumerate() {
                // The names move round instead of the values.
                macro_rules! round {
                    ($a:ident $b:ident $c:ident $d:ident $e:ident $f:ident $g:ident $h:ident, $i:literal) => {
                        if k.0 > 0 {
                            let (x, y) = (w[($i + 1) % 16], w[($i + 14) % 16]);
                            w[$i] = w[$i]
                                .wrapping_add(w[($i + 9) % 16])
                                .wrapping_add(x.rotate_right(1) ^ x.rotate_right(8) ^ (x >> 7))
                                .wrapping_add(y.rotate_right(19) ^ y.rotate_right(61) ^ (y >> 6));
                        }
                        let t = $h.wrapping_add(k.1[$i]).wrapping_add(w[$i]);
                        let t = hold!(t.wrapping_add($g ^ ($e & ($f ^ $g))), "/* {0} */");
                        let t = t.wrapping_add($e.rotate_right(14) ^ $e.rotate_right(18) ^ $e.rotate_right(41));
                        $d = $d.wrapping_add(t);
                        let s = $a.rotate_right(28) ^ $a.rotate_right(34) ^ $a.rotate_right(39);
                        $h = t.wrapping_add(($a & $b) | ($c & ($a | $b))).wrapping_add(s);
                    };
                }
                round!(a b c d e f g h, 0);
                round!(h a b c d e f g, 1);
                round!(g h a b c d e f, 2);
                round!(f g h a b c d e, 3);
                round!(e f g h a b c d, 4);
                round!(d e f g h a b c, 5);
                round!(c d e f g h a b, 6);
                round!(b c d e f g h a, 7);
                round!(a b c d e f g h, 8);
                round!(h a b c d e f g, 9);
                round!(g h a b c d e f, 10);
                round!(f g h a b c d e, 11);
                round!(e f g h a b c d, 12);
                round!(d e f g h a b c, 13);
                round!(c d e f g h a b, 14);
                round!(b c d e f g h a, 15);
            }
            for (x, v) in [&mut a, &mut b, &mut c, &mut d, &mut e, &mut f, &mut g, &mut h].into_iter().zip(before) {
                *x = x.wrapping_add(v);
            }
        }
        self.s = [a, b, c, d, e, f, g, h];
    }
    fn output(&self) -> Vec<u8> {
        self.s[..self.out_words].iter().flat_map(|w| w.to_be_bytes()).collect()
    }
}

// ===========================================================================
// BLAKE2b
// ===========================================================================

const SIGMA: [[usize; 16]; 10] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];

struct Blake2b {
    h: [u64; 8],
    t: u128,
    buf: [u8; 128],
    blen: usize,
    outlen: usize,
}

impl Blake2b {
    fn new(outlen: usize) -> Self {
        let outlen = outlen.clamp(1, 64);
        let mut h = IV512;
        h[0] ^= 0x0101_0000 ^ outlen as u64;
        Blake2b { h, t: 0, buf: [0; 128], blen: 0, outlen }
    }

    #[inline(always)]
    fn g(v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize, x: u64, y: u64) {
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
        v[d] = (v[d] ^ v[a]).rotate_right(32);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(24);
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
        v[d] = (v[d] ^ v[a]).rotate_right(16);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(63);
    }

    fn compress(&mut self, blk: &[u8], last: bool) {
        let mut m = [0u64; 16];
        for (i, mi) in m.iter_mut().enumerate() {
            let mut b = [0u8; 8];
            b.copy_from_slice(&blk[8 * i..8 * i + 8]);
            *mi = u64::from_le_bytes(b);
        }
        let mut v = [0u64; 16];
        v[..8].copy_from_slice(&self.h);
        v[8..].copy_from_slice(&IV512);
        v[12] ^= self.t as u64;
        v[13] ^= (self.t >> 64) as u64;
        if last {
            v[14] = !v[14];
        }
        for r in 0..12 {
            let s = &SIGMA[r % 10];
            Self::g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
            Self::g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
            Self::g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
            Self::g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
            Self::g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
            Self::g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
            Self::g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
            Self::g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
        }
        for i in 0..8 {
            self.h[i] ^= v[i] ^ v[i + 8];
        }
    }
}

impl Digest for Blake2b {
    fn update(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            if self.blen == 128 {
                self.t += 128;
                let blk = self.buf;
                self.compress(&blk, false);
                self.blen = 0;
            }
            if self.blen == 0 && data.len() > 128 {
                // Compress whole blocks directly, keeping the last for finish.
                let n = (data.len() - 1) / 128;
                for i in 0..n {
                    self.t += 128;
                    self.compress(&data[i * 128..(i + 1) * 128], false);
                }
                data = &data[n * 128..];
                continue;
            }
            let take = (128 - self.blen).min(data.len());
            self.buf[self.blen..self.blen + take].copy_from_slice(&data[..take]);
            self.blen += take;
            data = &data[take..];
        }
    }

    fn finish(mut self: Box<Self>) -> Vec<u8> {
        self.t += self.blen as u128;
        for b in self.buf[self.blen..].iter_mut() {
            *b = 0;
        }
        let blk = self.buf;
        self.compress(&blk, true);
        let mut out: Vec<u8> = self.h.iter().flat_map(|w| w.to_le_bytes()).collect();
        out.truncate(self.outlen);
        out
    }
}

// ===========================================================================
// Applets
// ===========================================================================

pub fn md5sum(args: &[String], ctx: &mut Ctx) -> i32 {
    hashsum(args, ctx, "md5sum", Algo::Md5)
}
pub fn sha1sum(args: &[String], ctx: &mut Ctx) -> i32 {
    hashsum(args, ctx, "sha1sum", Algo::Sha1)
}
pub fn sha224sum(args: &[String], ctx: &mut Ctx) -> i32 {
    hashsum(args, ctx, "sha224sum", Algo::Sha224)
}
pub fn sha256sum(args: &[String], ctx: &mut Ctx) -> i32 {
    hashsum(args, ctx, "sha256sum", Algo::Sha256)
}
pub fn sha384sum(args: &[String], ctx: &mut Ctx) -> i32 {
    hashsum(args, ctx, "sha384sum", Algo::Sha384)
}
pub fn sha512sum(args: &[String], ctx: &mut Ctx) -> i32 {
    hashsum(args, ctx, "sha512sum", Algo::Sha512)
}
pub fn b2sum(args: &[String], ctx: &mut Ctx) -> i32 {
    hashsum(args, ctx, "b2sum", Algo::Blake2b(64))
}

enum HashErr {
    Io(io::Error),
    Int,
}

fn hash_reader(r: &mut (dyn Read + Send), algo: Algo) -> Result<Vec<u8>, HashErr> {
    let mut h = algo.hasher();
    let r = stream::pieces(r, &mut |b| {
        h.update(b);
        Ok(())
    });
    match r {
        Ok(()) => Ok(h.finish()),
        Err(Error::Read(e) | Error::Write(e)) => Err(HashErr::Io(e)),
        Err(Error::Data(_)) => Err(HashErr::Int),
    }
}

/// GNU file name escaping: returns (needs_backslash_prefix, escaped).
fn escape_name(name: &str) -> (bool, String) {
    if !name.contains(['\\', '\n', '\r']) {
        return (false, name.to_string());
    }
    let mut s = String::with_capacity(name.len() + 4);
    for c in name.chars() {
        match c {
            '\\' => s.push_str("\\\\"),
            '\n' => s.push_str("\\n"),
            '\r' => s.push_str("\\r"),
            c => s.push(c),
        }
    }
    (true, s)
}

fn unescape_name(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next()? {
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                _ => return None,
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

const HASH_USAGE: &str = "Usage: PROG [OPTION]... [FILE]...
Print or check ALGO checksums.

With no FILE, or when FILE is -, read standard input.
  -b, --binary          read in binary mode
  -c, --check           read checksums from the FILEs and check them
      --tag             create a BSD-style checksum
  -t, --text            read in text mode (default)
  -z, --zero            end each output line with NUL, not newline,
                          and disable file name escaping

The following five options are useful only when verifying checksums:
      --ignore-missing  don't fail or report status for missing files
      --quiet           don't print OK for each successfully verified file
      --status          don't output anything, status code shows success
      --strict          exit non-zero for improperly formatted checksum lines
  -w, --warn            warn about improperly formatted checksum lines
";

pub fn hashsum(args: &[String], ctx: &mut Ctx, prog: &str, mut algo: Algo) -> i32 {
    const TAG: char = '\u{E001}';
    const IGN: char = '\u{E002}';
    const QUIET: char = '\u{E003}';
    const STATUS: char = '\u{E004}';
    const STRICT: char = '\u{E005}';
    const UNTAG: char = '\u{E006}';
    use HasArg::{No, Req};
    const LONG: &[LongOpt] = &[
        lo("binary", No, 'b'),
        lo("check", No, 'c'),
        lo("tag", No, TAG),
        lo("untagged", No, UNTAG),
        lo("text", No, 't'),
        lo("zero", No, 'z'),
        lo("ignore-missing", No, IGN),
        lo("quiet", No, QUIET),
        lo("status", No, STATUS),
        lo("strict", No, STRICT),
        lo("warn", No, 'w'),
        lo("length", Req, 'l'),
    ];
    let is_b2 = matches!(algo, Algo::Blake2b(_));
    let short = if is_b2 { "bctwzl:" } else { "bctwz" };
    let (mut binary, mut text, mut check, mut tag, mut zero) = (false, false, false, false, false);
    let (mut ign, mut quiet, mut status_only, mut strict, mut warn) = (false, false, false, false, false);
    let mut g = Getopt::new(args, short, LONG);
    while let Some(r) = g.next() {
        match r {
            Err(e) => {
                usage_err(ctx.stderr, prog, e);
                return 1;
            }
            Ok((c, v)) => match c {
                'b' => binary = true,
                't' => text = true,
                'c' => check = true,
                TAG => tag = true,
                UNTAG => tag = false,
                'z' => zero = true,
                IGN => ign = true,
                QUIET => quiet = true,
                STATUS => status_only = true,
                STRICT => strict = true,
                'w' => warn = true,
                'l' if is_b2 => {
                    let s = v.unwrap_or_default();
                    match s.parse::<usize>() {
                        Ok(n) if n % 8 != 0 => {
                            err(ctx.stderr, prog, format!("invalid length: {}", squote(&s)));
                            err(ctx.stderr, prog, "length is not a multiple of 8");
                            return 1;
                        }
                        Ok(n) if n <= 512 => algo = Algo::Blake2b(if n == 0 { 64 } else { n / 8 }),
                        Ok(_) => {
                            err(ctx.stderr, prog, format!("invalid length: {}", squote(&s)));
                            err(ctx.stderr, prog, "maximum digest length for 'BLAKE2b' is 512 bits");
                            return 1;
                        }
                        Err(_) => {
                            err(ctx.stderr, prog, format!("invalid length: {}", squote(&s)));
                            return 1;
                        }
                    }
                }
                HELP => {
                    let algo_name = algo.base_name();
                    return help(ctx.stdout, &HASH_USAGE.replace("PROG", prog).replace("ALGO", algo_name));
                }
                VERSION_OPT => return version(ctx.stdout, prog),
                _ => {}
            },
        }
    }
    if check {
        if tag {
            usage_err(ctx.stderr, prog, "the --tag option is meaningless when verifying checksums");
            return 1;
        }
        if binary || text {
            usage_err(ctx.stderr, prog, "the --binary and --text options are meaningless when verifying checksums");
            return 1;
        }
    } else {
        let only = [(ign, "--ignore-missing"), (quiet, "--quiet"), (status_only, "--status"), (strict, "--strict"), (warn, "--warn")];
        if let Some((_, name)) = only.iter().find(|(f, _)| *f) {
            usage_err(ctx.stderr, prog, format!("the {name} option is meaningful only when verifying checksums"));
            return 1;
        }
        if tag && binary {
            // GNU: --tag with --binary is allowed but ignored for output.
        }
    }
    let mut files = g.operands();
    if files.is_empty() {
        files.push("-".into());
    }
    if check {
        let co = CheckOpts { ign, quiet, status_only, strict, warn };
        return check_files(&files, ctx, prog, algo, &co);
    }
    let mut status = 0;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    for f in &files {
        let mut src = match open_in(&mut *ctx.stdin, ctx.cwd, f) {
            Ok(s) => s,
            Err(e) => {
                file_err(ctx.stderr, prog, f, &e);
                status = 1;
                continue;
            }
        };
        let d = match hash_reader(&mut src, algo) {
            Ok(d) => d,
            Err(HashErr::Int) => {
                let _ = out.flush();
                return 130;
            }
            Err(HashErr::Io(e)) => {
                file_err(ctx.stderr, prog, f, &e);
                status = 1;
                continue;
            }
        };
        let (esc, name) = if zero { (false, f.clone()) } else { escape_name(f) };
        let pre = if esc { "\\" } else { "" };
        let end = if zero { '\0' } else { '\n' };
        let line = if tag {
            format!("{pre}{} ({name}) = {}{end}", algo.tag(), hex(&d))
        } else {
            format!("{pre}{} {}{name}{end}", hex(&d), if binary { '*' } else { ' ' })
        };
        if let Err(e) = out.write_all(line.as_bytes()) {
            return write_failed(ctx.stderr, prog, &e);
        }
    }
    if let Err(e) = out.flush() {
        return write_failed(ctx.stderr, prog, &e);
    }
    status
}

struct CheckOpts {
    ign: bool,
    quiet: bool,
    status_only: bool,
    strict: bool,
    warn: bool,
}

/// Parse one checksum line → (expected digest hex, file name, algo).
fn parse_check_line(line: &str, algo: Algo) -> Option<(String, String, Algo)> {
    let (escaped, line) = match line.strip_prefix('\\') {
        Some(r) => (true, r),
        None => (false, line),
    };
    let fix = |n: &str| -> Option<String> { if escaped { unescape_name(n) } else { Some(n.to_string()) } };
    let is_hex = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit());
    // BSD style: ALGO (NAME) = HEX
    let base = algo.base_name();
    if let Some(rest) = line.strip_prefix(base) {
        let mut a = algo;
        let mut rest = rest;
        if let Algo::Blake2b(_) = algo {
            if let Some(r) = rest.strip_prefix('-') {
                let e = r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len());
                let bits: usize = r[..e].parse().ok()?;
                if bits == 0 || bits % 8 != 0 || bits > 512 {
                    return None;
                }
                a = Algo::Blake2b(bits / 8);
                rest = &r[e..];
            } else {
                a = Algo::Blake2b(64);
            }
        }
        if let Some(r) = rest.strip_prefix(" (") {
            if let Some(p) = r.rfind(") = ") {
                let name = &r[..p];
                let h = &r[p + 4..];
                if h.len() == a.size() * 2 && is_hex(h) {
                    return Some((h.to_ascii_lowercase(), fix(name)?, a));
                }
            }
        }
        if !matches!(algo, Algo::Blake2b(_)) {
            return None;
        }
    }
    // GNU style: HEX  NAME / HEX *NAME
    let sp = line.find(' ')?;
    let h = &line[..sp];
    if !is_hex(h) {
        return None;
    }
    let a = match algo {
        Algo::Blake2b(_) => {
            if h.len() % 2 != 0 || h.len() > 128 {
                return None;
            }
            Algo::Blake2b(h.len() / 2)
        }
        _ => {
            if h.len() != algo.size() * 2 {
                return None;
            }
            algo
        }
    };
    let rest = &line[sp + 1..];
    let name = rest.strip_prefix(' ').or_else(|| rest.strip_prefix('*'))?;
    if name.is_empty() {
        return None;
    }
    Some((h.to_ascii_lowercase(), fix(name)?, a))
}

fn plural(n: u64, one: &str, many: &str) -> String {
    if n == 1 { format!("{n} {one}") } else { format!("{n} {many}") }
}

fn check_files(files: &[String], ctx: &mut Ctx, prog: &str, algo: Algo, o: &CheckOpts) -> i32 {
    let mut status = 0;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    for cf in files {
        let cname = if cf == "-" { "standard input".to_string() } else { cf.clone() };
        let data = match crate::cat::read_in(&mut *ctx.stdin, ctx.cwd, cf) {
            Ok(d) => d,
            Err(e) => {
                file_err(ctx.stderr, prog, cf, &e);
                status = 1;
                continue;
            }
        };
        let (mut bad, mut read_fail, mut mismatch, mut good_lines, mut verified) = (0u64, 0u64, 0u64, 0u64, 0u64);
        for (idx, raw) in split_records(&data, b'\n').into_iter().enumerate() {
            if qcore::interrupted() {
                let _ = out.flush();
                return 130;
            }
            let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
            let line = String::from_utf8_lossy(raw);
            let Some((want, name, a)) = parse_check_line(&line, algo) else {
                bad += 1;
                if o.warn {
                    err(
                        ctx.stderr,
                        prog,
                        format!("{cname}: {}: improperly formatted {} checksum line", idx + 1, algo.base_name()),
                    );
                }
                continue;
            };
            good_lines += 1;
            let (esc, shown) = escape_name(&name);
            let shown = if esc { format!("\\{shown}") } else { shown };
            let res = match open_in(&mut *ctx.stdin, ctx.cwd, &name) {
                Ok(mut src) => match hash_reader(&mut src, a) {
                    Ok(d) => Ok(d),
                    Err(HashErr::Int) => {
                        let _ = out.flush();
                        return 130;
                    }
                    Err(HashErr::Io(e)) => Err(e),
                },
                Err(e) => Err(e),
            };
            let r = match res {
                Err(e) => {
                    if o.ign && e.kind() == io::ErrorKind::NotFound {
                        continue;
                    }
                    let _ = out.flush();
                    file_err(ctx.stderr, prog, &name, &e);
                    read_fail += 1;
                    if o.status_only { Ok(()) } else { writeln!(out, "{shown}: FAILED open or read") }
                }
                Ok(d) => {
                    verified += 1;
                    if hex(&d) == want {
                        if o.quiet || o.status_only { Ok(()) } else { writeln!(out, "{shown}: OK") }
                    } else {
                        mismatch += 1;
                        if o.status_only { Ok(()) } else { writeln!(out, "{shown}: FAILED") }
                    }
                }
            };
            if let Err(e) = r {
                return write_failed(ctx.stderr, prog, &e);
            }
        }
        let _ = out.flush();
        if good_lines == 0 {
            err(ctx.stderr, prog, format!("{cname}: no properly formatted checksum lines found"));
            status = 1;
            continue;
        }
        if !o.status_only {
            if bad > 0 {
                err(
                    ctx.stderr,
                    prog,
                    format!("WARNING: {}", plural(bad, "line is improperly formatted", "lines are improperly formatted")),
                );
            }
            if read_fail > 0 {
                err(
                    ctx.stderr,
                    prog,
                    format!("WARNING: {}", plural(read_fail, "listed file could not be read", "listed files could not be read")),
                );
            }
            if mismatch > 0 {
                err(
                    ctx.stderr,
                    prog,
                    format!("WARNING: {}", plural(mismatch, "computed checksum did NOT match", "computed checksums did NOT match")),
                );
            }
        }
        if o.ign && verified == 0 {
            if !o.status_only {
                err(ctx.stderr, prog, format!("{cname}: no file was verified"));
            }
            status = 1;
        }
        if mismatch > 0 || read_fail > 0 || (o.strict && bad > 0) {
            status = 1;
        }
    }
    if let Err(e) = out.flush() {
        return write_failed(ctx.stderr, prog, &e);
    }
    status
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{TempDir, run, run_in};

    fn h(a: Algo, d: &[u8]) -> String {
        hex(&digest(a, d))
    }

    #[test]
    fn vectors() {
        let m = vec![b'a'; 1_000_000];
        assert_eq!(h(Algo::Md5, b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(h(Algo::Md5, b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(h(Algo::Md5, &m), "7707d6ae4e027c70eea2a935c2296f21");
        assert_eq!(h(Algo::Sha1, b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(h(Algo::Sha1, b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(h(Algo::Sha1, &m), "34aa973cd4c4daa4f61eeb2bdbad27316534016f");
        assert_eq!(h(Algo::Sha224, b""), "d14a028c2a3a2bc9476102bb288234c415a2b01f828ea62ac5b3e42f");
        assert_eq!(h(Algo::Sha224, b"abc"), "23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7");
        assert_eq!(h(Algo::Sha224, &m), "20794655980c91d8bbb4c1ea97618a4bf03f42581948b2ee4ee7ad67");
        assert_eq!(h(Algo::Sha256, b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(h(Algo::Sha256, b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(h(Algo::Sha256, &m), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
        assert_eq!(
            h(Algo::Sha384, b""),
            "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b"
        );
        assert_eq!(
            h(Algo::Sha384, b"abc"),
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
        );
        assert_eq!(
            h(Algo::Sha384, &m),
            "9d0e1809716474cb086e834e310a4a1ced149e9c00f248527972cec5704c2a5b07b8b3dc38ecc4ebae97ddd87f3d8985"
        );
        assert_eq!(
            h(Algo::Sha512, b""),
            "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
        );
        assert_eq!(
            h(Algo::Sha512, b"abc"),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        assert_eq!(
            h(Algo::Sha512, &m),
            "e718483d0ce769644e2e42c7bc15b4638e1f98b13b2044285632a803afa973ebde0ff244877ea60a4cb0432ce577c31beb009c5c2c49aa2e4eadb217ad8cc09b"
        );
        assert_eq!(
            h(Algo::Blake2b(64), b""),
            "786a02f742015903c6c6fd852552d272912f4740e15847618a86e217f71f5419d25e1031afee585313896444934eb04b903a685b1448b755d56f701afe9be2ce"
        );
        assert_eq!(
            h(Algo::Blake2b(64), b"abc"),
            "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d17d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
        );
        assert_eq!(
            h(Algo::Blake2b(64), &m),
            "98fb3efb7206fd19ebf69b6f312cf7b64e3b94dbe1a17107913975a793f177e1d077609d7fba363cbba00d05f7aa4e4fa8715d6428104c0a75643b0ff3fd3eaf"
        );
        assert_eq!(h(Algo::Blake2b(32), b"abc"), "bddd813c634239723171ef3fee98579b94964e3bb1cb3e427262c8c068d52319");
        assert_eq!(h(Algo::Blake2b(32), &m), "0741850f36cba4259628355d1073e24ddb9ca0e1bfac36fd39ae5dc2101e23a4");
    }

    #[test]
    fn streaming_matches_oneshot() {
        let data: Vec<u8> = (0..10_000u32).map(|i| (i * 7 + i / 13) as u8).collect();
        for a in [Algo::Md5, Algo::Sha1, Algo::Sha224, Algo::Sha256, Algo::Sha384, Algo::Sha512, Algo::Blake2b(64), Algo::Blake2b(20)] {
            let one = digest(a, &data);
            for step in [1usize, 3, 63, 64, 65, 127, 128, 129, 1000] {
                let mut hh = a.hasher();
                for c in data.chunks(step) {
                    hh.update(c);
                }
                assert_eq!(hh.finish(), one, "{a:?} step {step}");
            }
        }
        // Scalar SHA-256 agrees with the accelerated path.
        let mut s1 = Sha256::default().s;
        sha256_scalar(&mut s1, &data[..64 * 100]);
        let mut core = Sha256::default();
        core.blocks(&data[..64 * 100]);
        assert_eq!(s1, core.s, "SHA-NI={}", core.ni);
    }

    #[test]
    fn cli_output() {
        assert_eq!(run(md5sum, &["md5sum"], b"abc").1, "900150983cd24fb0d6963f7d28e17f72  -\n");
        assert_eq!(run(md5sum, &["md5sum", "-b"], b"abc").1, "900150983cd24fb0d6963f7d28e17f72 *-\n");
        assert_eq!(run(sha1sum, &["sha1sum", "--tag"], b"abc").1, "SHA1 (-) = a9993e364706816aba3e25717850c26c9cd0d89d\n");
        assert_eq!(
            run(b2sum, &["b2sum", "-l", "256", "--tag"], b"abc").1,
            "BLAKE2b-256 (-) = bddd813c634239723171ef3fee98579b94964e3bb1cb3e427262c8c068d52319\n"
        );
        let (c, _, e) = run(b2sum, &["b2sum", "-l", "12"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("length is not a multiple of 8"));
        let t = TempDir::new("hash");
        t.write("a b", b"abc");
        t.write("back\\slash", b"");
        let r = run_in(sha256sum, &["sha256sum", "a b", "back\\slash", "missing"], b"", t.path());
        assert_eq!(r.code, 1);
        assert_eq!(
            r.out(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  a b\n\\e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  back\\\\slash\n"
        );
        assert!(r.err.contains("sha256sum: missing: No such file or directory"));
        let (c, _, e) = run(md5sum, &["md5sum", "--quiet"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("meaningful only when verifying"));
    }

    #[test]
    fn check_mode() {
        let t = TempDir::new("hashc");
        t.write("f1", b"abc");
        t.write("f2", b"xyz");
        t.write("weird\\name", b"abc");
        let sums = "900150983cd24fb0d6963f7d28e17f72  f1\n\
                    00000000000000000000000000000000 *f2\n\
                    MD5 (f1) = 900150983cd24fb0d6963f7d28e17f72\n\
                    \\900150983cd24fb0d6963f7d28e17f72  weird\\\\name\n\
                    garbage line\n\
                    900150983cd24fb0d6963f7d28e17f72  gone\n";
        t.write("sums", sums.as_bytes());
        let r = run_in(md5sum, &["md5sum", "-c", "sums"], b"", t.path());
        assert_eq!(r.code, 1);
        assert_eq!(r.out(), "f1: OK\nf2: FAILED\nf1: OK\n\\weird\\\\name: OK\ngone: FAILED open or read\n");
        assert!(r.err.contains("md5sum: gone: No such file or directory"));
        assert!(r.err.contains("md5sum: WARNING: 1 line is improperly formatted"));
        assert!(r.err.contains("md5sum: WARNING: 1 listed file could not be read"));
        assert!(r.err.contains("md5sum: WARNING: 1 computed checksum did NOT match"));
        // All good, quiet.
        t.write("ok", b"900150983cd24fb0d6963f7d28e17f72  f1\n900150983cd24fb0d6963f7d28e17f72  missing\n");
        let r = run_in(md5sum, &["md5sum", "-c", "--quiet", "--ignore-missing", "ok"], b"", t.path());
        assert_eq!((r.code, r.out(), r.err.as_str()), (0, String::new(), ""));
        let r = run_in(md5sum, &["md5sum", "--status", "-c", "sums"], b"", t.path());
        assert_eq!(r.code, 1);
        assert_eq!(r.out(), "");
        // Check from stdin with -w and --strict.
        let r = run_in(md5sum, &["md5sum", "-c", "-w", "--strict"], b"900150983cd24fb0d6963f7d28e17f72  f1\nbad\n", t.path());
        assert_eq!(r.code, 1);
        assert_eq!(r.out(), "f1: OK\n");
        assert!(r.err.contains("standard input: 2: improperly formatted MD5 checksum line"));
        let r = run_in(md5sum, &["md5sum", "-c"], b"nothing here\n", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("no properly formatted checksum lines found"));
        // b2sum check derives the length from the line.
        let line = format!("{}  f1\n", h(Algo::Blake2b(32), b"abc"));
        let r = run_in(b2sum, &["b2sum", "-c"], line.as_bytes(), t.path());
        assert_eq!((r.code, r.out()), (0, "f1: OK\n".to_string()));
        // Round-trip: generate then check.
        let r = run_in(sha512sum, &["sha512sum", "f1", "f2"], b"", t.path());
        let r2 = run_in(sha512sum, &["sha512sum", "-c"], &r.out, t.path());
        assert_eq!((r2.code, r2.out()), (0, "f1: OK\nf2: OK\n".to_string()));
        let r = run_in(sha384sum, &["sha384sum", "--tag", "f1"], b"", t.path());
        let r2 = run_in(sha384sum, &["sha384sum", "-c"], &r.out, t.path());
        assert_eq!((r2.code, r2.out()), (0, "f1: OK\n".to_string()));
    }
}
