//! awk regular expressions on top of qregex: awk escape translation,
//! literal fast paths and per-regex search caches.

use qregex::bytes::Finder;
use qregex::{Cache, Config, Regex, Syntax};
use std::cell::RefCell;

enum Kind {
    Any,
    Lit(Finder),
    Prefix(Vec<u8>),
    Suffix(Vec<u8>),
    Exact(Vec<u8>),
    Rx(Regex, RefCell<Cache>),
}

pub struct Re {
    kind: Kind,
}

fn is_meta(b: u8) -> bool {
    matches!(b, b'\\' | b'^' | b'$' | b'.' | b'[' | b']' | b'|' | b'(' | b')' | b'*' | b'+' | b'?' | b'{' | b'}')
}

fn push_lit(out: &mut Vec<u8>, b: u8) {
    if is_meta(b) {
        out.push(b'\\');
    }
    out.push(b);
}

fn hexval(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Decode an awk escape at `s[i]` (just after the backslash). Returns the
/// byte value and new index, or None if it's not a value escape.
fn value_escape(s: &[u8], i: usize) -> Option<(u8, usize)> {
    let c = *s.get(i)?;
    Some(match c {
        b'n' => (b'\n', i + 1),
        b't' => (b'\t', i + 1),
        b'r' => (b'\r', i + 1),
        b'f' => (0x0c, i + 1),
        b'v' => (0x0b, i + 1),
        b'a' => (0x07, i + 1),
        b'b' => (0x08, i + 1),
        b'/' => (b'/', i + 1),
        b'"' => (b'"', i + 1),
        b'0'..=b'7' => {
            let mut v: u32 = 0;
            let mut j = i;
            while j < s.len() && j < i + 3 && (b'0'..=b'7').contains(&s[j]) {
                v = v * 8 + (s[j] - b'0') as u32;
                j += 1;
            }
            (v as u8, j)
        }
        b'x' => {
            let mut v: u32 = 0;
            let mut j = i + 1;
            while j < s.len() && j < i + 3 {
                match hexval(s[j]) {
                    Some(h) => v = v * 16 + h as u32,
                    None => break,
                }
                j += 1;
            }
            if j == i + 1 {
                return None;
            }
            (v as u8, j)
        }
        _ => return None,
    })
}

/// Translate an awk regex (literal body or dynamic string) into qregex ERE.
pub fn translate(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len() + 8);
    let n = src.len();
    let mut i = 0;
    while i < n {
        let c = src[i];
        match c {
            b'\\' => {
                if i + 1 >= n {
                    out.extend_from_slice(b"\\\\");
                    break;
                }
                if let Some((v, j)) = value_escape(src, i + 1) {
                    push_lit(&mut out, v);
                    i = j;
                    continue;
                }
                let e = src[i + 1];
                if e == b'y' {
                    out.extend_from_slice(b"\\b");
                } else if e.is_ascii_alphanumeric() || is_meta(e) || matches!(e, b'<' | b'>' | b'`' | b'\'') {
                    out.push(b'\\');
                    out.push(e);
                } else {
                    // `\&`, `\-`, `\ ` ... : plain literal
                    out.push(e);
                }
                i += 2;
            }
            b'[' => i = bracket(src, i, &mut out),
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

fn bracket_char(src: &[u8], i: usize) -> (Vec<u8>, usize) {
    if src[i] == b'\\' && i + 1 < src.len() {
        if let Some((v, j)) = value_escape(src, i + 1) {
            return (vec![v], j);
        }
        let l = crate::util::char_len_at(src, i + 1).min(src.len() - i - 1);
        return (src[i + 1..i + 1 + l].to_vec(), i + 1 + l);
    }
    let l = crate::util::char_len_at(src, i).min(src.len() - i);
    (src[i..i + l].to_vec(), i + l)
}

fn emit_bracket_char(out: &mut Vec<u8>, c: &[u8]) {
    if c.len() == 1 && matches!(c[0], b']' | b'-' | b'^' | b'[') {
        out.extend_from_slice(b"[.");
        out.push(c[0]);
        out.extend_from_slice(b".]");
    } else {
        out.extend_from_slice(c);
    }
}

/// Rewrite an awk bracket expression (where `\` escapes) into POSIX form.
fn bracket(src: &[u8], start: usize, out: &mut Vec<u8>) -> usize {
    let n = src.len();
    let mut j = start + 1;
    let mut res = vec![b'['];
    if j < n && src[j] == b'^' {
        res.push(b'^');
        j += 1;
    }
    let mut first = true;
    loop {
        if j >= n {
            // unterminated: hand it to qregex for the error message
            out.extend_from_slice(&src[start..]);
            return n;
        }
        let c = src[j];
        if c == b']' && !first {
            j += 1;
            break;
        }
        first = false;
        if c == b'[' && j + 1 < n && matches!(src[j + 1], b':' | b'.' | b'=') {
            let kind = src[j + 1];
            let mut k = j + 2;
            while k + 1 < n && !(src[k] == kind && src[k + 1] == b']') {
                k += 1;
            }
            if k + 1 < n {
                res.extend_from_slice(&src[j..k + 2]);
                j = k + 2;
                continue;
            }
        }
        let (lo, nj) = bracket_char(src, j);
        j = nj;
        if j + 1 < n && src[j] == b'-' && src[j + 1] != b']' {
            let (hi, nj2) = bracket_char(src, j + 1);
            j = nj2;
            emit_bracket_char(&mut res, &lo);
            res.push(b'-');
            emit_bracket_char(&mut res, &hi);
        } else {
            emit_bracket_char(&mut res, &lo);
        }
    }
    res.push(b']');
    out.extend_from_slice(&res);
    j
}

/// Classify a translated pattern as a simple literal form.
fn literal_kind(p: &[u8]) -> Option<Kind> {
    let mut i = 0;
    let anchored_start = p.first() == Some(&b'^');
    if anchored_start {
        i = 1;
    }
    let mut lit = Vec::new();
    let mut anchored_end = false;
    while i < p.len() {
        let c = p[i];
        if c == b'\\' {
            let e = *p.get(i + 1)?;
            if !is_meta(e) {
                return None;
            }
            lit.push(e);
            i += 2;
            continue;
        }
        if c == b'$' && i + 1 == p.len() {
            anchored_end = true;
            break;
        }
        if is_meta(c) {
            return None;
        }
        lit.push(c);
        i += 1;
    }
    Some(match (anchored_start, anchored_end) {
        (false, false) if lit.is_empty() => Kind::Any,
        (false, false) => Kind::Lit(Finder::new(&lit)),
        (true, false) => Kind::Prefix(lit),
        (false, true) => Kind::Suffix(lit),
        (true, true) => Kind::Exact(lit),
    })
}

impl Re {
    /// Compile awk regex source text.
    pub fn new(src: &[u8], icase: bool) -> Result<Re, String> {
        let tr = translate(src);
        if !icase {
            if let Some(kind) = literal_kind(&tr) {
                return Ok(Re { kind });
            }
        }
        let cfg = Config { syntax: Syntax::Extended, icase, lone_paren: true, ..Config::default() };
        let rx = Regex::with_config(&[&tr[..]], &cfg).map_err(|e| e.msg)?;
        let cache = RefCell::new(rx.new_cache());
        Ok(Re { kind: Kind::Rx(rx, cache) })
    }

    pub fn is_match(&self, s: &[u8]) -> bool {
        match &self.kind {
            Kind::Any => true,
            Kind::Lit(f) => f.find(s).is_some(),
            Kind::Prefix(p) => s.starts_with(p),
            Kind::Suffix(p) => s.ends_with(p),
            Kind::Exact(p) => s == &p[..],
            Kind::Rx(r, c) => r.is_match_with(&mut c.borrow_mut(), s),
        }
    }

    /// Leftmost-longest match at or after `start`.
    #[inline]
    pub fn find_at(&self, s: &[u8], start: usize) -> Option<(usize, usize)> {
        if start > s.len() {
            return None;
        }
        match &self.kind {
            Kind::Any => Some((start, start)),
            Kind::Lit(f) => f.find(&s[start..]).map(|p| (start + p, start + p + f.needle().len())),
            Kind::Prefix(p) => (start == 0 && s.starts_with(p)).then_some((0, p.len())),
            Kind::Suffix(p) => {
                (s.len() >= p.len() && s.len() - p.len() >= start && s.ends_with(p)).then_some((s.len() - p.len(), s.len()))
            }
            Kind::Exact(p) => (start == 0 && s == &p[..]).then_some((0, s.len())),
            Kind::Rx(r, c) => r.find_at_with(&mut c.borrow_mut(), s, start),
        }
    }

    pub fn captures_at(&self, s: &[u8], start: usize) -> Option<Vec<Option<(usize, usize)>>> {
        match &self.kind {
            Kind::Rx(r, c) => r.captures_at_with(&mut c.borrow_mut(), s, start),
            _ => self.find_at(s, start).map(|m| vec![Some(m)]),
        }
    }

    pub fn groups(&self) -> usize {
        match &self.kind {
            Kind::Rx(r, _) => r.groups(),
            _ => 0,
        }
    }
}
