//! `sort` — GNU-compatible line sorting.
//!
//! Input is read into one buffer; lines are 24-byte records (address,
//! length, precomputed 64-bit key prefix). The prefix is an
//! order-preserving summary of the first sort key (leading bytes for text
//! keys, a sortable float encoding for numeric keys, month number, ...), so
//! most comparisons never touch the line data. Large inputs are decorated
//! and sorted in parallel chunks, then merged pairwise (stable). What
//! doesn't fit in memory is sorted a buffer at a time into temporary files,
//! which are then merged ([`merge_files`]).

use std::cmp::Ordering;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, Write};
use std::mem::MaybeUninit;
use std::path::{Path, PathBuf};

use crate::common::{
    self, HELP, HasArg, LongOpt, VERSION_OPT, err, lo, memchr, memrchr, usage_err, write_failed, Getopt,
};
use qcore::Ctx;

pub const APPLETS: &[(&str, crate::common::Applet)] = &[("sort", sort)];

const USAGE: &str = "\
Usage: sort [OPTION]... [FILE]...
Write sorted concatenation of all FILE(s) to standard output.
With no FILE, or when FILE is -, read standard input.

  -b, --ignore-leading-blanks  ignore leading blanks
  -d, --dictionary-order      consider only blanks and alphanumeric characters
  -f, --ignore-case           fold lower case to upper case characters
  -g, --general-numeric-sort  compare according to general numerical value
  -i, --ignore-nonprinting    consider only printable characters
  -M, --month-sort            compare (unknown) < 'JAN' < ... < 'DEC'
  -h, --human-numeric-sort    compare human readable numbers (e.g., 2K 1G)
  -n, --numeric-sort          compare according to string numerical value
  -R, --random-sort           shuffle, but group identical keys
  -r, --reverse               reverse the result of comparisons
  -V, --version-sort          natural sort of (version) numbers within text
  -c, --check                 check for sorted input; do not sort
  -C, --check=quiet           like -c, but do not report first bad line
  -k, --key=KEYDEF            sort via a key; KEYDEF gives location and type
  -m, --merge                 merge already sorted files; do not sort
  -o, --output=FILE           write result to FILE instead of standard output
  -s, --stable                stabilize sort by disabling last-resort comparison
  -S, --buffer-size=SIZE      use at most SIZE of memory (K unless it ends in
                                b, K, M, G, T or %); the rest of a bigger input
                                goes to temporary files
  -t, --field-separator=SEP   use SEP instead of non-blank to blank transition
  -T, --temporary-directory=DIR  put temporary files in DIR, not $TMPDIR; give
                                it more than once for several disks
  -u, --unique                output only the first of an equal run
  -z, --zero-terminated       line delimiter is NUL, not newline
      --batch-size=N          merge at most N temporary files at once
      --parallel=N            change the number of sorts run concurrently
      --files0-from=F         read input from the files named in NUL-terminated F
";

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Mode {
    #[default]
    Text,
    Num,
    Gen,
    Human,
    Month,
    Ver,
    Random,
}

#[derive(Clone, Copy, Default, Debug)]
struct KOpts {
    mode: Mode,
    bstart: bool,
    bend: bool,
    dict: bool,
    nonprint: bool,
    fold: bool,
    rev: bool,
}

impl KOpts {
    fn any(&self) -> bool {
        self.mode != Mode::Text || self.bstart || self.bend || self.dict || self.nonprint || self.fold || self.rev
    }
    fn filtered(&self) -> bool {
        self.dict || self.nonprint || self.fold
    }
}

#[derive(Clone, Debug)]
struct Key {
    /// 0-based start field.
    sf: usize,
    /// 0-based start char within the field.
    sc: usize,
    /// 0-based end field (usize::MAX = end of line).
    ef: usize,
    /// End char (0 = end of field).
    ec: usize,
    o: KOpts,
}

/// A line in a buffer that isn't touched while there are records of it.
#[derive(Clone, Copy)]
struct Rec {
    pk: u64,
    start: *const u8,
    len: usize,
}

// SAFETY: only for reading, and see above.
unsafe impl Send for Rec {}
unsafe impl Sync for Rec {}

impl Rec {
    fn new(line: &[u8]) -> Rec {
        Rec { pk: 0, start: line.as_ptr(), len: line.len() }
    }
}

struct Cfg {
    keys: Vec<Key>,
    tab: Option<u8>,
    blanks: [bool; 256],
    reverse: bool,
    stable: bool,
    unique: bool,
    seed: u64,
}

// ---------------------------------------------------------------------------
// Field extraction
// ---------------------------------------------------------------------------

impl Cfg {
    #[inline]
    fn line(&self, r: &Rec) -> &[u8] {
        // SAFETY: Rec::new had this slice, and its buffer is still there.
        unsafe { std::slice::from_raw_parts(r.start, r.len) }
    }

    fn begfield(&self, s: &[u8], k: &Key) -> usize {
        let lim = s.len();
        let mut p = 0;
        let mut sword = k.sf;
        if let Some(t) = self.tab {
            while p < lim && sword > 0 {
                sword -= 1;
                while p < lim && s[p] != t {
                    p += 1;
                }
                if p < lim {
                    p += 1;
                }
            }
        } else {
            while p < lim && sword > 0 {
                sword -= 1;
                while p < lim && self.blanks[s[p] as usize] {
                    p += 1;
                }
                while p < lim && !self.blanks[s[p] as usize] {
                    p += 1;
                }
            }
        }
        if k.o.bstart {
            while p < lim && self.blanks[s[p] as usize] {
                p += 1;
            }
        }
        p.saturating_add(k.sc).min(lim)
    }

    fn limfield(&self, s: &[u8], k: &Key) -> usize {
        let lim = s.len();
        if k.ef == usize::MAX {
            return lim;
        }
        let mut p = 0;
        let mut eword = k.ef;
        let echar = k.ec;
        if echar == 0 {
            eword += 1;
        }
        if let Some(t) = self.tab {
            while p < lim && eword > 0 {
                eword -= 1;
                while p < lim && s[p] != t {
                    p += 1;
                }
                if p < lim && (eword > 0 || echar > 0) {
                    p += 1;
                }
            }
        } else {
            while p < lim && eword > 0 {
                eword -= 1;
                while p < lim && self.blanks[s[p] as usize] {
                    p += 1;
                }
                while p < lim && !self.blanks[s[p] as usize] {
                    p += 1;
                }
            }
        }
        if echar != 0 {
            if k.o.bend {
                while p < lim && self.blanks[s[p] as usize] {
                    p += 1;
                }
            }
            p = p.saturating_add(echar).min(lim);
        }
        p
    }

