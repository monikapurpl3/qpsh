//! Text input as MSYS2's sed, grep and awk read it: CR LF, which Windows
//! programs write, is one line end. (cut, sort, head and the rest keep the CR,
//! there as here.)

use std::io;

/// Takes the CR out of each CR LF of what is read. Input that starts with a NUL in
/// its first part is binary and stays as it is.
pub struct TextInput {
    on: bool,
    first: bool,
    /// The last chunk ended with a CR, which waits for what comes after it.
    held: bool,
}

impl TextInput {
    pub fn new(on: bool) -> TextInput {
        TextInput { on, first: true, held: false }
    }

    /// Fill `dst`, which has room for two bytes or more, with `f`. 0 is the end.
    pub fn read(&mut self, dst: &mut [u8], mut f: impl FnMut(&mut [u8]) -> io::Result<usize>) -> io::Result<usize> {
        if !self.on {
            return f(dst);
        }
        loop {
            let at = self.held as usize;
            let n = f(&mut dst[at..])?;
            if at == 1 {
                dst[0] = b'\r';
                self.held = false;
            }
            if n == 0 {
                return Ok(at);
            }
            let mut n = n + at;
            if std::mem::take(&mut self.first) && dst[..n].contains(&0) {
                self.on = false;
                return Ok(n);
            }
            if dst[n - 1] == b'\r' {
                self.held = true;
                n -= 1;
                if n == 0 {
                    continue;
                }
            }
            return Ok(squeeze(&mut dst[..n]));
        }
    }
}

/// CR LF to LF, in place; the new length.
pub fn squeeze(b: &mut [u8]) -> usize {
    let Some(first) = find_crlf(b, 0) else { return b.len() };
    let (mut from, mut to) = (first + 1, first);
    loop {
        let next = find_crlf(b, from).unwrap_or(b.len());
        b.copy_within(from..next, to);
        to += next - from;
        if next == b.len() {
            return to;
        }
        from = next + 1;
    }
}

/// The first CR LF at or after `from`.
pub fn find_crlf(b: &[u8], from: usize) -> Option<usize> {
    use std::arch::x86_64::*;
    let mut i = from;
    // SAFETY: AVX2 is part of what qpsh is built for (x86-64-v3); reads stay below
    // `b.len()`.
    unsafe {
        let cr = _mm256_set1_epi8(b'\r' as i8);
        let eq = |at: usize| _mm256_cmpeq_epi8(_mm256_loadu_si256(b.as_ptr().add(at) as *const __m256i), cr);
        while i + 32 <= b.len() {
            // Text without any CR, as nearly all is: 256 bytes at a time.
            while i + 256 <= b.len() {
                let (s, t) = (_mm256_or_si256(eq(i), eq(i + 32)), _mm256_or_si256(eq(i + 64), eq(i + 96)));
                let (u, v) = (_mm256_or_si256(eq(i + 128), eq(i + 160)), _mm256_or_si256(eq(i + 192), eq(i + 224)));
                let any = _mm256_or_si256(_mm256_or_si256(s, t), _mm256_or_si256(u, v));
                if _mm256_testz_si256(any, any) == 0 {
                    break;
                }
                i += 256;
            }
            // Around one, or at the end.
            let stop = (i + 256).min(b.len());
            while i + 32 <= stop {
                let mut m = _mm256_movemask_epi8(eq(i)) as u32;
                while m != 0 {
                    let at = i + m.trailing_zeros() as usize;
                    if b.get(at + 1) == Some(&b'\n') {
                        return Some(at);
                    }
                    m &= m - 1;
                }
                i += 32;
            }
        }
    }
    (i..b.len().saturating_sub(1)).find(|&k| b[k] == b'\r' && b[k + 1] == b'\n')
}

/// Whether the text of a pattern asks for a CR: the byte, or an escape for it. Who looks
/// for one is to find it.
pub fn asks_for_cr(p: &[u8]) -> bool {
    let mut i = 0;
    while i < p.len() {
        match (p[i], p.get(i + 1)) {
            (b'\r', _) | (b'\\', Some(b'r' | b'\r')) => return true,
            (b'\\', Some(_)) => {
                let r = &p[i + 1..];
                if [&b"015"[..], b"o015", b"d013", b"x0d", b"x0D", b"x{d}", b"x{D}", b"x{0d}", b"x{0D}", b"cM", b"cm"].iter().any(|e| r.starts_with(e)) {
                    return true;
                }
                i += 2;
            }
            _ => i += 1,
        }
    }
    false
}

/// The user's `QPSH_KEEPCR=1`: no program takes a CR for part of the line end.
pub fn keep_cr(env: impl Fn(&str) -> Option<String>) -> bool {
    env("QPSH_KEEPCR").is_some_and(|v| !v.is_empty() && v != "0")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slow(b: &[u8]) -> Vec<u8> {
        let mut o = Vec::new();
        for (i, &c) in b.iter().enumerate() {
            if c != b'\r' || b.get(i + 1) != Some(&b'\n') {
                o.push(c);
            }
        }
        o
    }

    #[test]
    fn any_text_in_any_pieces() {
        let mut x = 12345u32;
        let mut rnd = |n: u32| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x % n
        };
        for round in 0..3000 {
            let n = rnd(700) as usize;
            let kinds = [4, 40, 400][round % 3];
            let text: Vec<u8> = (0..n).map(|_| match rnd(kinds) { 0 => b'\r', 1 => b'\n', _ => b'a' }).collect();
            let mut t = TextInput::new(true);
            let (mut at, mut out) = (0, Vec::new());
            loop {
                let mut buf = vec![0; 2 + rnd(300) as usize];
                let got = t.read(&mut buf, |d| {
                    let k = d.len().min(text.len() - at).min(1 + rnd(200) as usize);
                    d[..k].copy_from_slice(&text[at..at + k]);
                    at += k;
                    Ok(k)
                }).unwrap();
                if got == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..got]);
            }
            assert_eq!(out, slow(&text), "{:?}", String::from_utf8_lossy(&text));
        }
    }

    #[test]
    fn binary_stays() {
        let mut buf = [0; 8];
        let mut t = TextInput::new(true);
        let mut f = |d: &mut [u8]| {
            d[..4].copy_from_slice(b"\0\r\n\r");
            Ok(4)
        };
        assert_eq!(t.read(&mut buf, &mut f).unwrap(), 4);
        assert_eq!(&buf[..4], b"\0\r\n\r");
    }

    #[test]
    fn patterns_with_cr() {
        for p in ["a\r", "\\r$", "[\\r]", "\\015", "x\\x0D"] {
            assert!(asks_for_cr(p.as_bytes()), "{p}");
        }
        for p in ["r", "\\\\r", "\\n", "\\x0a", "a\\"] {
            assert!(!asks_for_cr(p.as_bytes()), "{p}");
        }
    }
}
