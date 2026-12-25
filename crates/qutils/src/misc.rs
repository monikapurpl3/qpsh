//! Small applets: true false yes seq factor.

use std::io::{BufWriter, Write};

use crate::common::{self, Ctx, Getopt, HELP, HasArg, LongOpt, VERSION_OPT, lo, squote};

pub const APPLETS: &[(&str, crate::common::Applet)] =
    &[("true", true_), ("false", false_), ("yes", yes), ("seq", seq), ("factor", factor)];

/// `true` — ignores its arguments.
pub fn true_(_args: &[String], _ctx: &mut Ctx) -> i32 {
    0
}

/// `false` — ignores its arguments.
pub fn false_(_args: &[String], _ctx: &mut Ctx) -> i32 {
    1
}

/// `yes [STRING]...`
pub fn yes(args: &[String], ctx: &mut Ctx) -> i32 {
    match args.get(1).map(|s| s.as_str()) {
        Some("--help") if args.len() == 2 => return common::help(ctx.stdout, "Usage: yes [STRING]...\nRepeatedly output a line with all specified STRING(s), or 'y'.\n"),
        Some("--version") if args.len() == 2 => return common::version(ctx.stdout, "yes"),
        _ => {}
    }
    let ops: Vec<&str> = args[1..].iter().map(|s| s.as_str()).skip_while(|s| *s == "--").collect();
    let line = if ops.is_empty() { "y".to_string() } else { ops.join(" ") };
    let mut unit = line.into_bytes();
    unit.push(b'\n');
    let mut buf = Vec::with_capacity(common::BUF + unit.len());
    while buf.len() < common::BUF {
        buf.extend_from_slice(&unit);
    }
    loop {
        if qcore::interrupted() {
            return 130;
        }
        if let Err(e) = ctx.stdout.write_all(&buf) {
            return common::write_failed(ctx.stderr, "yes", &e);
        }
    }
}

// ---------------------------------------------------------------------------
// seq
// ---------------------------------------------------------------------------

struct Num {
    v: f64,
    int: Option<i128>,
    /// Digits after the decimal point (None = exponent notation).
    prec: Option<usize>,
    text: String,
}

fn parse_num(s: &str) -> Option<Num> {
    let t = s.trim();
    let t = t.strip_prefix('+').unwrap_or(t);
    if t.is_empty() {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    if matches!(lower.trim_start_matches('-'), "inf" | "infinity") {
        let v = if lower.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY };
        return Some(Num { v, int: None, prec: None, text: t.to_string() });
    }
    if lower.contains("nan") {
        return None;
    }
    let v: f64 = t.parse().ok()?;
    let has_exp = lower.contains('e');
    let int = if !has_exp && !t.contains('.') { t.parse::<i128>().ok() } else { None };
    let prec = if has_exp {
        None
    } else {
        Some(t.split_once('.').map(|(_, f)| f.len()).unwrap_or(0))
    };
    Some(Num { v, int, prec, text: t.to_string() })
}

