//! printf/sprintf formatting.

use crate::util::{char_count, char_to_byte, enc, push_utf8};
use crate::value::{Value, looks_numeric, push_i64};
use std::io::Write;

const MAXW: usize = 1 << 24;

#[derive(Default)]
struct Spec {
    left: bool,
    plus: bool,
    space: bool,
    alt: bool,
    zero: bool,
    width: usize,
    prec: Option<usize>,
}

fn insert_fill(out: &mut Vec<u8>, pos: usize, fill: u8, n: usize) {
    let old = out.len();
    out.resize(old + n, fill);
    out.copy_within(pos..old, pos + n);
    out[pos..pos + n].fill(fill);
}

/// Pad the item that starts at `start` (sign/prefix end at `body`).
fn pad(out: &mut Vec<u8>, start: usize, body: usize, len: usize, f: &Spec, zero_ok: bool) {
    if f.width > len {
        let n = f.width - len;
        if f.left {
            out.resize(out.len() + n, b' ');
        } else if f.zero && zero_ok {
            insert_fill(out, body, b'0', n);
        } else {
            insert_fill(out, start, b' ', n);
        }
    }
}

fn sign_of(out: &mut Vec<u8>, neg: bool, f: &Spec) {
    if neg {
        out.push(b'-');
    } else if f.plus {
        out.push(b'+');
    } else if f.space {
        out.push(b' ');
    }
}

/// Fix Rust's `1.5e7` exponent form into C's `1.5e+07`.
fn fix_exp(out: &mut Vec<u8>, from: usize, upper: bool) {
    if let Some(p) = out[from..].iter().rposition(|&c| c == b'e') {
        let p = from + p;
        let exp: i32 = std::str::from_utf8(&out[p + 1..]).ok().and_then(|s| s.parse().ok()).unwrap_or(0);
        out.truncate(p);
        out.push(if upper { b'E' } else { b'e' });
        out.push(if exp < 0 { b'-' } else { b'+' });
        let a = exp.unsigned_abs();
        if a < 10 {
            out.push(b'0');
        }
        push_i64(out, a as i64);
    }
}

fn nonfinite(out: &mut Vec<u8>, x: f64, f: &Spec, upper: bool) {
    // Always with a sign, as in gawk: that is how they are read back, too.
    let start = out.len();
    out.push(if x.is_sign_negative() { b'-' } else { b'+' });
    let body = out.len();
    let s: &[u8] = match (x.is_nan(), upper) {
        (true, false) => b"nan",
        (true, true) => b"NAN",
        (false, false) => b"inf",
        (false, true) => b"INF",
    };
    out.extend_from_slice(s);
    let len = out.len() - start;
    pad(out, start, body, len, f, false);
}

/// %e body (magnitude only).
fn body_e(out: &mut Vec<u8>, m: f64, prec: usize, upper: bool, alt: bool) {
    let from = out.len();
    let _ = write!(out, "{:.*e}", prec, m);
    if alt && prec == 0 {
        if let Some(p) = out[from..].iter().position(|&c| c == b'e') {
            out.insert(from + p, b'.');
        }
    }
    fix_exp(out, from, upper);
}

/// %g body (magnitude only).
fn body_g(out: &mut Vec<u8>, m: f64, prec: usize, upper: bool, alt: bool) {
    let p = if prec == 0 { 1 } else { prec };
    let from = out.len();
    let x: i32 = if m == 0.0 {
        0
    } else {
        let _ = write!(out, "{:.*e}", p - 1, m);
        let e = out[from..].iter().rposition(|&c| c == b'e').unwrap_or(0) + from;
        let x = std::str::from_utf8(&out[e + 1..]).ok().and_then(|s| s.parse().ok()).unwrap_or(0);
        out.truncate(from);
        x
    };
    if (p as i32) > x && x >= -4 {
        let fp = (p as i32 - 1 - x) as usize;
        let _ = write!(out, "{:.*}", fp, m);
        if !alt {
            strip_zeros(out, from, out.len());
        } else if fp == 0 {
            out.push(b'.');
        }
    } else {
        let _ = write!(out, "{:.*e}", p - 1, m);
        if !alt {
            let e = out[from..].iter().rposition(|&c| c == b'e').unwrap_or(0) + from;
            let tail = out[e..].to_vec();
            out.truncate(e);
            strip_zeros(out, from, e);
            out.extend_from_slice(&tail);
        } else if p == 1 {
            let e = out[from..].iter().rposition(|&c| c == b'e').unwrap_or(0) + from;
            out.insert(e, b'.');
        }
        fix_exp(out, from, upper);
    }
}

