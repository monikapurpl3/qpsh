//! Character classes: codepoint range sets, POSIX named classes, simple case
//! folding and UTF-8 byte-sequence compilation.

use crate::parse::RAW;
use std::sync::OnceLock;

pub(crate) const MAXC: u32 = 0x10FFFF;

/// A set of characters. `ranges` holds codepoints; `raw` holds stray bytes
/// 0x80..=0xFF (from non-UTF-8 patterns); `invalid` means the class also
/// matches invalid UTF-8 units (set for negated classes and `.`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Class {
    pub ranges: Vec<(u32, u32)>,
    pub raw: [u64; 2],
    pub invalid: bool,
}

pub(crate) fn simple_lower(c: char) -> char {
    let mut l = c.to_lowercase();
    if l.len() == 1 { l.next().unwrap_or(c) } else { c }
}

pub(crate) fn simple_upper(c: char) -> char {
    let mut u = c.to_uppercase();
    if u.len() == 1 { u.next().unwrap_or(c) } else { c }
}

/// Case variants of `c` (including `c`), at most 3.
pub(crate) fn case_variants(c: u32) -> Vec<u32> {
    let mut v = vec![c];
    if c < 0x80 {
        let b = c as u8;
        if b.is_ascii_alphabetic() {
            v.push((b ^ 0x20) as u32);
        }
        return v;
    }
    if let Some(ch) = char::from_u32(c) {
        for x in [simple_lower(ch), simple_upper(ch)] {
            let x = x as u32;
            if !v.contains(&x) {
                v.push(x);
            }
        }
        // Characters like U+212A KELVIN SIGN fold to ASCII; keep it simple
        // and also add the lowercase's uppercase.
        let l = simple_lower(ch);
        let lu = simple_upper(l) as u32;
        if !v.contains(&lu) {
            v.push(lu);
        }
    }
    v
}

/// Fold a character for case-insensitive comparison.
pub(crate) fn fold(c: u32) -> u32 {
    if c < 0x80 {
        return (c as u8).to_ascii_lowercase() as u32;
    }
    match char::from_u32(c) {
        Some(ch) => simple_lower(ch) as u32,
        None => c,
    }
}

const ALPHA_NONASCII: &[(u32, u32)] = &[
    (0xAA, 0xAA),
    (0xB5, 0xB5),
    (0xBA, 0xBA),
    (0xC0, 0xD6),
    (0xD8, 0xF6),
    (0xF8, 0x1FFF),
    (0x2C00, 0x2DFF),
    (0x3005, 0x3007),
    (0x3021, 0x3029),
    (0x3031, 0x303C),
    (0x3041, 0xD7FF),
    (0xF900, 0xFDFF),
    (0xFE70, 0xFEFF),
    (0xFF21, 0xFF3A),
    (0xFF41, 0xFF5A),
    (0xFF66, 0xFFDC),
    (0x10000, MAXC),
];

const SPACE_NONASCII: &[(u32, u32)] =
    &[(0x1680, 0x1680), (0x2000, 0x2006), (0x2008, 0x200A), (0x2028, 0x2029), (0x205F, 0x205F), (0x3000, 0x3000)];

const BLANK_NONASCII: &[(u32, u32)] =
    &[(0x1680, 0x1680), (0x2000, 0x2006), (0x2008, 0x200A), (0x205F, 0x205F), (0x3000, 0x3000)];

const PUNCT_NONASCII: &[(u32, u32)] = &[
    (0xA1, 0xA9),
    (0xAB, 0xB4),
    (0xB6, 0xB9),
    (0xBB, 0xBF),
    (0xD7, 0xD7),
    (0xF7, 0xF7),
    (0x2010, 0x2027),
    (0x2030, 0x205E),
    (0x2190, 0x23FF),
    (0x2500, 0x27FF),
    (0x3001, 0x3004),
    (0x3008, 0x3020),
    (0xFF01, 0xFF20),
];

fn cased_ranges(upper: bool) -> &'static [(u32, u32)] {
    static UP: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    static LO: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    let cell = if upper { &UP } else { &LO };
    cell.get_or_init(|| {
        let mut out: Vec<(u32, u32)> = Vec::new();
        let blocks: &[(u32, u32)] =
            &[(0x80, 0x2000), (0x2100, 0x2200), (0x2C00, 0x2D30), (0xA640, 0xA800), (0xFF21, 0xFF5B), (0x10400, 0x10500), (0x1E900, 0x1E950)];
        for &(a, b) in blocks {
            for c in a..b {
                if let Some(ch) = char::from_u32(c) {
                    let ok = if upper { ch.is_uppercase() } else { ch.is_lowercase() };
                    if ok {
                        match out.last_mut() {
                            Some(l) if l.1 + 1 == c => l.1 = c,
                            _ => out.push((c, c)),
                        }
                    }
                }
            }
        }
        out
    })
}

impl Class {
    pub fn full() -> Class {
        Class { ranges: vec![(0, MAXC)], raw: [0; 2], invalid: true }
    }