/// `seq [-f FMT] [-s SEP] [-w] [FIRST [INCR]] LAST`
pub fn seq(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[lo("format", HasArg::Req, 'f'), lo("separator", HasArg::Req, 's'), lo("equal-width", HasArg::No, 'w')];
    let mut fmt: Option<String> = None;
    let mut sep = "\n".to_string();
    let mut width = false;
    let mut g = Getopt::new(args, "+f:s:w", L);
    g.numbers_are_operands = true;
    while let Some(r) = g.next() {
        match r {
            Ok(('f', v)) => fmt = v,
            Ok(('s', v)) => sep = v.unwrap_or_default(),
            Ok(('w', _)) => width = true,
            Ok((HELP, _)) => return common::help(ctx.stdout, "Usage: seq [OPTION]... LAST\n  or:  seq [OPTION]... FIRST LAST\n  or:  seq [OPTION]... FIRST INCREMENT LAST\nPrint numbers from FIRST to LAST, in steps of INCREMENT.\n\n  -f, --format=FORMAT      use printf style floating-point FORMAT\n  -s, --separator=STRING   use STRING to separate numbers (default: \\n)\n  -w, --equal-width        equalize width by padding with leading zeroes\n"),
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "seq"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "seq", e);
                return 1;
            }
        }
    }
    let ops = g.operands();
    if ops.is_empty() {
        common::usage_err(ctx.stderr, "seq", "missing operand");
        return 1;
    }
    if ops.len() > 3 {
        common::usage_err(ctx.stderr, "seq", format!("extra operand {}", squote(&ops[3])));
        return 1;
    }
    let mut nums = Vec::new();
    for o in &ops {
        match parse_num(o) {
            Some(n) => nums.push(n),
            None => {
                common::usage_err(ctx.stderr, "seq", format!("invalid floating point argument: {}", squote(o)));
                return 1;
            }
        }
    }
    let one = || Num { v: 1.0, int: Some(1), prec: Some(0), text: "1".into() };
    let (first, step, last) = match nums.len() {
        1 => (one(), one(), nums.remove(0)),
        2 => {
            let l = nums.remove(1);
            (nums.remove(0), one(), l)
        }
        _ => {
            let l = nums.remove(2);
            let s = nums.remove(1);
            (nums.remove(0), s, l)
        }
    };
    if step.v == 0.0 {
        common::usage_err(ctx.stderr, "seq", format!("invalid Zero increment value: {}", squote(&step.text)));
        return 1;
    }
    if let Some(f) = &fmt {
        let n = f.matches('%').count() - 2 * f.matches("%%").count();
        if n != 1 {
            common::err(ctx.stderr, "seq", format!("format {} has {} % directive", squote(f), if n == 0 { "no" } else { "too many" }));
            return 1;
        }
    }
    let mut out = BufWriter::with_capacity(ctx.out_buffer(common::BUF), &mut *ctx.stdout);
    let mut wrote_any = false;
    // Fast integer path.
    if let (Some(a), Some(s), Some(b), None, false) = (first.int, step.int, last.int, &fmt, width) {
        let mut x = a;
        let mut buf: Vec<u8> = Vec::with_capacity(common::BUF + 64);
        let sepb = sep.as_bytes();
        let mut tmp = itoa_buf();
        while (s > 0 && x <= b) || (s < 0 && x >= b) {
            if wrote_any {
                buf.extend_from_slice(sepb);
            }
            buf.extend_from_slice(fmt_i128(x, &mut tmp));
            wrote_any = true;
            if buf.len() >= common::BUF {
                if let Err(e) = out.write_all(&buf) {
                    return common::write_failed(ctx.stderr, "seq", &e);
                }
                buf.clear();
                if qcore::interrupted() {
                    return 130;
                }
            }
            x = match x.checked_add(s) {
                Some(n) => n,
                None => break,
            };
        }
        if wrote_any {
            buf.push(b'\n');
        }
        return match out.write_all(&buf).and_then(|_| out.flush()) {
            Ok(()) => 0,
            Err(e) => common::write_failed(ctx.stderr, "seq", &e),
        };
    }
    let prec = match (first.prec, step.prec) {
        (Some(a), Some(b)) => Some(a.max(b)),
        _ => None,
    };
    let render = |x: f64| -> String {
        if let Some(f) = &fmt {
            return crate::printf::format_one(f, &format!("{x}"));
        }
        match prec {
            Some(p) => format!("{:.*}", p, x),
            None => crate::printf::format_one("%g", &format!("{x}")),
        }
    };
    let w = if width {
        let lp = match (prec, last.prec) {
            (Some(p), Some(_)) => render(last.v).len().max(format!("{:.*}", p, last.v).len()),
            _ => render(last.v).len(),
        };
        lp.max(render(first.v).len())
    } else {
        0
    };
    let pad = |s: String| -> String {
        if s.len() >= w {
            return s;
        }
        match s.strip_prefix('-') {
            Some(rest) => format!("-{}{rest}", "0".repeat(w - s.len())),
            None => format!("{}{s}", "0".repeat(w - s.len())),
        }
    };
    let mut i: u64 = 0;
    loop {
        let x = first.v + i as f64 * step.v;
        let beyond = if step.v > 0.0 { x > last.v } else { x < last.v };
        if beyond {
            // Print a final value that formats identically to LAST.
            if !(fmt.is_none() && render(x) == render(last.v)) {
                break;
            }
        }
        if wrote_any {
            let _ = out.write_all(sep.as_bytes());
        }
        if let Err(e) = out.write_all(pad(render(x)).as_bytes()) {
            return common::write_failed(ctx.stderr, "seq", &e);
        }
        wrote_any = true;
        if beyond || !x.is_finite() {
            break;
        }
        i += 1;
        if i % 4096 == 0 && qcore::interrupted() {
            return 130;
        }
    }
    if wrote_any {
        let _ = out.write_all(b"\n");
    }
    match out.flush() {
        Ok(()) => 0,
        Err(e) => common::write_failed(ctx.stderr, "seq", &e),
    }
}