fn strip_zeros(out: &mut Vec<u8>, from: usize, end: usize) {
    if out[from..end].contains(&b'.') {
        let mut e = end;
        while e > from && out[e - 1] == b'0' {
            e -= 1;
        }
        if e > from && out[e - 1] == b'.' {
            e -= 1;
        }
        out.truncate(e);
    }
}

/// `%.<prec>g` of `x` (used for CONVFMT/OFMT fast path).
pub fn fmt_g(out: &mut Vec<u8>, x: f64, prec: usize, upper: bool, alt: bool) {
    if !x.is_finite() {
        nonfinite(out, x, &Spec::default(), upper);
        return;
    }
    if x.is_sign_negative() && x != 0.0 {
        out.push(b'-');
    }
    body_g(out, x.abs(), prec, upper, alt);
}

fn fmt_float(out: &mut Vec<u8>, x: f64, conv: u8, f: &Spec) {
    let upper = conv.is_ascii_uppercase();
    if !x.is_finite() {
        nonfinite(out, x, f, upper);
        return;
    }
    let start = out.len();
    sign_of(out, x.is_sign_negative(), f);
    let body = out.len();
    let m = x.abs();
    let prec = f.prec.unwrap_or(6).min(MAXW);
    match conv {
        b'f' | b'F' => {
            let _ = write!(out, "{:.*}", prec, m);
            if f.alt && prec == 0 {
                out.push(b'.');
            }
        }
        b'e' | b'E' => body_e(out, m, prec, upper, f.alt),
        _ => body_g(out, m, prec, upper, f.alt),
    }
    let len = out.len() - start;
    pad(out, start, body, len, f, true);
}

fn fmt_int(out: &mut Vec<u8>, x: f64, conv: u8, f: &Spec) {
    if !x.is_finite() {
        nonfinite(out, x, f, conv == b'X');
        return;
    }
    let x = x.trunc();
    let start = out.len();
    let signed = matches!(conv, b'd' | b'i');
    let (neg, mag): (bool, Option<u64>) = if signed {
        if x.abs() < 9.223_372_036_854_775e18 {
            let i = x as i64;
            (i < 0, Some(i.unsigned_abs()))
        } else {
            (x < 0.0, None)
        }
    } else if x < 0.0 {
        if x >= -9.223_372_036_854_775e18 { (false, Some((x as i64) as u64)) } else { (true, None) }
    } else if x < 1.844_674_407_370_955e19 {
        (false, Some(x as u64))
    } else {
        (false, None)
    };
    if !signed && mag.is_none() {
        // Doesn't fit: gawk shows it as %g would.
        fmt_float(out, x, b'g', f);
        return;
    }
    if signed {
        sign_of(out, neg, f);
    }
    let mut body = out.len();
    let digits_start;
    match mag {
        None => {
            digits_start = out.len();
            let _ = write!(out, "{:.0}", x.abs());
        }
        Some(u) => {
            if f.alt && u != 0 {
                match conv {
                    b'x' => out.extend_from_slice(b"0x"),
                    b'X' => out.extend_from_slice(b"0X"),
                    _ => {}
                }
                body = out.len();
            }
            digits_start = out.len();
            if !(f.prec == Some(0) && u == 0) {
                let _ = match conv {
                    b'o' => write!(out, "{:o}", u),
                    b'x' => write!(out, "{:x}", u),
                    b'X' => write!(out, "{:X}", u),
                    _ => write!(out, "{}", u),
                };
            }
            if conv == b'o' && f.alt && out.get(digits_start) != Some(&b'0') {
                out.insert(digits_start, b'0');
            }
        }
    }
    if let Some(p) = f.prec {
        let nd = out.len() - digits_start;
        if p.min(MAXW) > nd {
            insert_fill(out, digits_start, b'0', p.min(MAXW) - nd);
        }
    }
    let len = out.len() - start;
    pad(out, start, body, len, f, f.prec.is_none());
}

fn push_str_spec(out: &mut Vec<u8>, s: &[u8], f: &Spec) {
    let e = enc(s);
    let s = match f.prec {
        Some(p) => &s[..char_to_byte(s, e, p)],
        None => s,
    };
    let start = out.len();
    out.extend_from_slice(s);
    if f.width > 0 {
        let len = char_count(s);
        pad(out, start, start, len, f, false);
    }
}

