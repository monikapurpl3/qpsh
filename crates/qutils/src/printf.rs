//! `printf` (GNU/bash compatible) and `echo` (bash semantics).

use crate::common::{self, Ctx};

pub const APPLETS: &[(&str, crate::common::Applet)] = &[("printf", printf), ("echo", echo)];

#[derive(Clone, Copy, PartialEq, Eq)]
enum EscMode {
    /// printf format string: `\NNN` (1-3 octal digits).
    Format,
    /// `%b` argument: `\0NNN` or `\NNN`.
    B,
    /// `echo -e`: `\0NNN` only.
    Echo,
}

/// Process one backslash escape at `s[i] == '\\'`. Appends to `out`;
/// returns (next index, stop-output flag).
fn escape(s: &[u8], i: usize, mode: EscMode, out: &mut Vec<u8>) -> (usize, bool) {
    let mut j = i + 1;
    let Some(&c) = s.get(j) else {
        out.push(b'\\');
        return (j, false);
    };
    j += 1;
    let simple = match c {
        b'a' => Some(7),
        b'b' => Some(8),
        b'e' | b'E' => Some(27),
        b'f' => Some(12),
        b'n' => Some(b'\n'),
        b'r' => Some(b'\r'),
        b't' => Some(b'\t'),
        b'v' => Some(11),
        b'\\' => Some(b'\\'),
        b'"' if mode == EscMode::Format => Some(b'"'),
        b'\'' if mode == EscMode::Format => Some(b'\''),
        b'?' if mode == EscMode::Format => Some(b'?'),
        _ => None,
    };
    if let Some(b) = simple {
        if !(c == b'E' && mode == EscMode::Format) {
            out.push(b);
            return (j, false);
        }
    }
    match c {
        b'c' => (j, true),
        b'0'..=b'7' => {
            let mut k = i + 1;
            let mut max = 3;
            if mode != EscMode::Format && c == b'0' {
                k += 1; // `\0NNN`
            } else if mode == EscMode::Echo {
                out.push(b'\\');
                out.push(c);
                return (j, false);
            }
            let mut v: u32 = 0;
            while max > 0 && k < s.len() && (b'0'..=b'7').contains(&s[k]) {
                v = v * 8 + (s[k] - b'0') as u32;
                k += 1;
                max -= 1;
            }
            out.push(v as u8);
            (k, false)
        }
        b'x' => {
            let mut k = j;
            let mut v: u32 = 0;
            while k < s.len() && k < j + 2 && s[k].is_ascii_hexdigit() {
                v = v * 16 + (s[k] as char).to_digit(16).unwrap_or(0);
                k += 1;
            }
            if k == j {
                out.extend_from_slice(b"\\x");
                return (j, false);
            }
            out.push(v as u8);
            (k, false)
        }
        b'u' | b'U' => {
            let n = if c == b'u' { 4 } else { 8 };
            let mut k = j;
            let mut v: u32 = 0;
            while k < s.len() && k < j + n && s[k].is_ascii_hexdigit() {
                v = v * 16 + (s[k] as char).to_digit(16).unwrap_or(0);
                k += 1;
            }
            if k == j {
                out.push(b'\\');
                out.push(c);
                return (j, false);
            }
            let ch = char::from_u32(v).unwrap_or('\u{FFFD}');
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            (k, false)
        }
        _ => {
            out.push(b'\\');
            out.push(c);
            (j, false)
        }
    }
}

