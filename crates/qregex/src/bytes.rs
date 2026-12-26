//! Fast byte-search primitives: `memchr` family, `memrchr`, `count` and a
//! substring [`Finder`] (SIMD "packed pair" search). Uses AVX2 when the crate
//! is compiled with it (`-C target-cpu=x86-64-v3`), SSE2 otherwise on x86_64,
//! and portable scalar code elsewhere.

#[cfg(target_arch = "x86_64")]
#[allow(unused_unsafe)]
mod v {
    #[cfg(target_feature = "avx2")]
    mod imp {
        use std::arch::x86_64::*;
        pub type V = __m256i;
        pub const W: usize = 32;
        #[inline(always)]
        pub fn splat(b: u8) -> V {
            unsafe { _mm256_set1_epi8(b as i8) }
        }
        /// # Safety
        /// `p..p+W` must be readable.
        #[inline(always)]
        pub unsafe fn load(p: *const u8) -> V {
            unsafe { _mm256_loadu_si256(p as *const V) }
        }
        #[inline(always)]
        pub fn eq(a: V, b: V) -> V {
            unsafe { _mm256_cmpeq_epi8(a, b) }
        }
        #[inline(always)]
        pub fn or(a: V, b: V) -> V {
            unsafe { _mm256_or_si256(a, b) }
        }
        #[inline(always)]
        pub fn and(a: V, b: V) -> V {
            unsafe { _mm256_and_si256(a, b) }
        }
        #[inline(always)]
        pub fn mask(a: V) -> u32 {
            unsafe { _mm256_movemask_epi8(a) as u32 }
        }
    }
    #[cfg(not(target_feature = "avx2"))]
    mod imp {
        use std::arch::x86_64::*;
        pub type V = __m128i;
        pub const W: usize = 16;
        #[inline(always)]
        pub fn splat(b: u8) -> V {
            unsafe { _mm_set1_epi8(b as i8) }
        }
        /// # Safety
        /// `p..p+W` must be readable.
        #[inline(always)]
        pub unsafe fn load(p: *const u8) -> V {
            unsafe { _mm_loadu_si128(p as *const V) }
        }
        #[inline(always)]
        pub fn eq(a: V, b: V) -> V {
            unsafe { _mm_cmpeq_epi8(a, b) }
        }
        #[inline(always)]
        pub fn or(a: V, b: V) -> V {
            unsafe { _mm_or_si128(a, b) }
        }
        #[inline(always)]
        pub fn and(a: V, b: V) -> V {
            unsafe { _mm_and_si128(a, b) }
        }
        #[inline(always)]
        pub fn mask(a: V) -> u32 {
            unsafe { _mm_movemask_epi8(a) as u32 & 0xFFFF }
        }
    }
    pub use imp::*;

    /// Forward search: `f(ptr)` returns the match bitmask of the W bytes at
    /// `ptr`; `s` is the scalar predicate for short inputs.
    #[inline(always)]
    pub fn find<F: Fn(*const u8) -> u32, S: Fn(u8) -> bool>(h: &[u8], f: F, s: S) -> Option<usize> {
        let len = h.len();
        if len < W {
            return h.iter().position(|&b| s(b));
        }
        let p = h.as_ptr();
        let mut i = 0;
        // SAFETY: every load reads W bytes starting at an offset <= len - W.
        unsafe {
            while i + 4 * W <= len {
                let m0 = f(p.add(i));
                let m1 = f(p.add(i + W));
                let m2 = f(p.add(i + 2 * W));
                let m3 = f(p.add(i + 3 * W));
                if (m0 | m1 | m2 | m3) != 0 {
                    if m0 != 0 {
                        return Some(i + m0.trailing_zeros() as usize);
                    }
                    if m1 != 0 {
                        return Some(i + W + m1.trailing_zeros() as usize);
                    }
                    if m2 != 0 {
                        return Some(i + 2 * W + m2.trailing_zeros() as usize);
                    }
                    return Some(i + 3 * W + m3.trailing_zeros() as usize);
                }
                i += 4 * W;
            }
            while i + W <= len {
                let m = f(p.add(i));
                if m != 0 {
                    return Some(i + m.trailing_zeros() as usize);
                }
                i += W;
            }
            if i < len {
                let j = len - W;
                let m = f(p.add(j)) & (u32::MAX << (i - j));
                if m != 0 {
                    return Some(j + m.trailing_zeros() as usize);
                }
            }
        }
        None
    }