    #[inline]
    fn key_slice<'s>(&self, s: &'s [u8], k: &Key) -> &'s [u8] {
        if k.sf == 0 && k.sc == 0 && k.ef == usize::MAX && !k.o.bstart {
            return s;
        }
        let b = self.begfield(s, k);
        let e = self.limfield(s, k);
        if e <= b { &s[b..b] } else { &s[b..e] }
    }

    #[inline]
    fn ignored(&self, o: &KOpts, c: u8) -> bool {
        // (With both it is -d, which keeps tabs.)
        if o.dict { !(c.is_ascii_alphanumeric() || self.blanks[c as usize]) } else { o.nonprint && !(0x20..0x7f).contains(&c) }
    }

    // -----------------------------------------------------------------------
    // Prefix keys
    // -----------------------------------------------------------------------

    fn prefix_of(&self, line: &[u8]) -> u64 {
        if self.keys.is_empty() {
            return prefix8(line);
        }
        let k = &self.keys[0];
        let s = self.key_slice(line, k);
        match k.o.mode {
            Mode::Text => {
                if !k.o.filtered() {
                    prefix8(s)
                } else {
                    let mut v = 0u64;
                    let mut n = 0;
                    for &c in s {
                        if self.ignored(&k.o, c) {
                            continue;
                        }
                        let c = if k.o.fold { c.to_ascii_uppercase() } else { c };
                        v = (v << 8) | c as u64;
                        n += 1;
                        if n == 8 {
                            break;
                        }
                    }
                    if n == 0 { 0 } else { v << (8 * (8 - n)) }
                }
            }
            Mode::Num => sortable(num_f64(s, &self.blanks)),
            Mode::Gen => gen_pk(s),
            Mode::Human => {
                let ord = unit_order(s, &self.blanks, k.o.fold);
                (((ord + 16) as u64) << 58) | (sortable(num_f64(s, &self.blanks)) >> 6)
            }
            Mode::Month => month(s, &self.blanks) as u64,
            Mode::Ver => 0,
            Mode::Random => self.hash(s, &k.o),
        }
    }

    fn hash(&self, s: &[u8], o: &KOpts) -> u64 {
        let mut h = self.seed ^ 0xcbf2_9ce4_8422_2325;
        for &c in s {
            if self.ignored(o, c) {
                continue;
            }
            let c = if o.fold { c.to_ascii_uppercase() } else { c };
            h ^= c as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
        let mut z = h;
        common::splitmix(&mut z)
    }

    // -----------------------------------------------------------------------
    // Comparison
    // -----------------------------------------------------------------------

    fn cmp_text(&self, a: &[u8], b: &[u8], o: &KOpts) -> Ordering {
        if !o.filtered() {
            return a.cmp(b);
        }
        let (mut i, mut j) = (0, 0);
        loop {
            while i < a.len() && self.ignored(o, a[i]) {
                i += 1;
            }
            while j < b.len() && self.ignored(o, b[j]) {
                j += 1;
            }
            if i >= a.len() || j >= b.len() {
                break;
            }
            let (x, y) = if o.fold { (a[i].to_ascii_uppercase(), b[j].to_ascii_uppercase()) } else { (a[i], b[j]) };
            if x != y {
                return x.cmp(&y);
            }
            i += 1;
            j += 1;
        }
        (i < a.len()).cmp(&(j < b.len()))
    }

    /// What `-d`, `-i` and `-f` leave of a key.
    fn filter(&self, s: &[u8], o: &KOpts) -> Vec<u8> {
        s.iter().filter(|&&c| !self.ignored(o, c)).map(|c| if o.fold { c.to_ascii_uppercase() } else { *c }).collect()
    }

    fn cmp_key(&self, a: &[u8], b: &[u8], k: &Key) -> Ordering {
        let x = self.key_slice(a, k);
        let y = self.key_slice(b, k);
        let o = match k.o.mode {
            Mode::Text => self.cmp_text(x, y, &k.o),
            Mode::Num => numcmp(x, y, &self.blanks),
            Mode::Gen => gen_pk(x).cmp(&gen_pk(y)),
            Mode::Human => unit_order(x, &self.blanks, k.o.fold)
                .cmp(&unit_order(y, &self.blanks, k.o.fold))
                .then_with(|| numcmp(x, y, &self.blanks)),
            Mode::Month => month(x, &self.blanks).cmp(&month(y, &self.blanks)),
            Mode::Ver if k.o.filtered() => filevercmp(&self.filter(x, &k.o), &self.filter(y, &k.o)),
            Mode::Ver => filevercmp(x, y),
            Mode::Random => self.hash(x, &k.o).cmp(&self.hash(y, &k.o)).then_with(|| self.cmp_text(x, y, &k.o)),
        };
        if k.o.rev { o.reverse() } else { o }
    }

    /// Key comparison only (no last resort).
    fn cmp_keys(&self, a: &Rec, b: &Rec) -> Ordering {
        if self.keys.is_empty() {
            return a.pk.cmp(&b.pk).then_with(|| self.line(a).cmp(self.line(b)));
        }
        let k0 = &self.keys[0];
        let o = a.pk.cmp(&b.pk);
        if o != Ordering::Equal {
            return if k0.o.rev { o.reverse() } else { o };
        }
        let (la, lb) = (self.line(a), self.line(b));
        for k in &self.keys {
            let o = self.cmp_key(la, lb, k);
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    }

    /// Full comparison (keys, then last-resort byte comparison).
    #[inline]
    fn compare(&self, a: &Rec, b: &Rec) -> Ordering {
        if self.keys.is_empty() {
            let o = a.pk.cmp(&b.pk).then_with(|| self.line(a).cmp(self.line(b)));
            return if self.reverse { o.reverse() } else { o };
        }
        let o = self.cmp_keys(a, b);
        if o != Ordering::Equal || self.stable || self.unique {
            return o;
        }
        let o = self.line(a).cmp(self.line(b));
        if self.reverse { o.reverse() } else { o }
    }

    fn decorate(&self, recs: &mut [Rec]) {
        for r in recs.iter_mut() {
            r.pk = self.prefix_of(self.line(r));
        }
    }
}

#[inline]
fn prefix8(s: &[u8]) -> u64 {
    if s.len() >= 8 {
        u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
    } else {
        let mut b = [0u8; 8];
        b[..s.len()].copy_from_slice(s);
        u64::from_be_bytes(b)
    }
}

/// Order-preserving u64 encoding of a float (-0 normalised to +0).
#[inline]
fn sortable(v: f64) -> u64 {
    let v = if v == 0.0 { 0.0 } else { v };
    let b = v.to_bits();
    if b >> 63 == 1 { !b } else { b | (1 << 63) }
}

// ---------------------------------------------------------------------------
// Numeric parsing (-n, -h)
// ---------------------------------------------------------------------------

struct NumParts<'a> {
    neg: bool,
    int: &'a [u8],
    frac: &'a [u8],
    /// Raw digits/point span (for float conversion).
    raw: &'a [u8],
}

fn num_parts<'a>(s: &'a [u8], blanks: &[bool; 256]) -> NumParts<'a> {
    let mut i = 0;
    while i < s.len() && blanks[s[i] as usize] {
        i += 1;
    }
    let neg = s.get(i) == Some(&b'-');
    if neg {
        i += 1;
    }
    let st = i;
    while i < s.len() && s[i].is_ascii_digit() {
        i += 1;
    }
    let mut int = &s[st..i];
    while let [b'0', rest @ ..] = int {
        int = rest;
    }
    let mut frac: &[u8] = &[];
    if s.get(i) == Some(&b'.') {
        i += 1;
        let fs = i;
        while i < s.len() && s[i].is_ascii_digit() {
            i += 1;
        }
        frac = &s[fs..i];
        while let [rest @ .., b'0'] = frac {
            frac = rest;
        }
    }
    let zero = int.is_empty() && frac.is_empty();
    NumParts { neg: neg && !zero, int, frac, raw: &s[st..i] }
}

/// Exact GNU `-n` comparison (arbitrary length numbers).
fn numcmp(a: &[u8], b: &[u8], blanks: &[bool; 256]) -> Ordering {
    let x = num_parts(a, blanks);
    let y = num_parts(b, blanks);
    match (x.neg, y.neg) {
        (false, true) => Ordering::Greater,
        (true, false) => Ordering::Less,
        (neg, _) => {
            let m = x.int.len().cmp(&y.int.len()).then(x.int.cmp(y.int)).then(x.frac.cmp(y.frac));
            if neg { m.reverse() } else { m }
        }
    }
}

/// Correctly rounded float value of a `-n` number (monotone in the exact
/// value, so it is a valid prefix key).
fn num_f64(s: &[u8], blanks: &[bool; 256]) -> f64 {
    let p = num_parts(s, blanks);
    if p.int.is_empty() && p.frac.is_empty() {
        return 0.0;
    }
    let v = if p.int.len() + p.frac.len() <= 15 {
        let mut n: u64 = 0;
        for &c in p.int.iter().chain(p.frac.iter()) {
            n = n * 10 + (c - b'0') as u64;
        }
        n as f64 / POW10[p.frac.len()]
    } else {
        std::str::from_utf8(p.raw).ok().and_then(|t| t.parse::<f64>().ok()).unwrap_or(0.0)
    };
    if p.neg { -v } else { v }
}

const POW10: [f64; 16] = [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15];