/// Expand escapes in a whole string. Returns (bytes, stopped-by-\c).
fn expand(s: &[u8], mode: EscMode) -> (Vec<u8>, bool) {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'\\' {
            let (n, stop) = escape(s, i, mode, &mut out);
            if stop {
                return (out, true);
            }
            i = n;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    (out, false)
}

/// `echo [-neE] [ARG]...` (bash builtin semantics).
pub fn echo(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut i = 1;
    let mut nl = true;
    let mut esc = false;
    while i < args.len() {
        let a = args[i].as_bytes();
        if a.len() >= 2 && a[0] == b'-' && a[1..].iter().all(|c| matches!(c, b'n' | b'e' | b'E')) {
            for c in &a[1..] {
                match c {
                    b'n' => nl = false,
                    b'e' => esc = true,
                    _ => esc = false,
                }
            }
            i += 1;
        } else {
            break;
        }
    }
    let mut out: Vec<u8> = Vec::new();
    let mut stopped = false;
    for (k, a) in args[i..].iter().enumerate() {
        if k > 0 {
            out.push(b' ');
        }
        if esc {
            let (v, stop) = expand(a.as_bytes(), EscMode::Echo);
            out.extend_from_slice(&v);
            if stop {
                stopped = true;
                break;
            }
        } else {
            out.extend_from_slice(a.as_bytes());
        }
    }
    if nl && !stopped {
        out.push(b'\n');
    }
    match ctx.stdout.write_all(&out).and_then(|_| ctx.stdout.flush()) {
        Ok(()) => 0,
        Err(e) => common::write_failed(ctx.stderr, "echo", &e),
    }
}

// ---------------------------------------------------------------------------
// printf
// ---------------------------------------------------------------------------

struct Args<'a> {
    v: &'a [String],
    idx: usize,
    errs: Vec<String>,
    /// The environment, for %(...)T's time zone.
    env: &'a [(String, String)],
}