    pub fn add_range(&mut self, lo: u32, hi: u32) {
        if lo >= RAW || hi >= RAW {
            self.add_char(lo);
            self.add_char(hi);
            return;
        }
        if lo <= hi {
            self.ranges.push((lo, hi));
        }
    }

    pub fn add_char(&mut self, c: u32) {
        if c >= RAW {
            let b = (c - RAW) as u8;
            if b >= 0x80 {
                let i = (b - 0x80) as usize;
                self.raw[i / 64] |= 1 << (i % 64);
            } else {
                self.ranges.push((b as u32, b as u32));
            }
        } else {
            self.ranges.push((c, c));
        }
    }

    fn add_list(&mut self, l: &[(u32, u32)]) {
        self.ranges.extend_from_slice(l);
    }

    pub fn normalize(&mut self) {
        if self.ranges.len() < 2 {
            return;
        }
        self.ranges.sort_unstable();
        let mut out: Vec<(u32, u32)> = Vec::with_capacity(self.ranges.len());
        for &(a, b) in &self.ranges {
            match out.last_mut() {
                Some(l) if a <= l.1.saturating_add(1) => {
                    if b > l.1 {
                        l.1 = b;
                    }
                }
                _ => out.push((a, b)),
            }
        }
        self.ranges = out;
    }

    pub fn negate(&mut self) {
        self.normalize();
        let mut out = Vec::new();
        let mut next = 0u32;
        for &(a, b) in &self.ranges {
            if a > next {
                out.push((next, a - 1));
            }
            next = b + 1;
        }
        if next <= MAXC {
            out.push((next, MAXC));
        }
        self.ranges = out;
        self.raw = [0; 2];
        self.invalid = true;
    }

    pub fn remove(&mut self, c: u32) {
        let mut out = Vec::with_capacity(self.ranges.len() + 1);
        for &(a, b) in &self.ranges {
            if c < a || c > b {
                out.push((a, b));
            } else {
                if a < c {
                    out.push((a, c - 1));
                }
                if c < b {
                    out.push((c + 1, b));
                }
            }
        }
        self.ranges = out;
    }

    pub fn fold_case(&mut self) {
        self.normalize();
        let mut extra = Vec::new();
        for &(lo, hi) in &self.ranges {
            let (a, b) = (lo.max(b'A' as u32), hi.min(b'Z' as u32));
            if a <= b {
                extra.push((a + 32, b + 32));
            }
            let (a, b) = (lo.max(b'a' as u32), hi.min(b'z' as u32));
            if a <= b {
                extra.push((a - 32, b - 32));
            }
            let (a, b) = (lo.max(0x80), hi.min(0x1FFFF));
            // Very broad ranges are assumed closed under case already.
            if a <= b && b - a <= 0x8000 {
                for c in a..=b {
                    if let Some(ch) = char::from_u32(c) {
                        for x in [simple_lower(ch), simple_upper(ch)] {
                            if x != ch {
                                extra.push((x as u32, x as u32));
                            }
                        }
                    }
                }
            }
        }
        self.ranges.extend(extra);
        self.normalize();
    }

    /// The single character this class matches, if exactly one.
    pub fn single_char(&self) -> Option<u32> {
        if self.invalid || self.raw != [0; 2] || self.ranges.len() != 1 {
            return None;
        }
        let (a, b) = self.ranges[0];
        if a == b { Some(a) } else { None }
    }

    /// Add a POSIX named class. Returns false for unknown names.
    pub fn add_posix(&mut self, name: &[u8]) -> bool {
        const C: fn(u8) -> u32 = |b| b as u32;
        match name {
            b"alpha" => {
                self.add_list(&[(C(b'A'), C(b'Z')), (C(b'a'), C(b'z'))]);
                self.add_list(ALPHA_NONASCII);
            }
            b"digit" => self.add_range(C(b'0'), C(b'9')),
            b"alnum" => {
                self.add_list(&[(C(b'0'), C(b'9')), (C(b'A'), C(b'Z')), (C(b'a'), C(b'z'))]);
                self.add_list(ALPHA_NONASCII);
            }
            b"upper" => {
                self.add_range(C(b'A'), C(b'Z'));
                self.add_list(cased_ranges(true));
            }
            b"lower" => {
                self.add_range(C(b'a'), C(b'z'));
                self.add_list(cased_ranges(false));
            }
            b"space" => {
                self.add_list(&[(9, 13), (32, 32)]);
                self.add_list(SPACE_NONASCII);
            }
            b"blank" => {
                self.add_list(&[(9, 9), (32, 32)]);
                self.add_list(BLANK_NONASCII);
            }
            b"punct" => {
                self.add_list(&[(0x21, 0x2F), (0x3A, 0x40), (0x5B, 0x60), (0x7B, 0x7E)]);
                self.add_list(PUNCT_NONASCII);
            }
            b"print" => self.add_list(&[(0x20, 0x7E), (0xA0, 0x2027), (0x202A, MAXC)]),
            b"graph" => self.add_list(&[
                (0x21, 0x7E),
                (0xA1, 0x167F),
                (0x1681, 0x1FFF),
                (0x200B, 0x2027),
                (0x202A, 0x205E),
                (0x2060, 0x2FFF),
                (0x3001, MAXC),
            ]),
            b"cntrl" => self.add_list(&[(0, 0x1F), (0x7F, 0x9F), (0x2028, 0x2029)]),
            b"xdigit" => self.add_list(&[(C(b'0'), C(b'9')), (C(b'A'), C(b'F')), (C(b'a'), C(b'f'))]),
            _ => return false,
        }
        true
    }