fn itoa_buf() -> [u8; 48] {
    [0u8; 48]
}

fn fmt_i128(x: i128, buf: &mut [u8; 48]) -> &[u8] {
    let mut i = buf.len();
    let neg = x < 0;
    let mut u = x.unsigned_abs();
    loop {
        i -= 1;
        buf[i] = b'0' + (u % 10) as u8;
        u /= 10;
        if u == 0 {
            break;
        }
    }
    if neg {
        i -= 1;
        buf[i] = b'-';
    }
    &buf[i..]
}

// ---------------------------------------------------------------------------
// factor
// ---------------------------------------------------------------------------

/// Arithmetic modulo an odd number in Montgomery form: a product takes two
/// multiplications instead of a 128-bit division.
struct Mont {
    n: u64,
    /// -1/n mod 2^64.
    ninv: u64,
    /// 2^64 mod n (the number 1) and 2^128 mod n (to convert).
    one: u64,
    r2: u64,
}

impl Mont {
    fn new(n: u64) -> Mont {
        // Newton's iteration doubles the correct bits: 3, 6, ... 96.
        let mut inv = n;
        for _ in 0..5 {
            inv = inv.wrapping_mul(2u64.wrapping_sub(n.wrapping_mul(inv)));
        }
        let one = ((1u128 << 64) % n as u128) as u64;
        let r2 = ((one as u128 * one as u128) % n as u128) as u64;
        Mont { n, ninv: inv.wrapping_neg(), one, r2 }
    }
    #[inline]
    fn mul(&self, a: u64, b: u64) -> u64 {
        let t = a as u128 * b as u128;
        let m = (t as u64).wrapping_mul(self.ninv);
        let (sum, over) = t.overflowing_add(m as u128 * self.n as u128);
        let r = (sum >> 64) as u64;
        if over || r >= self.n { r.wrapping_sub(self.n) } else { r }
    }
    #[inline]
    fn add(&self, a: u64, b: u64) -> u64 {
        let (r, over) = a.overflowing_add(b);
        if over || r >= self.n { r.wrapping_sub(self.n) } else { r }
    }
    fn from(&self, a: u64) -> u64 {
        self.mul(a % self.n, self.r2)
    }
    fn pow(&self, mut b: u64, mut e: u64) -> u64 {
        let mut r = self.one;
        while e > 0 {
            if e & 1 == 1 {
                r = self.mul(r, b);
            }
            b = self.mul(b, b);
            e >>= 1;
        }
        r
    }
}

const SMALL_PRIMES: [u64; 15] = [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47];