impl Args<'_> {
    fn next(&mut self) -> Option<&str> {
        let r = self.v.get(self.idx).map(|s| s.as_str());
        if r.is_some() {
            self.idx += 1;
        }
        r
    }
    fn int(&mut self) -> i128 {
        let v = self.v;
        match v.get(self.idx) {
            Some(s) => {
                self.idx += 1;
                parse_int(s, &mut self.errs)
            }
            None => 0,
        }
    }
    fn float(&mut self) -> f64 {
        let v = self.v;
        match v.get(self.idx) {
            Some(s) => {
                self.idx += 1;
                parse_float(s, &mut self.errs)
            }
            None => 0.0,
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Spec {
    minus: bool,
    plus: bool,
    space: bool,
    alt: bool,
    zero: bool,
    width: Option<usize>,
    prec: Option<usize>,
}

/// strtoimax-like parse with GNU diagnostics.
fn parse_int(s: &str, errs: &mut Vec<String>) -> i128 {
    let t = s.trim_start();
    let b = t.as_bytes();
    if let Some(&q) = b.first() {
        if q == b'\'' || q == b'"' {
            return t[1..].chars().next().map(|c| c as i128).unwrap_or(0);
        }
    }
    let (neg, body) = match b.first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let (radix, digits) = if let Some(h) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        (16, h)
    } else if body.len() > 1 && body.starts_with('0') {
        (8, &body[1..])
    } else {
        (10, body)
    };
    let end = digits.find(|c: char| !c.is_digit(radix)).unwrap_or(digits.len());
    let mut v: i128 = 0;
    let mut overflow = false;
    for c in digits[..end].chars() {
        let d = c.to_digit(radix).unwrap_or(0) as i128;
        match v.checked_mul(radix as i128).and_then(|x| x.checked_add(d)) {
            Some(n) => v = n,
            None => overflow = true,
        }
    }
    if end == 0 && radix != 8 {
        if !t.is_empty() {
            errs.push(format!("'{s}': expected a numeric value"));
        }
        return 0;
    }
    if end < digits.len() {
        errs.push(format!("'{s}': value not completely converted"));
    }
    if overflow || v > u64::MAX as i128 {
        errs.push(format!("'{s}': Numerical result out of range"));
        v = if neg { i64::MAX as i128 + 1 } else { i64::MAX as i128 };
    }
    if neg { -v } else { v }
}

/// strtold-like parse with GNU diagnostics.
fn parse_float(s: &str, errs: &mut Vec<String>) -> f64 {
    let t = s.trim_start();
    let b = t.as_bytes();
    if let Some(&q) = b.first() {
        if q == b'\'' || q == b'"' {
            return t[1..].chars().next().map(|c| c as u32 as f64).unwrap_or(0.0);
        }
    }
    let lower = t.to_ascii_lowercase();
    let (neg, body) = match lower.as_bytes().first() {
        Some(b'-') => (true, &lower[1..]),
        Some(b'+') => (false, &lower[1..]),
        _ => (false, &lower[..]),
    };
    let sign = if neg { -1.0 } else { 1.0 };
    for (name, val) in [("infinity", f64::INFINITY), ("inf", f64::INFINITY), ("nan", f64::NAN)] {
        if let Some(rest) = body.strip_prefix(name) {
            if !rest.is_empty() {
                errs.push(format!("'{s}': value not completely converted"));
            }
            return sign * val;
        }
    }
    if body.starts_with("0x") {
        let v = parse_int(t, errs);
        return v as f64;
    }
    // Longest prefix that parses as a float.
    let bb = body.as_bytes();
    let mut i = 0;
    while i < bb.len() && bb[i].is_ascii_digit() {
        i += 1;
    }
    if i < bb.len() && bb[i] == b'.' {
        i += 1;
        while i < bb.len() && bb[i].is_ascii_digit() {
            i += 1;
        }
    }
    let mant_end = i;
    if mant_end == 0 || (mant_end == 1 && bb[0] == b'.') {
        if t.is_empty() {
            return 0.0;
        }
        errs.push(format!("'{s}': expected a numeric value"));
        return 0.0;
    }
    if i < bb.len() && bb[i] == b'e' {
        let mut k = i + 1;
        if k < bb.len() && (bb[k] == b'+' || bb[k] == b'-') {
            k += 1;
        }
        let ds = k;
        while k < bb.len() && bb[k].is_ascii_digit() {
            k += 1;
        }
        if k > ds {
            i = k;
        }
    }
    if i < bb.len() {
        errs.push(format!("'{s}': value not completely converted"));
    }
    sign * body[..i].parse::<f64>().unwrap_or(0.0)
}

fn pad(spec: &Spec, body: &[u8], out: &mut Vec<u8>) {
    let w = spec.width.unwrap_or(0);
    // Bytes, as bash's printf and coreutils' (printf(3) counts bytes).
    let len = body.len();
    if len >= w {
        out.extend_from_slice(body);
    } else if spec.minus {
        out.extend_from_slice(body);
        out.extend(std::iter::repeat_n(b' ', w - len));
    } else {
        out.extend(std::iter::repeat_n(b' ', w - len));
        out.extend_from_slice(body);
    }
}

/// Assemble sign/prefix/digits with zero padding and width.
fn num_out(spec: &Spec, sign: &str, prefix: &str, digits: &str, allow_zero: bool, out: &mut Vec<u8>) {
    let w = spec.width.unwrap_or(0);
    let len = sign.len() + prefix.len() + digits.len();
    if spec.zero && !spec.minus && allow_zero && len < w {
        out.extend_from_slice(sign.as_bytes());
        out.extend_from_slice(prefix.as_bytes());
        out.extend(std::iter::repeat_n(b'0', w - len));
        out.extend_from_slice(digits.as_bytes());
    } else {
        let s = format!("{sign}{prefix}{digits}");
        pad(spec, s.as_bytes(), out);
    }
}

fn fmt_e(v: f64, prec: usize, upper: bool) -> String {
    let s = format!("{:.*e}", prec, v);
    let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
    let ev: i32 = e.parse().unwrap_or(0);
    let r = format!("{m}e{}{:02}", if ev < 0 { '-' } else { '+' }, ev.abs());
    if upper { r.to_uppercase() } else { r }
}

fn fmt_g(v: f64, prec: usize, alt: bool, upper: bool) -> String {
    let p = if prec == 0 { 1 } else { prec };
    let x: i32 = if v == 0.0 {
        0
    } else {
        let s = format!("{:.*e}", p - 1, v);
        s.split_once('e').and_then(|(_, e)| e.parse().ok()).unwrap_or(0)
    };
    let mut s = if x < -4 || x >= p as i32 {
        fmt_e(v, p - 1, upper)
    } else {
        format!("{:.*}", (p as i32 - 1 - x).max(0) as usize, v)
    };
    if !alt {
        let (mant, exp) = match s.find(['e', 'E']) {
            Some(i) => (s[..i].to_string(), s[i..].to_string()),
            None => (s.clone(), String::new()),
        };
        let mant = if mant.contains('.') { mant.trim_end_matches('0').trim_end_matches('.').to_string() } else { mant };
        s = format!("{mant}{exp}");
    }
    s
}

fn fmt_a(v: f64, upper: bool) -> String {
    if v == 0.0 {
        return if upper { "0X0P+0".into() } else { "0x0p+0".into() };
    }
    let bits = v.to_bits();
    let mut exp = ((bits >> 52) & 0x7ff) as i32;
    let mant = bits & ((1u64 << 52) - 1);
    let lead = if exp == 0 {
        exp = -1022;
        0
    } else {
        exp -= 1023;
        1
    };
    let mut hex = format!("{mant:013x}");
    while hex.ends_with('0') {
        hex.pop();
    }
    let s = if hex.is_empty() {
        format!("0x{lead}p{}{}", if exp < 0 { '-' } else { '+' }, exp.abs())
    } else {
        format!("0x{lead}.{hex}p{}{}", if exp < 0 { '-' } else { '+' }, exp.abs())
    };
    if upper { s.to_uppercase() } else { s }
}

/// bash-style `%q` quoting.
pub fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".into();
    }
    if s.chars().any(|c| c.is_control()) {
        let mut o = String::from("$'");
        for c in s.chars() {
            match c {
                '\n' => o.push_str("\\n"),
                '\t' => o.push_str("\\t"),
                '\r' => o.push_str("\\r"),
                '\x1b' => o.push_str("\\E"),
                '\x07' => o.push_str("\\a"),
                '\x08' => o.push_str("\\b"),
                '\x0c' => o.push_str("\\f"),
                '\x0b' => o.push_str("\\v"),
                '\\' => o.push_str("\\\\"),
                '\'' => o.push_str("\\'"),
                c if c.is_control() => o.push_str(&format!("\\{:03o}", c as u32 & 0xff)),
                c => o.push(c),
            }
        }
        o.push('\'');
        return o;
    }
    let mut o = String::with_capacity(s.len() + 4);
    for (i, c) in s.chars().enumerate() {
        let special = matches!(
            c,
            ' ' | '\'' | '"' | '\\' | '$' | '`' | '!' | '&' | '*' | '(' | ')' | ';' | '<' | '>' | '|' | '?' | '[' | ']'
                | '{' | '}' | '#' | '\t'
        ) || (c == '~' && i == 0);
        if special {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

/// Run the format once. Returns true if output must stop (`\c`).
/// At `[flags][width][.prec](FORMAT)T` (after the `%`): ((end of the
/// flags, start of FORMAT), position of the `)` before `T`).
fn time_conv(fmt: &[u8], i: usize) -> Option<((usize, usize), usize)> {
    let mut j = i;
    while j < fmt.len() && matches!(fmt[j], b'-' | b'+' | b' ' | b'#' | b'0'..=b'9' | b'.') {
        j += 1;
    }
    if fmt.get(j) != Some(&b'(') {
        return None;
    }
    let close = (j + 1..fmt.len().saturating_sub(1)).find(|&k| fmt[k] == b')' && fmt[k + 1] == b'T')?;
    Some(((j, j + 1), close))
}

/// Flags, width and precision of a conversion (no `*`).
fn parse_flags(f: &[u8]) -> Spec {
    let mut sp = Spec::default();
    let mut i = 0;
    while i < f.len() {
        match f[i] {
            b'-' => sp.minus = true,
            b'+' => sp.plus = true,
            b' ' => sp.space = true,
            b'#' => sp.alt = true,
            b'0' => sp.zero = true,
            _ => break,
        }
        i += 1;
    }
    let mut w = 0usize;
    while i < f.len() && f[i].is_ascii_digit() {
        w = w * 10 + (f[i] - b'0') as usize;
        i += 1;
    }
    if w > 0 {
        sp.width = Some(w);
    }
    if f.get(i) == Some(&b'.') {
        i += 1;
        let mut p = 0usize;
        while i < f.len() && f[i].is_ascii_digit() {
            p = p * 10 + (f[i] - b'0') as usize;
            i += 1;
        }
        sp.prec = Some(p);
    }
    sp
}

fn format_once(fmt: &[u8], a: &mut Args, out: &mut Vec<u8>) -> bool {
    let mut i = 0;
    while i < fmt.len() {
        let c = fmt[i];
        if c == b'\\' {
            let (n, stop) = escape(fmt, i, EscMode::Format, out);
            if stop {
                return true;
            }
            i = n;
            continue;
        }
        if c != b'%' {
            out.push(c);
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        if i < fmt.len() && fmt[i] == b'%' {
            out.push(b'%');
            i += 1;
            continue;
        }
        let mut sp = Spec::default();
        // bash's %(FORMAT)T: a time (seconds since the epoch; -1 or empty
        // now, -2 when the shell started) through strftime.
        if let Some(((flags_end, tfmt_start), close_at)) = time_conv(fmt, i) {
            let tfmt = String::from_utf8_lossy(&fmt[tfmt_start..close_at]).into_owned();
            let arg = a.next().unwrap_or("").trim().to_string();
            let (now, nsec) = crate::time::now();
            let secs = match arg.as_str() {
                "" | "-1" | "-2" => now,
                s => s.parse::<i64>().unwrap_or_else(|_| {
                    a.errs.push(format!("{s}: invalid number"));
                    0
                }),
            };
            let zone = crate::time::zone_from_env(a.env);
            let tm = crate::time::to_tm(secs, if arg.is_empty() || arg == "-1" { nsec } else { 0 }, &zone);
            let text = crate::time::strftime(if tfmt.is_empty() { "%X" } else { &tfmt }, &tm);
            let spec = parse_flags(&fmt[i..flags_end]);
            pad(&spec, text.as_bytes(), out);
            i = close_at + 2;
            continue;
        }
        while i < fmt.len() {
            match fmt[i] {
                b'-' => sp.minus = true,
                b'+' => sp.plus = true,
                b' ' => sp.space = true,
                b'#' => sp.alt = true,
                b'0' => sp.zero = true,
                b'\'' => {}
                _ => break,
            }
            i += 1;
        }
        if i < fmt.len() && fmt[i] == b'*' {
            i += 1;
            let v = a.int();
            if v < 0 {
                sp.minus = true;
            }
            sp.width = Some(v.unsigned_abs().min(1 << 20) as usize);
        } else {
            let mut w = None;
            while i < fmt.len() && fmt[i].is_ascii_digit() {
                w = Some(w.unwrap_or(0usize).saturating_mul(10).saturating_add((fmt[i] - b'0') as usize).min(1 << 20));
                i += 1;
            }
            sp.width = w;
        }
        if i < fmt.len() && fmt[i] == b'.' {
            i += 1;
            if i < fmt.len() && fmt[i] == b'*' {
                i += 1;
                let v = a.int();
                sp.prec = if v < 0 { None } else { Some(v.min(1 << 20) as usize) };
            } else {
                let mut p = 0usize;
                while i < fmt.len() && fmt[i].is_ascii_digit() {
                    p = p.saturating_mul(10).saturating_add((fmt[i] - b'0') as usize).min(1 << 20);
                    i += 1;
                }
                sp.prec = Some(p);
            }
        }
        while i < fmt.len() && matches!(fmt[i], b'h' | b'l' | b'L' | b'j' | b'z' | b't') {
            i += 1;
        }
        let Some(&conv) = fmt.get(i) else {
            a.errs.push(format!("{}: invalid conversion specification", String::from_utf8_lossy(&fmt[start..])));
            out.extend_from_slice(&fmt[start..]);
            return false;
        };
        i += 1;
        match conv {
            b's' => {
                let s = a.next().unwrap_or("").as_bytes();
                let s = match sp.prec {
                    Some(p) if p < s.len() => &s[..p],
                    _ => s,
                };
                pad(&sp, s, out);
            }
            b'b' => {
                let (v, stop) = expand(a.next().unwrap_or("").as_bytes(), EscMode::B);
                let v = match sp.prec {
                    Some(p) if p < v.len() => v[..p].to_vec(),
                    _ => v,
                };
                pad(&sp, &v, out);
                if stop {
                    return true;
                }
            }
            b'q' => {
                let q = shell_quote(a.next().unwrap_or(""));
                pad(&sp, q.as_bytes(), out);
            }
            b'c' => {
                let s = a.next().unwrap_or("");
                let ch: String = s.chars().take(1).collect();
                pad(&sp, ch.as_bytes(), out);
            }
            b'd' | b'i' => {
                let v = a.int();
                let mut digits = v.unsigned_abs().to_string();
                if let Some(p) = sp.prec {
                    if p == 0 && v == 0 {
                        digits.clear();
                    } else if digits.len() < p {
                        digits = format!("{}{digits}", "0".repeat(p - digits.len()));
                    }
                }
                let sign = if v < 0 {
                    "-"
                } else if sp.plus {
                    "+"
                } else if sp.space {
                    " "
                } else {
                    ""
                };
                num_out(&sp, sign, "", &digits, sp.prec.is_none(), out);
            }
            b'u' | b'o' | b'x' | b'X' => {
                let v = a.int();
                let u = if v < 0 { (v as i64) as u64 } else { v as u64 };
                let mut digits = match conv {
                    b'u' => u.to_string(),
                    b'o' => format!("{u:o}"),
                    b'x' => format!("{u:x}"),
                    _ => format!("{u:X}"),
                };
                if let Some(p) = sp.prec {
                    if p == 0 && u == 0 {
                        digits.clear();
                    } else if digits.len() < p {
                        digits = format!("{}{digits}", "0".repeat(p - digits.len()));
                    }
                }
                let prefix = if sp.alt && u != 0 {
                    match conv {
                        b'x' => "0x",
                        b'X' => "0X",
                        _ => "",
                    }
                } else {
                    ""
                };
                if sp.alt && conv == b'o' && !digits.starts_with('0') {
                    digits.insert(0, '0');
                }
                num_out(&sp, "", prefix, &digits, sp.prec.is_none(), out);
            }
            b'f' | b'F' | b'e' | b'E' | b'g' | b'G' | b'a' | b'A' => {
                let v = a.float();
                let upper = conv.is_ascii_uppercase();
                let neg = v.is_sign_negative() && !(v == 0.0 && !v.is_sign_negative()) && !v.is_nan();
                let av = v.abs();
                let sign = if neg {
                    "-"
                } else if sp.plus {
                    "+"
                } else if sp.space {
                    " "
                } else {
                    ""
                };
                if !av.is_finite() {
                    let t = if av.is_nan() { "nan" } else { "inf" };
                    let t = if upper { t.to_uppercase() } else { t.to_string() };
                    num_out(&sp, sign, "", &t, false, out);
                    continue;
                }
                let prec = sp.prec.unwrap_or(6);
                let mut body = match conv {
                    b'f' | b'F' => format!("{:.*}", prec, av),
                    b'e' | b'E' => fmt_e(av, prec, upper),
                    b'g' | b'G' => fmt_g(av, prec, sp.alt, upper),
                    _ => fmt_a(av, upper),
                };
                if sp.alt && prec == 0 && matches!(conv, b'f' | b'F' | b'e' | b'E') && !body.contains('.') {
                    match body.find(['e', 'E']) {
                        Some(k) => body.insert(k, '.'),
                        None => body.push('.'),
                    }
                }
                num_out(&sp, sign, "", &body, true, out);
            }
            _ => {
                a.errs.push(format!("{}: invalid conversion specification", String::from_utf8_lossy(&fmt[start..i])));
                return true;
            }
        }
    }
    false
}

/// Format a single argument with a printf format (used by `seq -f`).
pub(crate) fn format_one(fmt: &str, arg: &str) -> String {
    let v = [arg.to_string()];
    let mut a = Args { v: &v, idx: 0, errs: Vec::new(), env: &[] };
    let mut out = Vec::new();
    format_once(fmt.as_bytes(), &mut a, &mut out);
    String::from_utf8_lossy(&out).into_owned()
}

const PRINTF_HELP: &str = "Usage: printf FORMAT [ARGUMENT]...\n\
Print ARGUMENT(s) according to FORMAT (C printf syntax with %b, %q, \\NNN escapes).\n";

/// `printf FORMAT [ARG]...`
pub fn printf(args: &[String], ctx: &mut Ctx) -> i32 {
    let prog = "printf";
    if args.len() == 2 && args[1] == "--help" {
        return common::help(ctx.stdout, PRINTF_HELP);
    }
    if args.len() == 2 && args[1] == "--version" {
        return common::version(ctx.stdout, prog);
    }
    let mut i = 1;
    if args.get(1).map(|s| s.as_str()) == Some("--") {
        i = 2;
    }
    let Some(fmt) = args.get(i) else {
        common::usage_err(ctx.stderr, prog, "missing operand");
        return 1;
    };
    let mut a = Args { v: &args[i + 1..], idx: 0, errs: Vec::new(), env: ctx.env };
    let mut out = Vec::new();
    loop {
        let before = a.idx;
        let stop = format_once(fmt.as_bytes(), &mut a, &mut out);
        if stop || a.idx >= a.v.len() || a.idx == before {
            break;
        }
        if qcore::interrupted() {
            return 130;
        }
    }
    let mut status = 0;
    if let Err(e) = ctx.stdout.write_all(&out).and_then(|_| ctx.stdout.flush()) {
        return common::write_failed(ctx.stderr, prog, &e);
    }
    for e in &a.errs {
        common::err(ctx.stderr, prog, e);
        status = 1;
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::run;

    fn p(a: &[&str]) -> String {
        let mut v = vec!["printf"];
        v.extend_from_slice(a);
        run(printf, &v, b"").1
    }

    #[test]
    fn formats() {
        assert_eq!(p(&["%s-%s\\n", "a", "b", "c"]), "a-b\nc-\n");
        assert_eq!(p(&["%5s|%-5s|%.2s\\n", "ab", "cd", "xyz"]), "   ab|cd   |xy\n");
        assert_eq!(p(&["%d %i %05d %-4d| %+d % d\\n", "42", "-7", "-42", "3", "5", "6"]), "42 -7 -0042 3   | +5  6\n");
        assert_eq!(p(&["%x %X %o %#x %#o %u\\n", "255", "255", "8", "255", "8", "-1"]), "ff FF 10 0xff 010 18446744073709551615\n");
        assert_eq!(p(&["%.3d|%5.3d|%.0d|\\n", "7", "7", "0"]), "007|  007||\n");
        assert_eq!(p(&["%f %.2f %e %E\\n", "3.14159", "2.5", "12345.678", "0.00012"]), "3.141590 2.50 1.234568e+04 1.200000E-04\n");
        assert_eq!(p(&["%g %g %g %g %G\\n", "100000", "1000000", "0.0001", "0.00001", "1e-10"]), "100000 1e+06 0.0001 1e-05 1E-10\n");
        assert_eq!(p(&["%g %#g %.3g\\n", "3.5", "3.5", "3.14159"]), "3.5 3.50000 3.14\n");
        assert_eq!(p(&["%*d|%-*d|%.*f\\n", "4", "1", "3", "2", "1", "3.14159"]), "   1|2  |3.1\n");
        assert_eq!(p(&["%c%c\\n", "hello", "é"]), "hé\n");
        assert_eq!(p(&["%d %d\\n", "'A", "\"a"]), "65 97\n");
        assert_eq!(p(&["%d\\n", "0x1F"]), "31\n");
        assert_eq!(p(&["%d\\n", "010"]), "8\n");
        assert_eq!(p(&["%%|\\n"]), "%|\n");
        assert_eq!(p(&["%08.3f|%-8.2e|\\n", "-3.14159", "1234.5"]), "-003.142|1.23e+03|\n");
        assert_eq!(p(&["%f %F %5.1f\\n", "inf", "-inf", "nan"]), "inf -INF   nan\n");
        assert_eq!(p(&["%a\\n", "1"]), "0x1p+0\n");
    }

    #[test]
    fn escapes_and_b() {
        assert_eq!(p(&["a\\tb\\101\\x41\\0101\\n"]), "a\tbAA\u{8}1\n");
        assert_eq!(p(&["%b|%b\\n", "x\\ty", "\\0101\\101"]), "x\ty|AA\n");
        assert_eq!(p(&["%b", "abc\\cdef", "ghi"]), "abc");
        assert_eq!(p(&["one\\ctwo"]), "one");
        assert_eq!(p(&["\\u00e9\\U0001F600\\n"]), "é😀\n");
        assert_eq!(p(&["%q %q %q %q\\n", "a b", "it's", "", "x\ny"]), "a\\ b it\\'s '' $'x\\ny'\n");
        assert_eq!(p(&["%s\\n"]), "\n");
        assert_eq!(p(&["plain"]), "plain");
    }

    #[test]
    fn errors() {
        let (c, o, e) = run(printf, &["printf", "%d|%d\\n", "abc", "12x"], b"");
        assert_eq!(c, 1);
        assert_eq!(o, "0|12\n");
        assert!(e.contains("'abc': expected a numeric value"), "{e}");
        assert!(e.contains("'12x': value not completely converted"), "{e}");
        let (c, _, e) = run(printf, &["printf"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("missing operand"));
    }

    #[test]
    fn echo_bash() {
        let e = |a: &[&str]| {
            let mut v = vec!["echo"];
            v.extend_from_slice(a);
            run(echo, &v, b"").1
        };
        assert_eq!(e(&["a", "b"]), "a b\n");
        assert_eq!(e(&["-n", "x"]), "x");
        assert_eq!(e(&["a\\tb"]), "a\\tb\n");
        assert_eq!(e(&["-e", "a\\tb\\0101\\x42"]), "a\tbAB\n");
        assert_eq!(e(&["-ne", "x\\n"]), "x\n");
        assert_eq!(e(&["-e", "a\\cb", "c"]), "a");
        assert_eq!(e(&["-eE", "a\\tb"]), "a\\tb\n");
        assert_eq!(e(&["-x", "y"]), "-x y\n");
        assert_eq!(e(&["--", "y"]), "-- y\n");
        assert_eq!(e(&["-"]), "-\n");
        assert_eq!(e(&[]), "\n");
    }
}