    /// `\w`: alphanumerics and underscore.
    pub fn word() -> Class {
        let mut c = Class::default();
        c.add_posix(b"alnum");
        c.add_char(b'_' as u32);
        c.normalize();
        c
    }

    pub fn space() -> Class {
        let mut c = Class::default();
        c.add_posix(b"space");
        c.normalize();
        c
    }

    /// True if the non-ASCII part covers every scalar value from 0x80 up.
    pub fn covers_all_nonascii(&self) -> bool {
        let mut need = 0x80u32;
        for &(a, b) in &self.ranges {
            if b < need {
                continue;
            }
            if a > need {
                // Gaps consisting only of surrogates are fine.
                if need >= 0xD800 && a <= 0xE000 && need <= 0xDFFF {
                    // gap within surrogates
                } else {
                    return false;
                }
            }
            need = b + 1;
            if need > MAXC {
                return true;
            }
        }
        false
    }
}

fn enc_len(c: u32) -> usize {
    if c < 0x80 {
        1
    } else if c < 0x800 {
        2
    } else if c < 0x10000 {
        3
    } else {
        4
    }
}

fn encode(c: u32, buf: &mut [u8; 4]) -> usize {
    match char::from_u32(c) {
        Some(ch) => ch.encode_utf8(buf).len(),
        None => 0,
    }
}

/// Append the UTF-8 byte-range sequences matching the non-ASCII part of
/// `ranges` (scalar values only) to `out`.
pub(crate) fn utf8_sequences(ranges: &[(u32, u32)], out: &mut Vec<Vec<(u8, u8)>>) {
    for &(lo, hi) in ranges {
        let lo = lo.max(0x80);
        let hi = hi.min(MAXC);
        if lo > hi {
            continue;
        }
        if lo <= 0xDFFF && hi >= 0xD800 {
            if lo < 0xD800 {
                by_len(lo, 0xD7FF, out);
            }
            if hi > 0xDFFF {
                by_len(0xE000, hi, out);
            }
        } else {
            by_len(lo, hi, out);
        }
    }
}

fn by_len(lo: u32, hi: u32, out: &mut Vec<Vec<(u8, u8)>>) {
    let mut start = lo;
    for &b in &[0x7Fu32, 0x7FF, 0xFFFF, MAXC] {
        if start > hi {
            break;
        }
        if start <= b {
            let end = hi.min(b);
            split(start, end, out);
            start = end + 1;
        }
    }
}

fn split(lo: u32, hi: u32, out: &mut Vec<Vec<(u8, u8)>>) {
    let n = enc_len(lo);
    for i in 1..n {
        let m: u32 = (1 << (6 * i)) - 1;
        if lo & !m != hi & !m {
            if lo & m != 0 {
                split(lo, lo | m, out);
                split((lo | m) + 1, hi, out);
                return;
            }
            if hi & m != m {
                split(lo, (hi & !m) - 1, out);
                split(hi & !m, hi, out);
                return;
            }
        }
    }
    let (mut a, mut b) = ([0u8; 4], [0u8; 4]);
    let la = encode(lo, &mut a);
    let lb = encode(hi, &mut b);
    if la == 0 || la != lb {
        return;
    }
    out.push((0..la).map(|i| (a[i], b[i])).collect());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(seqs: &[Vec<(u8, u8)>], s: &str) -> bool {
        let b = s.as_bytes();
        seqs.iter().any(|q| q.len() == b.len() && q.iter().zip(b).all(|(&(lo, hi), &x)| lo <= x && x <= hi))
    }

    #[test]
    fn utf8_seq() {
        let mut out = Vec::new();
        utf8_sequences(&[(0xE9, 0xE9)], &mut out);
        assert!(matches(&out, "é"));
        assert!(!matches(&out, "è"));
        let mut out = Vec::new();
        utf8_sequences(&[(0x80, MAXC)], &mut out);
        for s in ["é", "€", "😀", "\u{10FFFF}", "\u{800}", "\u{FFFF}"] {
            assert!(matches(&out, s), "{s}");
        }
        let mut out = Vec::new();
        utf8_sequences(&[(0x100, 0x2FFF)], &mut out);
        assert!(matches(&out, "ā"));
        assert!(matches(&out, "\u{2FFF}"));
        assert!(!matches(&out, "ÿ"));
        assert!(!matches(&out, "\u{3000}"));
    }

    #[test]
    fn negate_and_cover() {
        let mut c = Class::default();
        c.add_char(b'a' as u32);
        c.negate();
        assert!(c.covers_all_nonascii());
        c.remove(0xE9);
        assert!(!c.covers_all_nonascii());
    }
}