/// Whether an odd `n` without factors up to 47 is prime (Miller-Rabin with
/// bases that are exact for 64-bit numbers).
fn is_prime(n: u64, m: &Mont) -> bool {
    if n < 53 * 53 {
        return true;
    }
    let s = (n - 1).trailing_zeros();
    let d = (n - 1) >> s;
    let minus_one = n - m.one;
    let bases: &[u64] = if n < 4_759_123_141 { &[2, 7, 61] } else { &SMALL_PRIMES[..12] };
    'outer: for &a in bases {
        if a % n == 0 {
            continue;
        }
        let mut x = m.pow(m.from(a), d);
        if x == m.one || x == minus_one {
            continue;
        }
        for _ in 1..s {
            x = m.mul(x, x);
            if x == minus_one {
                continue 'outer;
            }
        }
        return false;
    }
    true
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// A proper factor of an odd composite: Pollard's rho as Brent does it,
/// with one gcd for a batch of steps.
fn rho(n: u64, m: &Mont) -> u64 {
    let mut c = 1u64;
    loop {
        let cm = m.from(c);
        let f = |x: u64| m.add(m.mul(x, x), cm);
        let (mut y, mut r, mut q) = (m.from(2), 1u64, m.one);
        let (mut g, mut x, mut ys) = (1u64, y, y);
        while g == 1 {
            x = y;
            for _ in 0..r {
                y = f(y);
            }
            let mut k = 0;
            while k < r && g == 1 {
                ys = y;
                for _ in 0..(r - k).min(64) {
                    y = f(y);
                    q = m.mul(q, x.abs_diff(y));
                }
                g = gcd(q, n);
                k += 64;
            }
            r *= 2;
        }
        if g == n {
            // The batch went past the factor: its steps one by one.
            loop {
                ys = f(ys);
                g = gcd(x.abs_diff(ys), n);
                if g != 1 {
                    break;
                }
            }
        }
        if g != n {
            return g;
        }
        c += 1;
    }
}

fn factorize(n: u64, out: &mut Vec<u64>) {
    if n == 0 {
        return;
    }
    let mut n = n;
    for p in SMALL_PRIMES {
        while n % p == 0 {
            out.push(p);
            n /= p;
        }
    }
    if n > 1 {
        factor_odd(n, out);
    }
}

/// `n` has no factor up to 47.
fn factor_odd(n: u64, out: &mut Vec<u64>) {
    let m = Mont::new(n);
    if is_prime(n, &m) {
        out.push(n);
        return;
    }
    let d = rho(n, &m);
    factor_odd(d, out);
    factor_odd(n / d, out);
}