/// GNU find_unit_order for `-h`; with `-f`, `m` is `M` too.
fn unit_order(s: &[u8], blanks: &[bool; 256], fold: bool) -> i32 {
    let mut i = 0;
    while i < s.len() && blanks[s[i] as usize] {
        i += 1;
    }
    let neg = s.get(i) == Some(&b'-');
    if neg {
        i += 1;
    }
    let mut maxd = b'0';
    let mut seen_point = false;
    while i < s.len() {
        let c = s[i];
        if c.is_ascii_digit() {
            maxd = maxd.max(c);
        } else if c == b'.' && !seen_point {
            seen_point = true;
        } else {
            break;
        }
        i += 1;
    }
    if maxd > b'0' {
        let ord = match s.get(i).map(|c| if fold { c.to_ascii_uppercase() } else { *c }).as_ref() {
            Some(b'K') | Some(b'k') => 1,
            Some(b'M') => 2,
            Some(b'G') => 3,
            Some(b'T') => 4,
            Some(b'P') => 5,
            Some(b'E') => 6,
            Some(b'Z') => 7,
            Some(b'Y') => 8,
            Some(b'R') => 9,
            Some(b'Q') => 10,
            _ => 0,
        };
        if neg { -ord } else { ord }
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// General numeric (-g)
// ---------------------------------------------------------------------------

/// strtod-like parse; None = conversion error.
fn gen_parse(s: &[u8]) -> Option<f64> {
    let mut i = 0;
    while i < s.len() && matches!(s[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
        i += 1;
    }
    let mut neg = false;
    if i < s.len() && (s[i] == b'+' || s[i] == b'-') {
        neg = s[i] == b'-';
        i += 1;
    }
    let rest = &s[i..];
    let lower3: Vec<u8> = rest.iter().take(3).map(|c| c.to_ascii_lowercase()).collect();
    let v = if lower3 == b"inf" {
        f64::INFINITY
    } else if lower3 == b"nan" {
        f64::NAN
    } else if rest.len() >= 2 && rest[0] == b'0' && (rest[1] | 0x20) == b'x' && hexfloat(&rest[2..]).is_some() {
        hexfloat(&rest[2..])?
    } else {
        let st = i;
        let mut digits = 0;
        while i < s.len() && s[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
        if i < s.len() && s[i] == b'.' {
            i += 1;
            while i < s.len() && s[i].is_ascii_digit() {
                i += 1;
                digits += 1;
            }
        }
        if digits == 0 {
            return None;
        }
        if i < s.len() && (s[i] | 0x20) == b'e' {
            let mut j = i + 1;
            if j < s.len() && (s[j] == b'+' || s[j] == b'-') {
                j += 1;
            }
            if j < s.len() && s[j].is_ascii_digit() {
                while j < s.len() && s[j].is_ascii_digit() {
                    j += 1;
                }
                i = j;
            }
        }
        std::str::from_utf8(&s[st..i]).ok()?.parse::<f64>().ok()?
    };
    Some(if neg { -v } else { v })
}

fn hexfloat(s: &[u8]) -> Option<f64> {
    let mut i = 0;
    let mut v = 0f64;
    let mut digits = 0;
    let mut exp: i32 = 0;
    while i < s.len() && s[i].is_ascii_hexdigit() {
        v = v * 16.0 + (s[i] as char).to_digit(16)? as f64;
        i += 1;
        digits += 1;
    }
    if i < s.len() && s[i] == b'.' {
        i += 1;
        while i < s.len() && s[i].is_ascii_hexdigit() {
            v = v * 16.0 + (s[i] as char).to_digit(16)? as f64;
            exp -= 4;
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    if i < s.len() && (s[i] | 0x20) == b'p' {
        let mut j = i + 1;
        let mut eneg = false;
        if j < s.len() && (s[j] == b'+' || s[j] == b'-') {
            eneg = s[j] == b'-';
            j += 1;
        }
        let st = j;
        let mut e: i32 = 0;
        while j < s.len() && s[j].is_ascii_digit() {
            e = e.saturating_mul(10).saturating_add((s[j] - b'0') as i32);
            j += 1;
        }
        if j > st {
            exp = exp.saturating_add(if eneg { -e } else { e });
        }
    }
    Some(v * 2f64.powi(exp))
}

/// Total-order key for -g: errors < NaN < numbers.
fn gen_pk(s: &[u8]) -> u64 {
    match gen_parse(s) {
        None => 0,
        Some(v) if v.is_nan() => 1,
        Some(v) => sortable(v),
    }
}

// ---------------------------------------------------------------------------
// Month (-M)
// ---------------------------------------------------------------------------

fn month(s: &[u8], blanks: &[bool; 256]) -> u32 {
    const M: [&[u8; 3]; 12] =
        [b"JAN", b"FEB", b"MAR", b"APR", b"MAY", b"JUN", b"JUL", b"AUG", b"SEP", b"OCT", b"NOV", b"DEC"];
    let mut i = 0;
    while i < s.len() && blanks[s[i] as usize] {
        i += 1;
    }
    if s.len() < i + 3 {
        return 0;
    }
    let t = [s[i].to_ascii_uppercase(), s[i + 1].to_ascii_uppercase(), s[i + 2].to_ascii_uppercase()];
    M.iter().position(|m| **m == t).map(|p| p as u32 + 1).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Version comparison (gnulib filevercmp)
// ---------------------------------------------------------------------------

fn file_prefixlen(s: &[u8]) -> usize {
    let n = s.len();
    let mut prefixlen = 0;
    let mut i = 0;
    loop {
        if i == n {
            return prefixlen;
        }
        i += 1;
        prefixlen = i;
        while i + 1 < n && s[i] == b'.' && (s[i + 1].is_ascii_alphabetic() || s[i + 1] == b'~') {
            i += 2;
            while i < n && (s[i].is_ascii_alphanumeric() || s[i] == b'~') {
                i += 1;
            }
        }
    }
}

fn ver_order(s: &[u8], pos: usize) -> i32 {
    if pos >= s.len() {
        return -1;
    }
    let c = s[pos];
    if c.is_ascii_digit() {
        0
    } else if c.is_ascii_alphabetic() {
        c as i32
    } else if c == b'~' {
        -2
    } else {
        c as i32 + 256
    }
}

fn verrevcmp(a: &[u8], b: &[u8]) -> i32 {
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        let mut first_diff = 0i32;
        while (i < a.len() && !a[i].is_ascii_digit()) || (j < b.len() && !b[j].is_ascii_digit()) {
            let x = ver_order(a, i);
            let y = ver_order(b, j);
            if x != y {
                return x - y;
            }
            i += 1;
            j += 1;
        }
        while i < a.len() && a[i] == b'0' {
            i += 1;
        }
        while j < b.len() && b[j] == b'0' {
            j += 1;
        }
        while i < a.len() && j < b.len() && a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            if first_diff == 0 {
                first_diff = a[i] as i32 - b[j] as i32;
            }
            i += 1;
            j += 1;
        }
        if i < a.len() && a[i].is_ascii_digit() {
            return 1;
        }
        if j < b.len() && b[j].is_ascii_digit() {
            return -1;
        }
        if first_diff != 0 {
            return first_diff;
        }
    }
    0
}

/// GNU `filevercmp` (used by `sort -V` and `ls -v`).
pub fn filevercmp(a: &[u8], b: &[u8]) -> Ordering {
    if a.is_empty() || b.is_empty() {
        return (!a.is_empty()).cmp(&!b.is_empty());
    }
    if a[0] == b'.' {
        if b[0] != b'.' {
            return Ordering::Less;
        }
        let (ad, bd) = (a.len() == 1, b.len() == 1);
        if ad || bd {
            return bd.cmp(&ad);
        }
        let add = a.len() == 2 && a[1] == b'.';
        let bdd = b.len() == 2 && b[1] == b'.';
        if add || bdd {
            return bdd.cmp(&add);
        }
    } else if b[0] == b'.' {
        return Ordering::Greater;
    }
    let ap = file_prefixlen(a);
    let bp = file_prefixlen(b);
    let one_pass = ap == a.len() && bp == b.len();
    let mut r = verrevcmp(&a[..ap], &b[..bp]);
    if r == 0 && !one_pass {
        r = verrevcmp(a, b);
    }
    r.cmp(&0)
}

// ---------------------------------------------------------------------------
// Option parsing
// ---------------------------------------------------------------------------

fn set_opt(o: &mut KOpts, c: char, start: Option<bool>) -> bool {
    match c {
        'b' => match start {
            None => {
                o.bstart = true;
                o.bend = true;
            }
            Some(true) => o.bstart = true,
            Some(false) => o.bend = true,
        },
        'd' => o.dict = true,
        'f' => o.fold = true,
        'i' => o.nonprint = true,
        'r' => o.rev = true,
        'n' => o.mode = Mode::Num,
        'g' => o.mode = Mode::Gen,
        'h' => o.mode = Mode::Human,
        'M' => o.mode = Mode::Month,
        'V' if o.mode == Mode::Random => {}
        'V' => o.mode = Mode::Ver,
        'R' => o.mode = Mode::Random,
        _ => return false,
    }
    true
}

fn parse_key(spec: &str) -> Result<(Key, String), String> {
    let bad = |m: &str| format!("{m}: invalid field specification {}", common::squote(spec));
    let b = spec.as_bytes();
    let mut i = 0;
    let num = |i: &mut usize| -> Option<usize> {
        let st = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        if st == *i { None } else { Some(spec[st..*i].parse::<usize>().unwrap_or(usize::MAX)) }
    };
    let mut o = KOpts::default();
    let mut letters = String::new();
    let sf = num(&mut i).ok_or_else(|| bad("invalid number at field start"))?;
    if sf == 0 {
        return Err(bad("field number is zero"));
    }
    let mut sc = 0;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        sc = num(&mut i).ok_or_else(|| bad("invalid number after '.'"))?;
        if sc == 0 {
            return Err(bad("character offset is zero"));
        }
        sc -= 1;
    }
    while i < b.len() && set_opt(&mut o, b[i] as char, Some(true)) {
        letters.push(b[i] as char);
        i += 1;
    }
    let (mut ef, mut ec) = (usize::MAX, 0);
    if i < b.len() && b[i] == b',' {
        i += 1;
        ef = num(&mut i).ok_or_else(|| bad("invalid number after ','"))?;
        if ef == 0 {
            return Err(bad("field number is zero"));
        }
        ef -= 1;
        if i < b.len() && b[i] == b'.' {
            i += 1;
            ec = num(&mut i).ok_or_else(|| bad("invalid number after '.'"))?;
        }
        while i < b.len() && set_opt(&mut o, b[i] as char, Some(false)) {
            letters.push(b[i] as char);
            i += 1;
        }
    }
    if i < b.len() {
        return Err(bad("stray character in field spec"));
    }
    Ok((Key { sf: sf - 1, sc, ef, ec, o }, letters))
}

/// What GNU says about options that can't go together in one key: only one
/// way to compare numbers or months, and then nothing that leaves out
/// characters. (`-R` and `-V` can: it is `-R` then.)
fn incompatible(letters: &str) -> Option<String> {
    let has = |c: char| letters.contains(c);
    let orders = "ghMn".chars().filter(|&c| has(c)).count() + "diRV".chars().any(has) as usize;
    let shown = |c: &char| has(*c) && !(*c == 'i' && has('d'));
    (orders > 1).then(|| format!("options '-{}' are incompatible", "dfghiMnRV".chars().filter(shown).collect::<String>()))
}

const L_CHECK: char = '\u{E100}';
const L_RANDSRC: char = '\u{E101}';
const L_PARALLEL: char = '\u{E102}';
const L_DEBUG: char = '\u{E103}';
const L_FILES0: char = '\u{E104}';
const L_SORT: char = '\u{E105}';
const L_IGNORE_ARG: char = '\u{E106}';
const L_BATCH: char = '\u{E10F}';

#[derive(PartialEq, Eq, Clone, Copy)]
enum Check {
    No,
    Diagnose,
    Quiet,
}

pub fn sort(args: &[String], ctx: &mut Ctx) -> i32 {
    const LONG: &[LongOpt] = &[
        lo("numeric-sort", HasArg::No, 'n'),
        lo("general-numeric-sort", HasArg::No, 'g'),
        lo("human-numeric-sort", HasArg::No, 'h'),
        lo("version-sort", HasArg::No, 'V'),
        lo("month-sort", HasArg::No, 'M'),
        lo("reverse", HasArg::No, 'r'),
        lo("ignore-case", HasArg::No, 'f'),
        lo("dictionary-order", HasArg::No, 'd'),
        lo("ignore-nonprinting", HasArg::No, 'i'),
        lo("ignore-leading-blanks", HasArg::No, 'b'),
        lo("unique", HasArg::No, 'u'),
        lo("stable", HasArg::No, 's'),
        lo("check", HasArg::Opt, L_CHECK),
        lo("merge", HasArg::No, 'm'),
        lo("output", HasArg::Req, 'o'),
        lo("field-separator", HasArg::Req, 't'),
        lo("key", HasArg::Req, 'k'),
        lo("zero-terminated", HasArg::No, 'z'),
        lo("random-sort", HasArg::No, 'R'),
        lo("random-source", HasArg::Req, L_RANDSRC),
        lo("parallel", HasArg::Req, L_PARALLEL),
        lo("buffer-size", HasArg::Req, 'S'),
        lo("temporary-directory", HasArg::Req, 'T'),
        lo("debug", HasArg::No, L_DEBUG),
        lo("files0-from", HasArg::Req, L_FILES0),
        lo("sort", HasArg::Req, L_SORT),
        lo("batch-size", HasArg::Req, L_BATCH),
        lo("compress-program", HasArg::Req, L_IGNORE_ARG),
    ];
    let prog = "sort";
    let mut g = Getopt::new(args, "nghVMrfdibusmo:t:k:zRcCS:T:y", LONG);
    let mut gopts = KOpts::default();
    let mut gletters = String::new();
    let mut keys: Vec<(Key, String)> = Vec::new();
    let mut check = Check::No;
    let mut output: Option<String> = None;
    let mut tab: Option<u8> = None;
    let mut delim = b'\n';
    let mut stable = false;
    let mut unique = false;
    let mut rand_src: Option<String> = None;
    let mut parallel: usize = usize::MAX;
    let mut files0: Option<String> = None;
    let mut memory: Option<u64> = None;
    let mut temp: Vec<(PathBuf, String)> = Vec::new();
    let mut batch = 128;
    while let Some(r) = g.next() {
        let (c, val) = match r {
            Ok(x) => x,
            Err(e) => {
                usage_err(ctx.stderr, prog, e);
                return 2;
            }
        };
        let val = val.unwrap_or_default();
        match c {
            'b' | 'd' | 'f' | 'i' | 'r' | 'n' | 'g' | 'h' | 'M' | 'V' | 'R' => {
                set_opt(&mut gopts, c, None);
                gletters.push(c);
            }
            'u' => unique = true,
            's' => stable = true,
            'm' => {}
            'c' => check = Check::Diagnose,
            'C' => check = Check::Quiet,
            L_CHECK => {
                check = match val.as_str() {
                    "" | "diagnose-first" => Check::Diagnose,
                    "quiet" | "silent" => Check::Quiet,
                    _ => {
                        usage_err(ctx.stderr, prog, format!("invalid argument {} for '--check'", common::squote(&val)));
                        return 2;
                    }
                }
            }
            'o' => output = Some(val),
            't' => {
                let b = val.as_bytes();
                let t = if b.is_empty() {
                    err(ctx.stderr, prog, "empty tab");
                    return 2;
                } else if val == "\\0" {
                    0
                } else if b.len() > 1 {
                    err(ctx.stderr, prog, format!("multi-character tab {}", common::squote(&val)));
                    return 2;
                } else {
                    b[0]
                };
                if tab.is_some() && tab != Some(t) {
                    err(ctx.stderr, prog, "incompatible tabs");
                    return 2;
                }
                tab = Some(t);
            }
            'k' => match parse_key(&val) {
                Ok(k) => keys.push(k),
                Err(e) => {
                    err(ctx.stderr, prog, e);
                    return 2;
                }
            },
            'z' => delim = 0,
            'S' => match parse_size(&val) {
                Some(n) => memory = Some(n),
                None => {
                    let what = if val.starts_with(|c: char| c.is_ascii_digit()) { "invalid suffix in" } else { "invalid" };
                    err(ctx.stderr, prog, format!("{what} -S argument {}", common::squote(&val)));
                    return 2;
                }
            },
            'T' => temp.push((qcore::resolve(ctx.cwd, &val), val)),
            L_BATCH => match val.parse::<usize>() {
                Ok(n) if n >= 2 => batch = n,
                Ok(_) => {
                    err(ctx.stderr, prog, format!("invalid --batch-size argument {}", common::squote(&val)));
                    err(ctx.stderr, prog, "minimum --batch-size argument is '2'");
                    return 2;
                }
                Err(_) => {
                    err(ctx.stderr, prog, format!("invalid --batch-size argument {}", common::squote(&val)));
                    return 2;
                }
            },
            'y' | L_IGNORE_ARG | L_DEBUG => {}
            L_RANDSRC => rand_src = Some(val),
            L_PARALLEL => match val.parse::<usize>() {
                Ok(n) if n > 0 => parallel = n,
                _ => {
                    err(ctx.stderr, prog, format!("invalid number of parallel threads: {}", common::squote(&val)));
                    return 2;
                }
            },
            L_FILES0 => files0 = Some(val),
            L_SORT => {
                let m = match val.as_str() {
                    "general-numeric" => 'g',
                    "human-numeric" => 'h',
                    "month" => 'M',
                    "numeric" => 'n',
                    "random" => 'R',
                    "version" => 'V',
                    _ => {
                        usage_err(ctx.stderr, prog, format!("invalid argument {} for '--sort'", common::squote(&val)));
                        return 2;
                    }
                };
                set_opt(&mut gopts, m, None);
                gletters.push(m);
            }
            HELP => return common::help(ctx.stdout, USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    }
    let mut files = g.operands();
    if let Some(f0) = files0 {
        if !files.is_empty() {
            usage_err(ctx.stderr, prog, format!("extra operand {}\nfile operands cannot be combined with --files0-from", common::squote(&files[0])));
            return 2;
        }
        match common::read_input(&mut *ctx.stdin, ctx.cwd, &f0) {
            Ok(d) => {
                for n in d.split(|&c| c == 0) {
                    if !n.is_empty() {
                        files.push(String::from_utf8_lossy(n).into_owned());
                    }
                }
            }
            Err(e) => {
                err(ctx.stderr, prog, format!("cannot open {} for reading: {}", common::squote(&f0), qcore::strerror(&e)));
                return 2;
            }
        }
    }
    if files.is_empty() {
        files.push("-".to_string());
    }
    if check != Check::No && files.len() > 1 {
        usage_err(ctx.stderr, prog, format!("extra operand {} not allowed with -{}", common::squote(&files[1]), if check == Check::Quiet { 'C' } else { 'c' }));
        return 2;
    }

    // Keys: inherit global options when a key has none.
    let mut wrong = None;
    let mut keyv: Vec<Key> = keys
        .into_iter()
        .map(|(mut k, letters)| {
            if k.o.any() {
                wrong = wrong.take().or_else(|| incompatible(&letters));
            } else {
                k.o = gopts;
                wrong = wrong.take().or_else(|| incompatible(&gletters));
            }
            k
        })
        .collect();
    let mut global_rev = gopts.rev;
    if keyv.is_empty() {
        let mut go = gopts;
        go.rev = false;
        if go.any() {
            go.rev = gopts.rev;
            wrong = incompatible(&gletters);
            keyv.push(Key { sf: 0, sc: 0, ef: usize::MAX, ec: 0, o: go });
        }
    }
    if keyv.is_empty() && gopts.rev {
        global_rev = true;
    }
    if let Some(m) = wrong {
        err(ctx.stderr, prog, m);
        return 2;
    }

    // Seed for -R.
    let mut seed = common::random_seed();
    if let Some(rs) = &rand_src {
        match common::open_input(&mut *ctx.stdin, ctx.cwd, rs) {
            Ok(mut src) => {
                let mut b = [0u8; 8];
                let _ = src.read(&mut b);
                seed = u64::from_le_bytes(b);
            }
            Err(e) => {
                common::file_err(ctx.stderr, prog, rs, &e);
                return 2;
            }
        }
    }

    let mut blanks = [false; 256];
    blanks[b' ' as usize] = true;
    blanks[b'\t' as usize] = true;
    if delim == 0 {
        blanks[b'\n' as usize] = true;
    }
    let cfg = Cfg { keys: keyv, tab, blanks, reverse: global_rev, stable, unique, seed };
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(parallel).min(64);
    let memory = memory.unwrap_or_else(default_memory).clamp(1 << 20, 1 << 46) as usize;

    if check != Check::No {
        // A block at a time, with the last line of the one before.
        let mut line = 0;
        let mut disorder = None;
        let r = read_inputs(&mut *ctx.stdin, ctx.cwd, &files, delim, memory.min(256 << 20), &mut |data, last| {
            let (recs, _) = records(&cfg, &data[..memrchr(delim, data).map_or(0, |e| e + 1)], delim, threads, false);
            for w in recs.windows(2) {
                line += 1;
                let o = cfg.compare(&w[0], &w[1]);
                if o == Ordering::Greater || (unique && o == Ordering::Equal) {
                    disorder = Some((line + 1, String::from_utf8_lossy(cfg.line(&w[1])).into_owned()));
                    return Err(Fail::Status(1));
                }
            }
            if let (false, Some(r)) = (last, recs.last()) {
                let keep = r.start as usize - data.as_ptr() as usize;
                drop(recs);
                data.drain(..keep);
            }
            Ok(())
        });
        if let (Some((n, text)), Check::Diagnose) = (disorder, check) {
            err(ctx.stderr, prog, format!("{}:{n}: disorder: {text}", files[0]));
        }
        return r.map_or_else(|f| f.report(ctx.stderr), |_| 0);
    }

    // What fits is sorted in memory, else it goes to temporary files.
    let mut temps = Temps { dirs: temp, tmpdir: ["TMPDIR", "TMP", "TEMP"].iter().find_map(|v| ctx.var(v).filter(|d| !d.is_empty())).map(|d| (qcore::resolve(ctx.cwd, d), d.to_string())), made: 0 };
    let mut runs: Vec<File> = Vec::new();
    let mut all: Vec<u8> = Vec::new();
    let r = read_inputs(&mut *ctx.stdin, ctx.cwd, &files, delim, memory, &mut |data, last| {
        if last && runs.is_empty() {
            all = std::mem::take(data);
            return Ok(());
        }
        let end = memrchr(delim, data).map_or(0, |e| e + 1);
        if end > 0 {
            let recs = sorted(&cfg, &data[..end], delim, threads);
            runs.push(temps.write(|w| emit(&cfg, &recs, delim, threads, w, &mut None))?);
            drop(recs);
            data.drain(..end);
        }
        Ok(())
    });
    if let Err(f) = r {
        return f.report(ctx.stderr);
    }
    // Too many to merge at once: some first.
    while runs.len() > batch {
        let mut fewer = Vec::new();
        let mut left = runs.into_iter().peekable();
        while left.peek().is_some() {
            let some: Vec<File> = left.by_ref().take(batch).collect();
            match temps.write(|w| merge_files(&cfg, some, delim, memory, threads, w)) {
                Ok(f) => fewer.push(f),
                Err(f) => return f.report(ctx.stderr),
            }
        }
        runs = fewer;
    }
    let recs = sorted(&cfg, &all, delim, threads);
    if qcore::interrupted() {
        return 130;
    }
    let mut runs = Some(runs).filter(|r| !r.is_empty());
    let mut write_out = |w: &mut dyn Write| match runs.take() {
        Some(files) => merge_files(&cfg, files, delim, memory, threads, w),
        None => emit(&cfg, &recs, delim, threads, w, &mut None),
    };

    // Output.
    let res = match output.as_deref() {
        None => write_out(&mut *ctx.stdout),
        Some(name) => match common::special_output(name) {
            Some(qcore::Dev::Stdout) | Some(qcore::Dev::Tty) => write_out(&mut *ctx.stdout),
            Some(qcore::Dev::Stderr) => write_out(&mut *ctx.stderr),
            Some(qcore::Dev::Clipboard) => write_out(&mut qcore::clipboard::Writer::default()),
            Some(_) => Ok(()),
            None => match common::create_output(ctx.cwd, name, false) {
                Ok(mut f) => write_out(&mut f),
                Err(e) => {
                    err(ctx.stderr, prog, format!("open failed: {}: {}", name, qcore::strerror(&e)));
                    return 2;
                }
            },
        },
    };
    match res {
        Ok(()) => 0,
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => 130,
        Err(e) => {
            let c = write_failed(ctx.stderr, prog, &e);
            if c == 1 { 2 } else { c }
        }
    }
}

/// Write sorted lines; `prev` is the last one written, for -u.
fn emit(cfg: &Cfg, recs: &[Rec], delim: u8, threads: usize, w: &mut dyn Write, prev: &mut Option<Rec>) -> std::io::Result<()> {
    let before = prev.take();
    *prev = recs.last().copied().or(before);
    // For -u without those equal to the line before.
    let put = |recs: &[Rec], mut before: Option<Rec>, out: &mut dyn Write| -> std::io::Result<()> {
        for r in recs {
            if cfg.unique {
                if before.as_ref().is_some_and(|p| cfg.cmp_keys(p, r) == Ordering::Equal) {
                    continue;
                }
                before = Some(*r);
            }
            out.write_all(cfg.line(r))?;
            out.write_all(&[delim])?;
        }
        Ok(())
    };
    let stopped = || std::io::Error::from(std::io::ErrorKind::Interrupted);
    if recs.len() < PAR_THRESHOLD || threads <= 1 {
        let mut out = BufWriter::with_capacity(common::BUF * 4, w);
        let mut before = before;
        for (n, part) in recs.chunks(0x10000).enumerate() {
            put(part, before, &mut out)?;
            before = part.last().copied();
            if n > 0 && qcore::interrupted() {
                return Err(stopped());
            }
        }
        return out.flush();
    }
    // The lines are all over memory, and fetching them is most of the work:
    // threads put them together in pieces of about 2 MiB, written in turn.
    let threads = threads.min(8);
    let some = &recs[..1000];
    let each = ((2 << 20) / (1 + some.iter().map(|r| r.len + 1).sum::<usize>() / some.len())).clamp(1, 1 << 16);
    std::thread::scope(|s| {
        let from: Vec<_> = (0..threads)
            .map(|t| {
                let (full, from) = std::sync::mpsc::sync_channel::<Vec<u8>>(1);
                let (back, empty) = std::sync::mpsc::channel::<Vec<u8>>();
                s.spawn(move || {
                    for n in (t..recs.len().div_ceil(each)).step_by(threads) {
                        let mut buf = empty.try_recv().unwrap_or_default();
                        buf.clear();
                        let at = n * each;
                        let before = if at == 0 { before } else { Some(recs[at - 1]) };
                        let _ = put(&recs[at..recs.len().min(at + each)], before, &mut buf);
                        if full.send(buf).is_err() {
                            return;
                        }
                    }
                });
                (from, back)
            })
            .collect();
        for n in 0..recs.len().div_ceil(each) {
            let (from, back) = &from[n % threads];
            let buf = from.recv().map_err(|_| stopped())?;
            w.write_all(&buf)?;
            let _ = back.send(buf);
            if qcore::interrupted() {
                return Err(stopped());
            }
        }
        w.flush()
    })
}

// ---------------------------------------------------------------------------
// Sorting engine
// ---------------------------------------------------------------------------

const PAR_THRESHOLD: usize = 200_000;

/// The lines of `data`, which ends with the delimiter, with their prefixes,
/// in pieces between the bounds that are sorted if `sort`.
fn records(cfg: &Cfg, data: &[u8], delim: u8, threads: usize, sort: bool) -> (Vec<Rec>, Vec<usize>) {
    // One for each thread, if that is worth it.
    let pieces = threads.min(data.len() >> 21).max(1);
    let mut parts = Vec::with_capacity(pieces);
    let mut rest = data;
    for left in (1..=pieces).rev() {
        let at = rest.len() / left;
        let end = if left == 1 { rest.len() } else { memchr(delim, &rest[at..]).map_or(rest.len(), |e| at + e + 1) };
        let (part, r) = rest.split_at(end);
        parts.push(part);
        rest = r;
    }
    let counts: Vec<usize> = std::thread::scope(|s| {
        let of: Vec<_> = parts[1..].iter().map(|&p| s.spawn(move || common::memcount(delim, p))).collect();
        let first = common::memcount(delim, parts[0]);
        std::iter::once(first).chain(of.into_iter().map(|t| t.join().unwrap_or(0))).collect()
    });
    let mut bounds = vec![0];
    bounds.extend(counts.iter().scan(0, |n, c| {
        *n += c;
        Some(*n)
    }));
    let total = bounds[pieces];
    let mut recs: Vec<Rec> = Vec::with_capacity(total);
    std::thread::scope(|s| {
        let mut rest = &mut recs.spare_capacity_mut()[..total];
        for (n, (&part, &count)) in parts.iter().zip(&counts).enumerate() {
            let (to, r) = rest.split_at_mut(count);
            rest = r;
            let mut fill = move || {
                let mut at = 0;
                for r in to.iter_mut() {
                    let e = memchr(delim, &part[at..]).map_or(part.len(), |k| at + k);
                    r.write(Rec::new(&part[at..e]));
                    at = e + 1;
                }
                // SAFETY: every one was just written.
                let recs = unsafe { &mut *(to as *mut [MaybeUninit<Rec>] as *mut [Rec]) };
                cfg.decorate(recs);
                if sort {
                    recs.sort_by(|a, b| cfg.compare(a, b));
                }
            };
            if n + 1 < pieces {
                s.spawn(fill);
            } else {
                fill();
            }
        }
    });
    // SAFETY: the pieces are all of them, and all were filled.
    unsafe { recs.set_len(total) };
    (recs, bounds)
}

fn sorted(cfg: &Cfg, data: &[u8], delim: u8, threads: usize) -> Vec<Rec> {
    let (mut recs, bounds) = records(cfg, data, delim, threads, true);
    merge_sorted(cfg, &mut recs, bounds, threads);
    recs
}

/// Merge the sorted pieces of `recs` between `bounds` (stable).
fn merge_sorted(cfg: &Cfg, recs: &mut Vec<Rec>, mut bounds: Vec<usize>, threads: usize) {
    let total = recs.len();
    let mut src = std::mem::take(recs);
    let mut dst: Vec<Rec> = Vec::with_capacity(if bounds.len() > 2 { total } else { 0 });
    while bounds.len() > 2 {
        let pairs = (bounds.len() - 1).div_ceil(2);
        // Each pair in as many parts as there are threads for it; for a few
        // lines threads cost more than they bring.
        let parts = if total < PAR_THRESHOLD / 4 { 0 } else { (threads / pairs).max(1) };
        let mut newb = vec![0];
        dst.clear();
        std::thread::scope(|s| {
            let mut rest = &mut dst.spare_capacity_mut()[..total];
            for w in (0..bounds.len() - 1).step_by(2) {
                let (lo, mid) = (bounds[w], bounds[w + 1]);
                let hi = bounds.get(w + 2).copied().unwrap_or(mid);
                let (mut a, mut b) = (&src[lo..mid], &src[mid..hi]);
                for left in (1..=parts.max(1)).rev() {
                    // What sorts before one of `a` goes to the parts before.
                    let i = a.len() / left;
                    let j = if left == 1 { b.len() } else { a.get(i).map_or(b.len(), |x| b.partition_point(|y| cfg.compare(y, x) == Ordering::Less)) };
                    let ((a0, a1), (b0, b1)) = (a.split_at(i), b.split_at(j));
                    let (out, r) = rest.split_at_mut(i + j);
                    (a, b, rest) = (a1, b1, r);
                    if parts == 0 {
                        merge(cfg, a0, b0, out);
                    } else {
                        s.spawn(move || merge(cfg, a0, b0, out));
                    }
                }
                newb.push(hi);
            }
        });
        // SAFETY: merge() writes all of its part, and the parts are all of it.
        unsafe { dst.set_len(total) };
        std::mem::swap(&mut src, &mut dst);
        bounds = newb;
    }
    *recs = src;
}

/// Stable merge of two sorted runs; fills `out`.
fn merge(cfg: &Cfg, a: &[Rec], b: &[Rec], out: &mut [MaybeUninit<Rec>]) {
    let (mut i, mut j) = (0, 0);
    assert_eq!(out.len(), a.len() + b.len());
    let mut out = out.iter_mut();
    while i < a.len() && j < b.len() {
        let Some(o) = out.next() else { return };
        if cfg.compare(&b[j], &a[i]) == Ordering::Less {
            o.write(b[j]);
            j += 1;
        } else {
            o.write(a[i]);
            i += 1;
        }
    }
    for (o, r) in out.zip(a[i..].iter().chain(&b[j..])) {
        o.write(*r);
    }
}

// ---------------------------------------------------------------------------
// Input that doesn't fit in memory
// ---------------------------------------------------------------------------

/// Memory a line takes besides its text: a record, and its place in the
/// merge.
const PER_LINE: usize = 2 * size_of::<Rec>();

/// Why sorting stopped early.
enum Fail {
    Status(i32),
    Io(String, std::io::Error),
}

impl Fail {
    /// Say what went wrong; the exit status.
    fn report(self, stderr: &mut dyn Write) -> i32 {
        match self {
            Fail::Status(n) => n,
            Fail::Io(what, e) => {
                err(stderr, "sort", format!("{what}: {}", qcore::strerror(&e)));
                2
            }
        }
    }
}

/// `-S`'s argument in bytes: `100M`, `1048576b`, `512` (K), `25%`.
fn parse_size(s: &str) -> Option<u64> {
    let n = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let v: u64 = s[..n].parse().ok()?;
    let k = match &s[n..] {
        "b" => 0,
        "" | "K" | "k" => 1,
        "M" | "m" => 2,
        "G" | "g" => 3,
        "T" | "t" => 4,
        "P" => 5,
        "E" => 6,
        "Z" | "Y" | "R" | "Q" => 7,
        "%" => return Some((physical().1 as f64 * v as f64 / 100.0) as u64),
        _ => return None,
    };
    Some((0..k).fold(v, |v, _| v.saturating_mul(1024)))
}

/// Free and total physical memory, and what can still be committed.
fn physical() -> (u64, u64, u64) {
    crate::extra::free_memory().unwrap_or((1 << 30, 4 << 30, 1 << 30))
}

/// Three quarters of the memory that is free.
fn default_memory() -> u64 {
    let (free, total, commit) = physical();
    (free / 4 * 3).min(commit / 2).max(total / 16)
}

/// Read the inputs into one buffer, each with a delimiter at its end.
/// `full` is called when the buffer and its lines use up `memory`, and has
/// to take lines out of it; and with true at the end.
fn read_inputs(stdin: &mut (dyn Read + Send), cwd: &Path, files: &[String], delim: u8, memory: usize, full: &mut dyn FnMut(&mut Vec<u8>, bool) -> Result<(), Fail>) -> Result<(), Fail> {
    const BLOCK: usize = 1 << 20;
    // Half for the text, which may have to move once as it grows.
    let mut limit = (memory / 2).max(BLOCK / 4);
    let mut data: Vec<u8> = Vec::new();
    let mut lines = 0;
    for f in files {
        let failed = |e: std::io::Error| {
            let what = if e.kind() == std::io::ErrorKind::IsADirectory { "read failed" } else { "open failed" };
            Fail::Io(format!("{what}: {f}"), e)
        };
        let mut src = common::open_input(&mut *stdin, cwd, f).map_err(failed)?;
        if matches!(src, common::Input::Zero | common::Input::Random(_)) {
            return Err(failed(std::io::Error::new(std::io::ErrorKind::OutOfMemory, "memory exhausted")));
        }
        if let Some(n) = src.len_hint() {
            data.reserve_exact((n as usize + 1).min(limit.saturating_sub(data.len())));
        }
        loop {
            if data.len() >= limit || data.len() + lines * PER_LINE > memory && lines > 0 {
                full(&mut data, false)?;
                lines = 0;
                // A line longer than that.
                if data.len() > limit / 2 {
                    limit = data.len() * 2;
                }
            }
            let at = data.len();
            if data.capacity() - at < 4096 {
                data.reserve((at / 2).clamp(BLOCK, limit.max(BLOCK)).min((limit - at).max(4096)));
            }
            let n = (data.capacity() - at).min(BLOCK);
            // SAFETY: that much is allocated; readers only write to it, and
            // what they wrote is what becomes part of the Vec.
            let got = unsafe {
                let got = src.read(std::slice::from_raw_parts_mut(data.as_mut_ptr().add(at), n)).map_err(failed)?;
                data.set_len(at + got.min(n));
                got
            };
            if got == 0 {
                break;
            }
            lines += common::memcount(delim, &data[at..]);
            if qcore::interrupted() {
                return Err(Fail::Status(130));
            }
        }
        if data.last().is_some_and(|&c| c != delim) {
            data.push(delim);
            lines += 1;
        }
    }
    full(&mut data, true)
}

/// Temporary files, gone as soon as they are closed.
struct Temps {
    /// -T, in turn, and what they were called.
    dirs: Vec<(PathBuf, String)>,
    tmpdir: Option<(PathBuf, String)>,
    made: usize,
}

impl Temps {
    fn create(&mut self) -> Result<(File, PathBuf), Fail> {
        use std::os::windows::fs::OpenOptionsExt;
        let (dir, name) = match self.dirs.len() {
            0 => self.tmpdir.clone().unwrap_or_else(|| (std::env::temp_dir(), qcore::display_path(&std::env::temp_dir()))),
            n => self.dirs[self.made % n].clone(),
        };
        self.made += 1;
        loop {
            let path = dir.join(format!("sort{:012x}", common::random_seed() >> 16));
            // FILE_ATTRIBUTE_TEMPORARY keeps it in memory while there is
            // room; FILE_FLAG_DELETE_ON_CLOSE.
            let f = std::fs::OpenOptions::new().read(true).write(true).create_new(true).attributes(0x100).custom_flags(0x0400_0000).open(&path);
            match f {
                Ok(f) => return Ok((f, path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(Fail::Io(format!("cannot create temporary file in {}", common::squote(&name)), e)),
            }
        }
    }

    /// A new one with what `f` writes, ready to be read.
    fn write(&mut self, f: impl FnOnce(&mut dyn Write) -> std::io::Result<()>) -> Result<File, Fail> {
        let (mut file, path) = self.create()?;
        match f(&mut file).and_then(|_| file.rewind()) {
            Ok(()) => Ok(file),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Err(Fail::Status(130)),
            Err(e) => Err(Fail::Io(format!("write failed: {}", qcore::display_path(&path)), e)),
        }
    }
}

/// A sorted file while it is merged: some of its lines.
struct Run {
    file: File,
    buf: Vec<u8>,
    /// Lines in `buf`, the first `done` of them written.
    recs: Vec<Rec>,
    done: usize,
    ended: bool,
}

impl Run {
    /// Read on, once every line is written.
    fn refill(&mut self, cfg: &Cfg, slot: usize, delim: u8, threads: usize) -> std::io::Result<()> {
        let used = self.recs.last().map_or(0, |r| r.start as usize - self.buf.as_ptr() as usize + r.len + 1);
        self.recs = Vec::new();
        self.done = 0;
        self.buf.drain(..used);
        let mut end = 0;
        while !self.ended && end == 0 {
            // More than `slot` only for a longer line.
            let at = self.buf.len();
            self.buf.resize(slot.max(at * 2), 0);
            let mut n = at;
            while n < self.buf.len() {
                match self.file.read(&mut self.buf[n..])? {
                    0 => {
                        self.ended = true;
                        break;
                    }
                    k => n += k,
                }
            }
            self.buf.truncate(n);
            end = memrchr(delim, &self.buf).map_or(0, |e| e + 1);
        }
        self.recs = records(cfg, &self.buf[..end], delim, threads, false).0;
        Ok(())
    }
}

/// Merge sorted files, whose order decides between equal lines.
///
/// Each has a part of `memory`. In every round the file whose last line in
/// memory comes first is used up: all lines up to that one, from all files,
/// can be written, as whatever is still to be read comes after them.
fn merge_files(cfg: &Cfg, files: Vec<File>, delim: u8, memory: usize, threads: usize, w: &mut dyn Write) -> std::io::Result<()> {
    let slot = (memory / 4 / files.len().max(1)).clamp(64 << 10, 32 << 20);
    let mut runs: Vec<Run> = files.into_iter().map(|file| Run { file, buf: Vec::new(), recs: Vec::new(), done: 0, ended: false }).collect();
    // The last line written, for -u, which outlives its buffer.
    let mut last: Vec<u8>;
    let mut prev: Option<Rec> = None;
    loop {
        for r in &mut runs {
            while r.done == r.recs.len() && !r.ended {
                r.refill(cfg, slot, delim, threads)?;
            }
        }
        runs.retain(|r| r.done < r.recs.len());
        if runs.is_empty() {
            return Ok(());
        }
        let first = (0..runs.len()).filter(|&i| !runs[i].ended).min_by(|&a, &b| {
            let last = |i: usize| &runs[i].recs[runs[i].recs.len() - 1];
            cfg.compare(last(a), last(b)).then(a.cmp(&b))
        });
        let upto = first.map(|i| (i, runs[i].recs[runs[i].recs.len() - 1]));
        let mut recs = Vec::new();
        let mut bounds = vec![0];
        for (q, r) in runs.iter_mut().enumerate() {
            let left = &r.recs[r.done..];
            let n = match &upto {
                None => left.len(),
                Some((i, _)) if *i == q => left.len(),
                Some((i, l)) => left.partition_point(|x| match cfg.compare(x, l) {
                    Ordering::Less => true,
                    Ordering::Equal => q < *i,
                    Ordering::Greater => false,
                }),
            };
            recs.extend_from_slice(&left[..n]);
            r.done += n;
            if n > 0 {
                bounds.push(recs.len());
            }
        }
        merge_sorted(cfg, &mut recs, bounds, threads);
        emit(cfg, &recs, delim, threads, w, &mut prev)?;
        if let Some(p) = &mut prev {
            let line = cfg.line(p).to_vec();
            last = line;
            p.start = last.as_ptr();
        }
        if qcore::interrupted() {
            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{TempDir, run, run_in};

    fn s(args: &[&str], input: &str) -> String {
        let mut a = vec!["sort"];
        a.extend_from_slice(args);
        let (c, o, e) = run(sort, &a, input.as_bytes());
        assert_eq!(c, 0, "stderr: {e}");
        o
    }

    #[test]
    fn plain() {
        assert_eq!(s(&[], "b\na\nc\n"), "a\nb\nc\n");
        assert_eq!(s(&[], "b\na"), "a\nb\n");
        assert_eq!(s(&[], ""), "");
        assert_eq!(s(&["-r"], "b\na\nc\n"), "c\nb\na\n");
        assert_eq!(s(&[], "abcdefghij2\nabcdefghij1\nabcdefgh\nab\n"), "ab\nabcdefgh\nabcdefghij1\nabcdefghij2\n");
        assert_eq!(s(&[], "B\na\nA\nb\n"), "A\nB\na\nb\n");
        assert_eq!(s(&["-f"], "b\nB\na\nA\n"), "A\na\nB\nb\n");
        assert_eq!(s(&["-u"], "b\na\nb\na\n"), "a\nb\n");
        assert_eq!(s(&["-uf"], "b\nB\na\n"), "a\nb\n");
        assert_eq!(s(&["-z"], "b\0a\0"), "a\0b\0");
    }

    /// The same through temporary files, merged in one go or in several.
    #[test]
    fn external() {
        let mut x = 1u32;
        let mut input = String::new();
        for i in 0..90_000 {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            input += &format!("{} {:x} line {i}\n", x >> 22, x >> 12);
        }
        for keys in [&[][..], &["-r"], &["-n", "-s"], &["-k2,2"], &["-u", "-k1,1n"], &["-k1,1n", "-k2,2r"], &["-f", "-u"]] {
            let want = s(keys, &input);
            for how in [&["-S", "1M"][..], &["-S1024", "--batch-size=2"]] {
                assert!(s(&[keys, how].concat(), &input) == want, "sort {keys:?} {how:?}");
            }
        }
        let sorted = s(&[], &input);
        assert_eq!(s(&["-c", "-S1M"], &sorted), "");
        // A line longer than the memory.
        let long = format!("{}\n{}\nb\n", "z".repeat(3_000_000), "a".repeat(2_000_000));
        assert!(s(&["-S1M"], &long) == s(&[], &long));
        let (c, _, e) = run(sort, &["sort", "-S1M", "-T", "no/such"], input.as_bytes());
        assert_eq!((c, e.as_str()), (2, "sort: cannot create temporary file in 'no/such': No such file or directory\n"));
        let (c, _, e) = run(sort, &["sort", "-S5x"], b"");
        assert_eq!((c, e.as_str()), (2, "sort: invalid suffix in -S argument '5x'\n"));
    }

    #[test]
    fn numeric() {
        assert_eq!(s(&["-n"], "10\n9\n-1\n1.5\nabc\n-0\n"), "-1\n-0\nabc\n1.5\n9\n10\n");
        assert_eq!(s(&["-n"], "  3\n2\n 1\n"), " 1\n2\n  3\n");
        assert_eq!(s(&["-rn"], "1 a\n1 b\n2\n"), "2\n1 b\n1 a\n");
        assert_eq!(s(&["-n", "-s"], "1 b\n1 a\n0\n"), "0\n1 b\n1 a\n");
        // Long numbers beyond f64 precision.
        assert_eq!(
            s(&["-n"], "123456789012345678902\n123456789012345678901\n"),
            "123456789012345678901\n123456789012345678902\n"
        );
        assert_eq!(s(&["-n"], "0.10\n0.1\n.09\n"), ".09\n0.1\n0.10\n");
        assert_eq!(s(&["-n"], "1e3\n2\n"), "1e3\n2\n");
        assert_eq!(s(&["-g"], "1e3\n2\nnan\nx\n-inf\n0x10\n"), "x\nnan\n-inf\n2\n0x10\n1e3\n");
        assert_eq!(s(&["-h"], "1G\n2K\n1000\n3M\n-1K\n0K\n"), "-1K\n0K\n1000\n2K\n3M\n1G\n");
        assert_eq!(s(&["-M"], "Mar\nfeb\n xx\nJAN\nDecember\n"), " xx\nJAN\nfeb\nMar\nDecember\n");
    }

    #[test]
    fn version() {
        assert_eq!(s(&["-V"], "a10\na2\na1.10\na1.9\n"), "a1.9\na1.10\na2\na10\n");
        assert_eq!(s(&["-V"], "foo-1.10.tar.gz\nfoo-1.9.tar.gz\nfoo-1.9~rc1.tar.gz\n"), "foo-1.9~rc1.tar.gz\nfoo-1.9.tar.gz\nfoo-1.10.tar.gz\n");
        assert_eq!(filevercmp(b"a", b"a"), Ordering::Equal);
        assert_eq!(filevercmp(b".", b".."), Ordering::Less);
        assert_eq!(filevercmp(b".hidden", b"a"), Ordering::Less);
        assert_eq!(filevercmp(b"", b"a"), Ordering::Less);
        assert_eq!(filevercmp(b"1.2.3", b"1.2.10"), Ordering::Less);
    }

    #[test]
    fn keys() {
        let inp = "a 3\nb 1\nc 2\n";
        assert_eq!(s(&["-k2"], inp), "b 1\nc 2\na 3\n");
        assert_eq!(s(&["-k", "2n"], "a 10\nb 9\n"), "b 9\na 10\n");
        assert_eq!(s(&["-k2,2n", "-k1,1r"], "a 1\nb 1\nc 0\n"), "c 0\nb 1\na 1\n");
        // -t and multiple fields
        assert_eq!(s(&["-t:", "-k3,3n"], "x:y:10\nx:y:2\nx:y:1\n"), "x:y:1\nx:y:2\nx:y:10\n");
        assert_eq!(s(&["-t", ":", "-k2"], "a:b:c\na:a:z\n"), "a:a:z\na:b:c\n");
        // character positions
        assert_eq!(s(&["-k1.2,1.3"], "xbz\nyaz\nzcy\n"), "yaz\nxbz\nzcy\n");
        assert_eq!(s(&["-k1.3"], "aac\nabb\naca\n"), "aca\nabb\naac\n");
        // leading blanks belong to the field unless -b
        assert_eq!(s(&["-k2"], "a  b\nb c\n"), "a  b\nb c\n");
        assert_eq!(s(&["-k2.2"], "a  x\nb ay\n"), "a  x\nb ay\n");
        assert_eq!(s(&["-k2.2b"], "a  x\nb ay\n"), "a  x\nb ay\n");
        assert_eq!(s(&["-b", "-k2.2"], "a  x\nb ay\n"), "a  x\nb ay\n");
        assert_eq!(s(&["-k2.1b"], "a  x\nb ay\n"), "b ay\na  x\n");
        // key option overrides global -r
        assert_eq!(s(&["-r", "-k1,1n"], "2\n1\n3\n"), "1\n2\n3\n");
        assert_eq!(s(&["-r", "-k1,1"], "2\n1\n3\n"), "3\n2\n1\n");
        // -u with key keeps first of run
        assert_eq!(s(&["-u", "-k1,1"], "a 2\na 1\nb 3\n"), "a 2\nb 3\n");
        // stability with -s
        assert_eq!(s(&["-s", "-k1,1"], "b 2\na 9\nb 1\na 3\n"), "a 9\na 3\nb 2\nb 1\n");
        // last resort without -s
        assert_eq!(s(&["-k1,1"], "b 2\na 9\nb 1\na 3\n"), "a 3\na 9\nb 1\nb 2\n");
        // end field beyond line
        assert_eq!(s(&["-k3,5"], "a b c\na b\n"), "a b\na b c\n");
        // -d / -i
        assert_eq!(s(&["-d"], "b-c\nb+a\n"), "b+a\nb-c\n");
        assert_eq!(s(&["-k1,1d", "-k2"], "a.b 2\nab 1\n"), "ab 1\na.b 2\n");
        assert_eq!(s(&["-s", "-d", "-i"], "a\tb\na\t\u{1}a\naa\n"), "a\t\u{1}a\na\tb\naa\n");
        // which also counts for -V, and -f for -h's units
        assert_eq!(s(&["-s", "-V", "-f"], "b2\nA10\na9\n"), "a9\nA10\nb2\n");
        assert_eq!(s(&["-s", "-V", "-d"], "a.10\na9\n"), "a9\na.10\n");
        assert_eq!(s(&["-h", "-f"], "1m\n2K\n3\n"), "3\n2K\n1m\n");
        // per-key fold
        assert_eq!(s(&["-k1f"], "b\nA\na\nB\n"), "A\na\nB\nb\n");
        // -R groups identical keys
        let o = s(&["-R"], "x\ny\nx\ny\nx\n");
        let lines: Vec<&str> = o.lines().collect();
        assert_eq!(lines.len(), 5);
        let first_y = lines.iter().position(|l| *l == "y").unwrap();
        let first_x = lines.iter().position(|l| *l == "x").unwrap();
        if first_x < first_y {
            assert_eq!(&lines[..3], &["x", "x", "x"]);
        } else {
            assert_eq!(&lines[..2], &["y", "y"]);
        }
    }

    #[test]
    fn errors_and_check() {
        let (c, _, e) = run(sort, &["sort", "-c"], b"a\nc\nb\n");
        assert_eq!(c, 1);
        assert_eq!(e, "sort: -:3: disorder: b\n");
        let (c, _, e) = run(sort, &["sort", "-C"], b"a\nc\nb\n");
        assert_eq!((c, e.as_str()), (1, ""));
        let (c, _, _) = run(sort, &["sort", "-c"], b"a\nb\nb\n");
        assert_eq!(c, 0);
        let (c, _, _) = run(sort, &["sort", "-cu"], b"a\nb\nb\n");
        assert_eq!(c, 1);
        let (c, _, e) = run(sort, &["sort", "-k0"], b"");
        assert_eq!(c, 2);
        assert!(e.contains("field number is zero"), "{e}");
        let (c, _, e) = run(sort, &["sort", "-k1.0"], b"");
        assert_eq!(c, 2);
        assert!(e.contains("character offset is zero"));
        let (c, _, e) = run(sort, &["sort", "-k1x"], b"");
        assert_eq!(c, 2);
        assert!(e.contains("stray character"));
        let (c, _, e) = run(sort, &["sort", "-ng"], b"");
        assert_eq!(c, 2);
        assert!(e.contains("incompatible"));
        // As GNU's 9.5; None: allowed.
        for (o, wrong) in [
            ("-R -V", None),
            ("-f -M", None),
            ("-d -k1,1n", None),
            ("-n -g -k1b,1", None),
            ("-n -g -k1,1", Some("gn")),
            ("-d -i -n", Some("dn")),
            ("-i -g -f", Some("fgi")),
            ("-i -k1,1 -M", Some("iM")),
            ("-k2b,2Mr -k1,1hV", Some("hV")),
        ] {
            let args: Vec<&str> = std::iter::once("sort").chain(o.split(' ')).collect();
            let (c, out, e) = run(sort, &args, b"a\n");
            match wrong {
                None => assert_eq!((c, out.as_str(), e.as_str()), (0, "a\n", ""), "{o}"),
                Some(w) => assert_eq!((c, e), (2, format!("sort: options '-{w}' are incompatible\n")), "{o}"),
            }
        }
        let (c, _, e) = run(sort, &["sort", "-t", "ab"], b"");
        assert_eq!(c, 2);
        assert!(e.contains("multi-character tab"));
        let (c, _, e) = run(sort, &["sort", "/nonexistent/zzz"], b"");
        assert_eq!(c, 2);
        assert!(e.starts_with("sort: open failed: /nonexistent/zzz:"), "{e}");
        let (c, _, _) = run(sort, &["sort", "--bogus"], b"");
        assert_eq!(c, 2);
    }

    #[test]
    fn files_merge_output() {
        let t = TempDir::new("sort");
        t.write("a", b"1\n3\n5\n");
        t.write("b", b"2\n4\n6");
        let r = run_in(sort, &["sort", "-m", "a", "b"], b"", t.path());
        assert_eq!(r.out(), "1\n2\n3\n4\n5\n6\n");
        let r = run_in(sort, &["sort", "-n", "-o", "a", "b", "a"], b"", t.path());
        assert_eq!(r.code, 0);
        assert_eq!(t.read("a"), b"1\n2\n3\n4\n5\n6\n");
        let r = run_in(sort, &["sort", "-r", "-", "b"], b"0\n", t.path());
        assert_eq!(r.out(), "6\n4\n2\n0\n");
        t.write("list", b"a\0b\0");
        let r = run_in(sort, &["sort", "--files0-from=list"], b"", t.path());
        assert_eq!(r.out(), "1\n2\n2\n3\n4\n4\n5\n6\n6\n");
    }

    #[test]
    fn large_parallel() {
        let mut st = 12345u64;
        let n = 2_000_000;
        let mut input = Vec::with_capacity(n * 12);
        let mut nums = Vec::with_capacity(n);
        for _ in 0..n {
            let v = common::splitmix(&mut st) % 1_000_000_000;
            nums.push(v);
            input.extend_from_slice(v.to_string().as_bytes());
            input.push(b'\n');
        }
        let r = crate::common::testing::run_in(sort, &["sort", "-n"], &input, &std::env::temp_dir());
        assert_eq!(r.code, 0);
        nums.sort_unstable();
        let mut expect = Vec::with_capacity(input.len());
        for v in &nums {
            expect.extend_from_slice(v.to_string().as_bytes());
            expect.push(b'\n');
        }
        assert!(r.out == expect, "parallel numeric sort mismatch");
        // Text sort, stable keyed sort.
        let r = crate::common::testing::run_in(sort, &["sort"], &input, &std::env::temp_dir());
        let mut lines: Vec<&[u8]> = input.split(|&c| c == b'\n').filter(|l| !l.is_empty()).collect();
        lines.sort();
        let mut expect = Vec::new();
        for l in lines {
            expect.extend_from_slice(l);
            expect.push(b'\n');
        }
        assert!(r.out == expect, "parallel text sort mismatch");
        // Stability across chunks: key = last digit only.
        let r = crate::common::testing::run_in(sort, &["sort", "-s", "-k1.1,1.1"], &input, &std::env::temp_dir());
        let mut lines: Vec<&[u8]> = input.split(|&c| c == b'\n').filter(|l| !l.is_empty()).collect();
        lines.sort_by_key(|l| l[0]);
        let mut expect = Vec::new();
        for l in lines {
            expect.extend_from_slice(l);
            expect.push(b'\n');
        }
        assert!(r.out == expect, "parallel stable sort mismatch");
    }
}
