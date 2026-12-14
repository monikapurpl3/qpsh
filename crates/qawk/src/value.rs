//! awk values and number <-> string conversions.

use std::rc::Rc;

pub type Str = Rc<[u8]>;

/// An awk scalar. `StrNum` is a string from input (fields, getline,
/// ARGV, ENVIRON, -v, split elements) that compares numerically when it
/// looks like a number.
#[derive(Clone, Default, Debug)]
pub enum Value {
    #[default]
    Uninit,
    Num(f64),
    Str(Str),
    StrNum(Str),
}

impl Value {
    #[inline]
    pub fn str(b: &[u8]) -> Value {
        Value::Str(Rc::from(b))
    }
    #[inline]
    pub fn strnum(b: &[u8]) -> Value {
        Value::StrNum(Rc::from(b))
    }
    #[inline]
    pub fn to_num(&self) -> f64 {
        match self {
            Value::Uninit => 0.0,
            Value::Num(n) => *n,
            Value::Str(s) | Value::StrNum(s) => str_to_num(s),
        }
    }
    pub fn to_bool(&self) -> bool {
        match self {
            Value::Uninit => false,
            Value::Num(n) => *n != 0.0,
            Value::Str(s) => !s.is_empty(),
            Value::StrNum(s) => match looks_numeric(s) {
                Some(n) => n != 0.0,
                None => !s.is_empty(),
            },
        }
    }
    /// Numeric view for comparisons (None = compare as string).
    #[inline]
    pub fn cmp_num(&self) -> Option<f64> {
        match self {
            Value::Uninit => Some(0.0),
            Value::Num(n) => Some(*n),
            Value::Str(_) => None,
            Value::StrNum(s) => looks_numeric(s),
        }
    }
    /// Append string form (numbers formatted with `fmt`).
    #[inline]
    pub fn push_to(&self, out: &mut Vec<u8>, fmt: &[u8]) {
        match self {
            Value::Uninit => {}
            Value::Num(n) => num_to_bytes(out, *n, fmt),
            Value::Str(s) | Value::StrNum(s) => out.extend_from_slice(s),
        }
    }
    pub fn to_str(&self, fmt: &[u8]) -> Str {
        match self {
            Value::Str(s) | Value::StrNum(s) => s.clone(),
            _ => {
                let mut v = Vec::new();
                self.push_to(&mut v, fmt);
                Rc::from(v)
            }
        }
    }
}

#[inline]
pub fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// Parse a numeric prefix (strtod-like, decimal only). Returns value and
/// bytes consumed (0 if no number).
pub fn parse_prefix(s: &[u8]) -> (f64, usize) {
    let n = s.len();
    let mut i = 0;
    let neg = match s.first() {
        Some(b'-') => {
            i = 1;
            true
        }
        Some(b'+') => {
            i = 1;
            false
        }
        _ => false,
    };
    let ds = i;
    let mut mant: u64 = 0;
    let mut nd = 0usize;
    while i < n && s[i].is_ascii_digit() {
        if nd < 19 {
            mant = mant * 10 + (s[i] - b'0') as u64;
        }
        nd += 1;
        i += 1;
    }
    let mut simple = nd <= 15;
    let mut nfrac = 0;
    if i < n && s[i] == b'.' {
        let j = i + 1;
        let mut k = j;
        while k < n && s[k].is_ascii_digit() {
            k += 1;
        }
        nfrac = k - j;
        if nd + nfrac > 0 {
            i = k;
            if nfrac > 0 {
                simple = false;
            }
        }
    }
    if nd + nfrac == 0 {
        // +inf / -nan (gawk accepts these only with an explicit sign)
        if ds == 1 && n >= 4 {
            let w = &s[1..4];
            if w.eq_ignore_ascii_case(b"inf") {
                let len = if n >= 9 && s[1..9].eq_ignore_ascii_case(b"infinity") { 9 } else { 4 };
                return (if neg { f64::NEG_INFINITY } else { f64::INFINITY }, len);
            }
            if w.eq_ignore_ascii_case(b"nan") {
                return (if neg { -f64::NAN } else { f64::NAN }, 4);
            }
        }
        return (0.0, 0);
    }
    if i < n && (s[i] == b'e' || s[i] == b'E') {
        let mut k = i + 1;
        if k < n && (s[k] == b'+' || s[k] == b'-') {
            k += 1;
        }
        if k < n && s[k].is_ascii_digit() {
            while k < n && s[k].is_ascii_digit() {
                k += 1;
            }
            i = k;
            simple = false;
        }
    }
    if simple {
        let v = mant as f64;
        return (if neg { -v } else { v }, i);
    }
    // SAFETY-free: the slice is ASCII by construction.
    let txt = std::str::from_utf8(&s[..i]).unwrap_or("0");
    (txt.parse::<f64>().unwrap_or(0.0), i)
}

/// String to number: leading blanks, then the longest numeric prefix.
#[inline]
pub fn str_to_num(s: &[u8]) -> f64 {
    let mut i = 0;
    while i < s.len() && is_space(s[i]) {
        i += 1;
    }
    if i == s.len() {
        return 0.0;
    }
    parse_prefix(&s[i..]).0
}

/// If the whole string (ignoring surrounding blanks) is a number.
pub fn looks_numeric(s: &[u8]) -> Option<f64> {
    let mut i = 0;
    while i < s.len() && is_space(s[i]) {
        i += 1;
    }
    let (v, used) = parse_prefix(&s[i..]);
    if used == 0 {
        return None;
    }
    let mut j = i + used;
    while j < s.len() && is_space(s[j]) {
        j += 1;
    }
    if j == s.len() { Some(v) } else { None }
}

pub fn push_i64(out: &mut Vec<u8>, v: i64) {
    let mut buf = [0u8; 20];
    let mut i = 20;
    let mut u = v.unsigned_abs();
    loop {
        i -= 1;
        buf[i] = b'0' + (u % 10) as u8;
        u /= 10;
        if u == 0 {
            break;
        }
    }
    if v < 0 {
        out.push(b'-');
    }
    out.extend_from_slice(&buf[i..]);
}

/// Integral and representable as i64?
#[inline]
pub fn as_int(n: f64) -> Option<i64> {
    if n > -9.223_372_036_854_775e18 && n < 9.223_372_036_854_775e18 {
        let i = n as i64;
        if i as f64 == n {
            return Some(i);
        }
    }
    None
}

/// Number to string per CONVFMT/OFMT rules: integral values print as
/// integers, others through `fmt`.
pub fn num_to_bytes(out: &mut Vec<u8>, n: f64, fmt: &[u8]) {
    if let Some(i) = as_int(n) {
        push_i64(out, i);
    } else if n.is_nan() {
        out.extend_from_slice(if n.is_sign_negative() { b"-nan" } else { b"nan" });
    } else if n.is_infinite() {
        out.extend_from_slice(if n < 0.0 { b"-inf" } else { b"inf" });
    } else if n == n.trunc() {
        // integral but beyond i64: print all digits, like gawk
        use std::io::Write;
        let _ = write!(out, "{n:.0}");
    } else if fmt == b"%.6g" {
        crate::format::fmt_g(out, n, 6, false, false);
    } else {
        crate::format::sprintf(out, fmt, &[Value::Num(n)], b"%.6g");
    }
}