/// `factor [NUMBER]...`
pub fn factor(args: &[String], ctx: &mut Ctx) -> i32 {
    match args.get(1).map(|s| s.as_str()) {
        Some("--help") => return common::help(ctx.stdout, "Usage: factor [NUMBER]...\nPrint the prime factors of each specified integer NUMBER.\n"),
        Some("--version") => return common::version(ctx.stdout, "factor"),
        _ => {}
    }
    let mut nums: Vec<String> = args[1..].iter().filter(|a| a.as_str() != "--").cloned().collect();
    if nums.is_empty() {
        let mut s = String::new();
        let mut buf = Vec::new();
        let _ = ctx.stdin.read_to_end(&mut buf);
        s.push_str(&String::from_utf8_lossy(&buf));
        nums = s.split_whitespace().map(|x| x.to_string()).collect();
    }
    let mut out = BufWriter::with_capacity(ctx.out_buffer(8192), &mut *ctx.stdout);
    let mut status = 0;
    for n in &nums {
        let t = n.trim().strip_prefix('+').unwrap_or(n.trim());
        match t.parse::<u64>() {
            Ok(v) => {
                let mut f = Vec::new();
                factorize(v, &mut f);
                f.sort_unstable();
                let _ = write!(out, "{v}:");
                for p in f {
                    let _ = write!(out, " {p}");
                }
                let _ = writeln!(out);
            }
            Err(_) => {
                let _ = out.flush();
                let why = if !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit()) { "is too large" } else { "is not a valid positive integer" };
                common::err(ctx.stderr, "factor", format!("{} {why}", squote(n)));
                status = 1;
            }
        }
    }
    match out.flush() {
        Ok(()) => status,
        Err(e) => common::write_failed(ctx.stderr, "factor", &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::run;

    fn s(a: &[&str]) -> String {
        let mut v = vec!["seq"];
        v.extend_from_slice(a);
        run(seq, &v, b"").1
    }

    /// Checked against GNU factor.
    #[test]
    fn factor_cases() {
        for (n, want) in [
            ("0", "0:\n"),
            ("1", "1:\n"),
            ("360", "360: 2 2 2 3 3 5\n"),
            ("2809", "2809: 53 53\n"),
            ("4759123141", "4759123141: 48781 97561\n"),
            ("9223372036854775807", "9223372036854775807: 7 7 73 127 337 92737 649657\n"),
            ("18446744073709551557", "18446744073709551557: 18446744073709551557\n"),
            ("18446744073709551615", "18446744073709551615: 3 5 17 257 641 65537 6700417\n"),
        ] {
            assert_eq!(run(factor, &["factor", n], b"").1, want);
        }
    }

    #[test]
    fn seq_cases() {
        assert_eq!(s(&["3"]), "1\n2\n3\n");
        assert_eq!(s(&["2", "4"]), "2\n3\n4\n");
        assert_eq!(s(&["10", "-3", "1"]), "10\n7\n4\n1\n");
        assert_eq!(s(&["-1", "1"]), "-1\n0\n1\n");
        assert_eq!(s(&["5", "1"]), "");
        assert_eq!(s(&["0", "0.1", "0.3"]), "0.0\n0.1\n0.2\n0.3\n");
        assert_eq!(s(&["1", "0.5", "2"]), "1.0\n1.5\n2.0\n");
        assert_eq!(s(&["0", "0.1", "1"]).lines().count(), 11);
        assert_eq!(s(&["-w", "8", "10"]), "08\n09\n10\n");
        assert_eq!(s(&["-w", "-1", "1"]), "-1\n00\n01\n");
        assert_eq!(s(&["-s", ",", "3"]), "1,2,3\n");
        assert_eq!(s(&["-f", "%03g", "3"]), "001\n002\n003\n");
        assert_eq!(s(&["-f", "x%.2fy", "1", "2"]), "x1.00y\nx2.00y\n");
        assert_eq!(s(&["1e1", "1e1"]), "10\n");
        let (c, _, e) = run(seq, &["seq", "1", "0", "3"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("invalid Zero increment value: '0'"));
        let (c, _, e) = run(seq, &["seq", "x"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("invalid floating point argument: 'x'"));
        assert_eq!(s(&["100000"]).len(), 588895);
    }

    #[test]
    fn factor_yes_true() {
        assert_eq!(run(factor, &["factor", "12", "97", "1", "18446744073709551557"], b"").1, "12: 2 2 3\n97: 97\n1:\n18446744073709551557: 18446744073709551557\n");
        assert_eq!(run(factor, &["factor"], b"600851475143\n").1, "600851475143: 71 839 1471 6857\n");
        assert_eq!(run(factor, &["factor", "18446744073709551615"], b"").1, "18446744073709551615: 3 5 17 257 641 65537 6700417\n");
        assert_eq!(run(factor, &["factor", "x"], b"").0, 1);
        assert_eq!(run(true_, &["true", "--help"], b"").0, 0);
        assert_eq!(run(false_, &["false"], b"").0, 1);
    }

    #[test]
    fn yes_broken_pipe() {
        struct Limited(usize);
        impl Write for Limited {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                if self.0 == 0 {
                    return Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
                }
                self.0 -= 1;
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let args = crate::common::testing::sv(&["yes", "hi"]);
        let mut out = Limited(3);
        let mut err = Vec::new();
        let mut inp: &[u8] = b"";
        let env = vec![];
        let mut ctx = Ctx {
            stdin: &mut inp,
            stdout: &mut out,
            stderr: &mut err,
            cwd: std::path::Path::new("C:/"),
            env: &env,
            stdout_tty: false,
            stdin_tty: false,
            host: &qcore::NullHost,
        };
        assert_eq!(yes(&args, &mut ctx), common::EPIPE_STATUS);
        assert!(err.is_empty());
    }
}