fn arg_num(args: &[Value], ai: &mut usize) -> f64 {
    let v = args.get(*ai).map(|v| v.to_num()).unwrap_or(0.0);
    *ai += 1;
    v
}

/// Format `fmt` with `args` into `out`. Missing arguments act as empty/0.
pub fn sprintf(out: &mut Vec<u8>, fmt: &[u8], args: &[Value], convfmt: &[u8]) {
    let mut ai = 0;
    let mut i = 0;
    let n = fmt.len();
    while i < n {
        if fmt[i] != b'%' {
            let s = i;
            while i < n && fmt[i] != b'%' {
                i += 1;
            }
            out.extend_from_slice(&fmt[s..i]);
            continue;
        }
        let spec_start = i;
        i += 1;
        if i >= n {
            out.push(b'%');
            break;
        }
        if fmt[i] == b'%' {
            out.push(b'%');
            i += 1;
            continue;
        }
        let mut f = Spec::default();
        while i < n {
            match fmt[i] {
                b'-' => f.left = true,
                b'+' => f.plus = true,
                b' ' => f.space = true,
                b'#' => f.alt = true,
                b'0' => f.zero = true,
                _ => break,
            }
            i += 1;
        }
        if i < n && fmt[i] == b'*' {
            i += 1;
            let w = arg_num(args, &mut ai);
            if w < 0.0 {
                f.left = true;
            }
            f.width = (w.abs().min(MAXW as f64)) as usize;
        } else {
            while i < n && fmt[i].is_ascii_digit() {
                f.width = (f.width * 10 + (fmt[i] - b'0') as usize).min(MAXW);
                i += 1;
            }
        }
        if i < n && fmt[i] == b'.' {
            i += 1;
            if i < n && fmt[i] == b'*' {
                i += 1;
                let p = arg_num(args, &mut ai);
                f.prec = if p < 0.0 { None } else { Some(p.min(MAXW as f64) as usize) };
            } else {
                let mut p = 0usize;
                while i < n && fmt[i].is_ascii_digit() {
                    p = (p * 10 + (fmt[i] - b'0') as usize).min(MAXW);
                    i += 1;
                }
                f.prec = Some(p);
            }
        }
        while i < n && matches!(fmt[i], b'h' | b'l' | b'L' | b'q' | b'j' | b'z' | b't') {
            i += 1;
        }
        if i >= n {
            out.extend_from_slice(&fmt[spec_start..]);
            break;
        }
        let conv = fmt[i];
        i += 1;
        match conv {
            b'%' => out.push(b'%'),
            b'd' | b'i' | b'o' | b'x' | b'X' | b'u' => {
                let x = arg_num(args, &mut ai);
                fmt_int(out, x, conv, &f);
            }
            b'e' | b'E' | b'f' | b'F' | b'g' | b'G' => {
                let x = arg_num(args, &mut ai);
                fmt_float(out, x, conv, &f);
            }
            b'c' => {
                let v = args.get(ai).cloned().unwrap_or_default();
                ai += 1;
                let mut tmp = Vec::new();
                let num = match &v {
                    Value::Num(n) => Some(*n),
                    Value::StrNum(s) => looks_numeric(s),
                    Value::Uninit => Some(0.0),
                    Value::Str(_) => None,
                };
                match num {
                    Some(x) => {
                        // Out of range is no character: the lowest byte.
                        let c = if x.abs() < 9.2e18 { x as i64 as u64 } else { 0 };
                        if c < 128 {
                            tmp.push(c as u8);
                        } else if c <= 0x10ffff && char::from_u32(c as u32).is_some() {
                            push_utf8(&mut tmp, c as u32);
                        } else {
                            tmp.push(c as u8);
                        }
                    }
                    None => {
                        let s = v.to_str(convfmt);
                        if s.is_empty() {
                            tmp.push(0);
                        } else {
                            let l = crate::util::char_len_at(&s, 0).min(s.len());
                            tmp.extend_from_slice(&s[..l]);
                        }
                    }
                }
                let start = out.len();
                out.extend_from_slice(&tmp);
                let len = char_count(&tmp);
                pad(out, start, start, len, &f, false);
            }
            b's' => {
                match args.get(ai) {
                    Some(Value::Str(s)) | Some(Value::StrNum(s)) => push_str_spec(out, s, &f),
                    Some(v) => {
                        let s = v.to_str(convfmt);
                        push_str_spec(out, &s, &f)
                    }
                    None => push_str_spec(out, b"", &f),
                }
                ai += 1;
            }
            _ => out.extend_from_slice(&fmt[spec_start..i]),
        }
    }
}