    /// Reverse search (last match).
    #[inline(always)]
    pub fn rfind<F: Fn(*const u8) -> u32, S: Fn(u8) -> bool>(h: &[u8], f: F, s: S) -> Option<usize> {
        let len = h.len();
        if len < W {
            return h.iter().rposition(|&b| s(b));
        }
        let p = h.as_ptr();
        let mut end = len;
        // SAFETY: loads stay within [0, len).
        unsafe {
            while end >= 4 * W {
                let b = end - 4 * W;
                let m3 = f(p.add(b + 3 * W));
                let m2 = f(p.add(b + 2 * W));
                let m1 = f(p.add(b + W));
                let m0 = f(p.add(b));
                if (m0 | m1 | m2 | m3) != 0 {
                    if m3 != 0 {
                        return Some(b + 3 * W + 31 - m3.leading_zeros() as usize);
                    }
                    if m2 != 0 {
                        return Some(b + 2 * W + 31 - m2.leading_zeros() as usize);
                    }
                    if m1 != 0 {
                        return Some(b + W + 31 - m1.leading_zeros() as usize);
                    }
                    return Some(b + 31 - m0.leading_zeros() as usize);
                }
                end = b;
            }
            while end >= W {
                let b = end - W;
                let m = f(p.add(b));
                if m != 0 {
                    return Some(b + 31 - m.leading_zeros() as usize);
                }
                end = b;
            }
            if end > 0 {
                // Bytes [0, end) remain; load [0, W) and keep bits < end.
                let m = f(p) & ((1u32 << end) - 1);
                if m != 0 {
                    return Some(31 - m.leading_zeros() as usize);
                }
            }
        }
        None
    }
}

/// Position of the first `n` in `h`.
#[inline]
pub fn memchr(n: u8, h: &[u8]) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    {
        let vn = v::splat(n);
        v::find(h, |p| unsafe { v::mask(v::eq(v::load(p), vn)) }, |b| b == n)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        h.iter().position(|&b| b == n)
    }
}

/// Position of the first `a` or `b` in `h`.
#[inline]
pub fn memchr2(a: u8, b: u8, h: &[u8]) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    {
        let (va, vb) = (v::splat(a), v::splat(b));
        v::find(
            h,
            |p| unsafe {
                let x = v::load(p);
                v::mask(v::or(v::eq(x, va), v::eq(x, vb)))
            },
            |x| x == a || x == b,
        )
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        h.iter().position(|&x| x == a || x == b)
    }
}

/// Position of the first `a`, `b` or `c` in `h`.
#[inline]
pub fn memchr3(a: u8, b: u8, c: u8, h: &[u8]) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    {
        let (va, vb, vc) = (v::splat(a), v::splat(b), v::splat(c));
        v::find(
            h,
            |p| unsafe {
                let x = v::load(p);
                v::mask(v::or(v::or(v::eq(x, va), v::eq(x, vb)), v::eq(x, vc)))
            },
            |x| x == a || x == b || x == c,
        )
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        h.iter().position(|&x| x == a || x == b || x == c)
    }
}

/// Position of the last `n` in `h`.
#[inline]
pub fn memrchr(n: u8, h: &[u8]) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    {
        let vn = v::splat(n);
        v::rfind(h, |p| unsafe { v::mask(v::eq(v::load(p), vn)) }, |b| b == n)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        h.iter().rposition(|&b| b == n)
    }
}

/// Number of occurrences of `n` in `h`.
pub fn count(n: u8, h: &[u8]) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        let len = h.len();
        let mut total = 0usize;
        let mut i = 0;
        let vn = v::splat(n);
        let p = h.as_ptr();
        // SAFETY: loads stay in bounds.
        unsafe {
            while i + 4 * v::W <= len {
                total += v::mask(v::eq(v::load(p.add(i)), vn)).count_ones() as usize
                    + v::mask(v::eq(v::load(p.add(i + v::W)), vn)).count_ones() as usize
                    + v::mask(v::eq(v::load(p.add(i + 2 * v::W)), vn)).count_ones() as usize
                    + v::mask(v::eq(v::load(p.add(i + 3 * v::W)), vn)).count_ones() as usize;
                i += 4 * v::W;
            }
            while i + v::W <= len {
                total += v::mask(v::eq(v::load(p.add(i)), vn)).count_ones() as usize;
                i += v::W;
            }
        }
        total + h[i..].iter().filter(|&&b| b == n).count()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        h.iter().filter(|&&b| b == n).count()
    }
}

/// Heuristic frequency rank of a byte in typical text/code (higher = more
/// common). Used to pick rare bytes for substring search.
pub fn byte_rank(b: u8) -> u8 {
    match b {
        b' ' => 255,
        b'e' => 250,
        b't' => 245,
        b'a' | b'o' => 240,
        b'i' | b'n' | b's' | b'r' => 235,
        b'\n' => 230,
        b'h' | b'l' | b'd' | b'c' | b'u' => 220,
        b'm' | b'p' | b'f' | b'g' | b'w' | b'y' | b'b' => 205,
        b'.' | b',' | b'_' | b'(' | b')' | b'"' | b'=' | b'/' | b';' | b':' => 190,
        b'0' | b'1' | b'2' => 185,
        b'\t' | b'-' | b'\'' | b'\r' => 180,
        b'v' | b'k' | b'x' => 170,
        b'3'..=b'9' => 165,
        b'E' | b'T' | b'A' | b'S' | b'I' | b'R' | b'N' | b'O' | b'C' => 150,
        b'{' | b'}' | b'[' | b']' | b'*' | b'<' | b'>' | b'j' | b'q' | b'z' => 140,
        b'A'..=b'Z' => 120,
        b'#' | b'$' | b'&' | b'+' | b'!' | b'?' | b'|' | b'\\' | b'@' | b'%' => 100,
        b'~' | b'^' | b'`' => 70,
        0x80..=0xFF => 60,
        0 => 50,
        _ => 20,
    }
}

/// A precompiled substring searcher.
#[derive(Clone, Debug)]
pub struct Finder {
    needle: Box<[u8]>,
    i1: usize,
    i2: usize,
}

impl Finder {
    pub fn new(needle: &[u8]) -> Finder {
        let n = needle.len();
        let (mut i1, mut i2) = (0, 0);
        if n >= 2 {
            i1 = (0..n).min_by_key(|&i| byte_rank(needle[i])).unwrap_or(0);
            let b1 = needle[i1];
            i2 = (0..n)
                .filter(|&i| i != i1)
                .min_by_key(|&i| (needle[i] == b1, byte_rank(needle[i])))
                .unwrap_or(if i1 == 0 { 1 } else { 0 });
        }
        Finder { needle: needle.into(), i1, i2 }
    }

    pub fn needle(&self) -> &[u8] {
        &self.needle
    }

    /// Position of the first occurrence of the needle in `h`.
    pub fn find(&self, h: &[u8]) -> Option<usize> {
        let nd = &*self.needle;
        let n = nd.len();
        if n == 0 {
            return Some(0);
        }
        if n > h.len() {
            return None;
        }
        if n == 1 {
            return memchr(nd[0], h);
        }
        let (i1, i2) = (self.i1, self.i2);
        let (b1, b2) = (nd[i1], nd[i2]);
        let last = h.len() - n;
        let mut p = 0usize;
        #[cfg(target_arch = "x86_64")]
        {
            let maxi = i1.max(i2);
            let (v1, v2) = (v::splat(b1), v::splat(b2));
            let hp = h.as_ptr();
            while p <= last && p + maxi + v::W <= h.len() {
                // SAFETY: p + i + W <= h.len() for i in {i1, i2}.
                let mut m = unsafe {
                    v::mask(v::and(v::eq(v::load(hp.add(p + i1)), v1), v::eq(v::load(hp.add(p + i2)), v2)))
                };
                while m != 0 {
                    let c = p + m.trailing_zeros() as usize;
                    if c > last {
                        break;
                    }
                    if &h[c..c + n] == nd {
                        return Some(c);
                    }
                    m &= m - 1;
                }
                p += v::W;
            }
        }
        while p <= last {
            if h[p + i1] == b1 && h[p + i2] == b2 && &h[p..p + n] == nd {
                return Some(p);
            }
            p += 1;
        }
        None
    }
}

/// Position of the first occurrence of `needle` in `h`.
pub fn memmem(h: &[u8], needle: &[u8]) -> Option<usize> {
    Finder::new(needle).find(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memchr_family() {
        for len in 0..300usize {
            let mut h = vec![b'x'; len];
            assert_eq!(memchr(b'a', &h), None);
            assert_eq!(memrchr(b'a', &h), None);
            for pos in 0..len {
                h[pos] = b'a';
                assert_eq!(memchr(b'a', &h), Some(pos), "len {len} pos {pos}");
                assert_eq!(memrchr(b'a', &h), Some(pos), "len {len} pos {pos}");
                assert_eq!(memchr2(b'q', b'a', &h), Some(pos));
                assert_eq!(memchr3(b'q', b'r', b'a', &h), Some(pos));
                assert_eq!(count(b'a', &h), 1);
                h[pos] = b'x';
            }
        }
        let h: Vec<u8> = (0..1000).map(|i| if i % 7 == 0 { b'\n' } else { b'z' }).collect();
        assert_eq!(count(b'\n', &h), h.iter().filter(|&&b| b == b'\n').count());
        assert_eq!(memrchr(b'\n', &h), Some(994));
    }

    #[test]
    fn finder() {
        let hay = b"the quick brown fox jumps over the lazy dog; the quick brown fox again".repeat(5);
        for needle in [&b"fox"[..], b"lazy dog", b"again", b"the", b"zz", b"g", b"dog; the quick"] {
            let f = Finder::new(needle);
            let want = hay.windows(needle.len()).position(|w| w == needle);
            assert_eq!(f.find(&hay), want, "{:?}", std::str::from_utf8(needle));
        }
        assert_eq!(memmem(b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab", b"aab"), Some(38));
        assert_eq!(memmem(b"short", b"longer needle"), None);
        assert_eq!(memmem(b"abc", b""), Some(0));
        // Every alignment / tail.
        for len in 2..200 {
            let mut h = vec![b'a'; len];
            h[len - 1] = b'b';
            assert_eq!(memmem(&h, b"ab"), Some(len - 2));
        }
    }
}
