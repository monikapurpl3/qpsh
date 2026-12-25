//! `date` — print or parse dates (GNU compatible), plus the shared
//! free-form date-string parser used by `touch -d`.

use std::io::{BufWriter, Write};

use crate::common::{self, Ctx, Getopt, HasArg, LongOpt, HELP, VERSION_OPT, lo};
use crate::time::{self, Zone};

pub const APPLETS: &[(&str, crate::common::Applet)] = &[("date", date)];

const USAGE: &str = "Usage: date [OPTION]... [+FORMAT]
Display the current time in the given FORMAT.

  -d, --date=STRING          display time described by STRING, not 'now'
  -f, --file=DATEFILE        like --date; once for each line of DATEFILE
  -I[FMT], --iso-8601[=FMT]  output date/time in ISO 8601 format.
                               FMT='date' (default), 'hours', 'minutes',
                               'seconds', or 'ns'
  -R, --rfc-email            output date and time in RFC 5322 format
      --rfc-3339=FMT         output date/time in RFC 3339 format.
                               FMT='date', 'seconds', or 'ns'
  -r, --reference=FILE       display the last modification time of FILE
  -s, --set=STRING           set time described by STRING (not permitted)
  -u, --utc, --universal     print or set Coordinated Universal Time (UTC)
      --help                 display this help and exit
      --version              output version information and exit
";

const L_RFC3339: char = '\u{E100}';
const L_DEBUG: char = '\u{E101}';

const LONG: &[LongOpt] = &[
    lo("date", HasArg::Req, 'd'),
    lo("file", HasArg::Req, 'f'),
    lo("iso-8601", HasArg::Opt, 'I'),
    lo("rfc-email", HasArg::No, 'R'),
    lo("rfc-2822", HasArg::No, 'R'),
    lo("rfc-3339", HasArg::Req, L_RFC3339),
    lo("reference", HasArg::Req, 'r'),
    lo("set", HasArg::Req, 's'),
    lo("utc", HasArg::No, 'u'),
    lo("universal", HasArg::No, 'u'),
    lo("uct", HasArg::No, 'u'),
    lo("debug", HasArg::No, L_DEBUG),
];

/// Match an argument against a list of keywords, allowing unambiguous
/// prefixes (like gnulib's argmatch).
fn argmatch<'a>(arg: &str, list: &[&'a str]) -> Option<&'a str> {
    if let Some(x) = list.iter().find(|x| **x == arg) {
        return Some(x);
    }
    let c: Vec<&&str> = list.iter().filter(|x| !arg.is_empty() && x.starts_with(arg)).collect();
    if c.len() == 1 { Some(c[0]) } else { None }
}

pub fn date(args: &[String], ctx: &mut Ctx) -> i32 {
    let prog = "date";
    let mut utc = false;
    let mut date_str: Option<String> = None;
    let mut file: Option<String> = None;
    let mut reference: Option<String> = None;
    let mut set: Option<String> = None;
    let mut fmt: Option<String> = None;
    let mut fmt_count = 0;
    let mut g = Getopt::new(args, "d:f:I::r:Rs:u", LONG);
    while let Some(r) = g.next() {
        let (c, v) = match r {
            Ok(x) => x,
            Err(e) => {
                common::usage_err(ctx.stderr, prog, e);
                return 1;
            }
        };
        match c {
            'd' => date_str = v,
            'f' => file = v,
            'r' => reference = v,
            's' => set = v,
            'u' => utc = true,
            'R' => {
                fmt_count += 1;
                fmt = Some("%a, %d %b %Y %H:%M:%S %z".into());
            }
            'I' => {
                let a = v.unwrap_or_else(|| "date".into());
                let kinds = ["date", "hours", "minutes", "seconds", "ns"];
                let Some(k) = argmatch(&a, &kinds) else {
                    common::err(ctx.stderr, prog, format!("invalid argument {} for '--iso-8601'", common::squote(&a)));
                    let _ = writeln!(ctx.stderr, "Valid arguments are:\n  - 'date'\n  - 'hours'\n  - 'minutes'\n  - 'seconds'\n  - 'ns'");
                    let _ = writeln!(ctx.stderr, "Try 'date --help' for more information.");
                    return 1;
                };
                fmt_count += 1;
                fmt = Some(
                    match k {
                        "date" => "%Y-%m-%d",
                        "hours" => "%Y-%m-%dT%H%:z",
                        "minutes" => "%Y-%m-%dT%H:%M%:z",
                        "seconds" => "%Y-%m-%dT%H:%M:%S%:z",
                        _ => "%Y-%m-%dT%H:%M:%S,%N%:z",
                    }
                    .into(),
                );
            }
            L_RFC3339 => {
                let a = v.unwrap_or_default();
                let Some(k) = argmatch(&a, &["date", "seconds", "ns"]) else {
                    common::err(ctx.stderr, prog, format!("invalid argument {} for '--rfc-3339'", common::squote(&a)));
                    let _ = writeln!(ctx.stderr, "Valid arguments are:\n  - 'date'\n  - 'seconds'\n  - 'ns'");
                    let _ = writeln!(ctx.stderr, "Try 'date --help' for more information.");
                    return 1;
                };
                fmt_count += 1;
                fmt = Some(
                    match k {
                        "date" => "%Y-%m-%d",
                        "seconds" => "%Y-%m-%d %H:%M:%S%:z",
                        _ => "%Y-%m-%d %H:%M:%S.%N%:z",
                    }
                    .into(),
                );
            }
            L_DEBUG => {}
            HELP => return common::help(ctx.stdout, USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    }
    let ops = g.operands();
    let given = date_str.is_some() as u8 + file.is_some() as u8 + reference.is_some() as u8;
    if given > 1 {
        common::usage_err(ctx.stderr, prog, "the options to specify dates for printing are mutually exclusive");
        return 1;
    }
    if set.is_some() && given > 0 {
        common::usage_err(ctx.stderr, prog, "the options to print and set the time may not be used together");
        return 1;
    }
    if ops.len() > 1 {
        common::usage_err(ctx.stderr, prog, format!("extra operand {}", common::squote(&ops[1])));
        return 1;
    }
    let zone = if utc { Zone::Utc } else { time::zone_from_env(ctx.env) };
    let now = time::now();
    if let Some(op) = ops.first() {
        if let Some(f) = op.strip_prefix('+') {
            fmt_count += 1;
            fmt = Some(f.to_string());
        } else if given > 0 || set.is_some() {
            common::err(
                ctx.stderr,
                prog,
                format!(
                    "the argument {} lacks a leading '+';\nwhen using an option to specify date(s), any non-option\nargument must be a format string beginning with '+'",
                    common::squote(op)
                ),
            );
            let _ = writeln!(ctx.stderr, "Try 'date --help' for more information.");
            return 1;
        } else {
            // MMDDhhmm[[CC]YY][.ss] — would set the clock.
            let ok = {
                let (main, ss) = match op.split_once('.') {
                    Some((a, b)) => (a, Some(b)),
                    None => (op.as_str(), None),
                };
                main.bytes().all(|b| b.is_ascii_digit())
                    && matches!(main.len(), 8 | 10 | 12)
                    && ss.is_none_or(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit()))
            };
            if ok {
                common::err(ctx.stderr, prog, "cannot set date: Operation not permitted");
            } else {
                common::err(ctx.stderr, prog, format!("invalid date {}", common::squote(op)));
            }
            return 1;
        }
    }
    if fmt_count > 1 {
        common::usage_err(ctx.stderr, prog, "multiple output formats specified");
        return 1;
    }
    if let Some(s) = set {
        if parse_datetime(&s, now, &zone).is_none() {
            common::err(ctx.stderr, prog, format!("invalid date {}", common::squote(&s)));
        } else {
            common::err(ctx.stderr, prog, "cannot set date: Operation not permitted");
        }
        return 1;
    }
    let fmt = fmt.unwrap_or_else(|| "%a %b %e %H:%M:%S %Z %Y".into());
    let mut out = BufWriter::with_capacity(ctx.out_buffer(common::BUF), &mut *ctx.stdout);
    let mut status = 0;
    let emit = |out: &mut dyn Write, t: (i64, u32)| -> std::io::Result<()> {
        let tm = time::to_tm(t.0, t.1, &zone);
        let mut s = time::strftime(&fmt, &tm);
        s.push('\n');
        out.write_all(s.as_bytes())
    };
    let res: std::io::Result<()> = (|| {
        if let Some(r) = &reference {
            let p = qcore::resolve(ctx.cwd, r);
            match std::fs::metadata(&p) {
                Ok(md) => emit(&mut out, crate::meta::mtime(&md))?,
                Err(e) => {
                    common::file_err(ctx.stderr, prog, r, &e);
                    status = 1;
                }
            }
        } else if let Some(f) = &file {
            let data = match common::read_input(&mut *ctx.stdin, ctx.cwd, f) {
                Ok(d) => d,
                Err(e) => {
                    common::file_err(ctx.stderr, prog, f, &e);
                    status = 1;
                    return Ok(());
                }
            };
            for line in common::split_records(&data, b'\n') {
                if qcore::interrupted() {
                    status = 130;
                    break;
                }
                let l = String::from_utf8_lossy(line);
                let l = l.trim_end_matches('\r');
                match parse_datetime(l, now, &zone) {
                    Some(t) => emit(&mut out, t)?,
                    None => {
                        common::err(ctx.stderr, prog, format!("invalid date {}", common::squote(l)));
                        status = 1;
                    }
                }
            }
        } else if let Some(d) = &date_str {
            match parse_datetime(d, now, &zone) {
                Some(t) => emit(&mut out, t)?,
                None => {
                    common::err(ctx.stderr, prog, format!("invalid date {}", common::squote(d)));
                    status = 1;
                }
            }
        } else {
            emit(&mut out, now)?;
        }
        out.flush()
    })();
    if let Err(e) = res {
        return common::write_failed(ctx.stderr, prog, &e);
    }
    status
}

// ---------------------------------------------------------------------------
// Free-form date parser (subset of gnulib parse_datetime)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    /// Unsigned number: value, digit count.
    Num(i64, usize),
    /// Signed number (sign seen): value, digit count.
    SNum(i64, usize),
    Word(String),
    Sign(char),
    Colon,
    Slash,
    Comma,
    Dot,
}

fn tokenize(s: &str) -> Option<Vec<Tok>> {
    let b = s.as_bytes();
    let mut v = Vec::new();
    let mut i = 0;
    let digits = |i: &mut usize| -> Option<(i64, usize)> {
        let st = *i;
        let mut n: i64 = 0;
        while *i < b.len() && b[*i].is_ascii_digit() {
            n = n.checked_mul(10)?.checked_add((b[*i] - b'0') as i64)?;
            *i += 1;
        }
        Some((n, *i - st))
    };
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c.is_ascii_digit() {
            let (n, nd) = digits(&mut i)?;
            v.push(Tok::Num(n, nd));
        } else if c == b'+' || c == b'-' {
            let mut j = i + 1;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < b.len() && b[j].is_ascii_digit() {
                i = j;
                let (n, nd) = digits(&mut i)?;
                v.push(Tok::SNum(if c == b'-' { -n } else { n }, nd));
            } else {
                v.push(Tok::Sign(c as char));
                i += 1;
            }
        } else if c.is_ascii_alphabetic() {
            let st = i;
            while i < b.len() && b[i].is_ascii_alphabetic() {
                i += 1;
            }
            // Allow a trailing period on abbreviations ("Jan.", "a.m.").
            let w = &s[st..i];
            v.push(Tok::Word(w.to_string()));
            if i < b.len() && b[i] == b'.' && (i + 1 >= b.len() || !b[i + 1].is_ascii_digit()) {
                i += 1;
            }
        } else {
            v.push(match c {
                b':' => Tok::Colon,
                b'/' => Tok::Slash,
                b',' => Tok::Comma,
                b'.' => Tok::Dot,
                b'(' => {
                    // Comments in parentheses are ignored.
                    let mut depth = 0;
                    while i < b.len() {
                        if b[i] == b'(' {
                            depth += 1;
                        } else if b[i] == b')' {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        i += 1;
                    }
                    i += 1;
                    continue;
                }
                _ => return None,
            });
            i += 1;
        }
    }
    Some(v)
}

const UNITS: [&str; 10] = ["year", "month", "fortnight", "week", "day", "hour", "minute", "min", "second", "sec"];

/// Relative unit → (slot, multiplier). Slots: 0 years, 1 months, 2 days,
/// 3 seconds.
fn unit_of(w: &str) -> Option<(usize, i64)> {
    let w = if UNITS.contains(&w) { w } else { w.strip_suffix('s')? };
    Some(match w {
        "year" => (0, 1),
        "month" => (1, 1),
        "fortnight" => (2, 14),
        "week" => (2, 7),
        "day" => (2, 1),
        "hour" => (3, 3600),
        "minute" | "min" => (3, 60),
        "second" | "sec" => (3, 1),
        _ => return None,
    })
}

fn month_of(w: &str) -> Option<u32> {
    if w.len() < 3 {
        return None;
    }
    if w == "sept" {
        return Some(9);
    }
    time::MONTHS
        .iter()
        .position(|m| {
            let m = m.to_ascii_lowercase();
            m == w || (w.len() == 3 && m.starts_with(w))
        })
        .map(|i| i as u32 + 1)
}

fn wday_of(w: &str) -> Option<u32> {
    if w.len() < 3 {
        return None;
    }
    const EXTRA: [(&str, u32); 5] = [("tues", 2), ("wednes", 3), ("thur", 4), ("thurs", 4), ("wednesday", 3)];
    if let Some((_, d)) = EXTRA.iter().find(|(n, _)| *n == w) {
        return Some(*d);
    }
    time::WDAYS
        .iter()
        .position(|d| {
            let d = d.to_ascii_lowercase();
            d == w || (w.len() == 3 && d.starts_with(w))
        })
        .map(|i| i as u32)
}

fn ordinal_of(w: &str) -> Option<i64> {
    Some(match w {
        "last" => -1,
        "this" => 0,
        "next" | "first" => 1,
        "third" => 3,
        "fourth" => 4,
        "fifth" => 5,
        "sixth" => 6,
        "seventh" => 7,
        "eighth" => 8,
        "ninth" => 9,
        "tenth" => 10,
        "eleventh" => 11,
        "twelfth" => 12,
        _ => return None,
    })
}

fn zone_word(w: &str) -> Option<i32> {
    const Z: &[(&str, i32)] = &[
        ("utc", 0),
        ("ut", 0),
        ("gmt", 0),
        ("z", 0),
        ("wet", 0),
        ("west", 3600),
        ("bst", 3600),
        ("cet", 3600),
        ("met", 3600),
        ("cest", 7200),
        ("mest", 7200),
        ("eet", 7200),
        ("eest", 10800),
        ("msk", 10800),
        ("ist", 19800),
        ("hkt", 28800),
        ("awst", 28800),
        ("jst", 32400),
        ("kst", 32400),
        ("acst", 34200),
        ("aest", 36000),
        ("aedt", 39600),
        ("nzst", 43200),
        ("nzdt", 46800),
        ("ast", -14400),
        ("adt", -10800),
        ("est", -18000),
        ("edt", -14400),
        ("cst", -21600),
        ("cdt", -18000),
        ("mst", -25200),
        ("mdt", -21600),
        ("pst", -28800),
        ("pdt", -25200),
        ("akst", -32400),
        ("akdt", -28800),
        ("hst", -36000),
    ];
    Z.iter().find(|(n, _)| *n == w).map(|(_, o)| *o)
}

#[derive(Default)]
struct St {
    date: Option<(i64, i64, i64)>,
    year_given: bool,
    time: Option<(i64, i64, i64, u32)>,
    zone: Option<i32>,
    wday: Option<(i64, u32)>,
    rel: [i64; 4],
    rels_seen: bool,
    last_rel: Option<(usize, i64)>,
}

impl St {
    fn add_rel(&mut self, slot: usize, amount: i64) -> Option<()> {
        self.rel[slot] = self.rel[slot].checked_add(amount)?;
        self.rels_seen = true;
        self.last_rel = Some((slot, amount));
        Some(())
    }
}

fn two_digit_year(y: i64, nd: usize) -> i64 {
    if nd <= 2 {
        if y < 69 { y + 2000 } else { y + 1900 }
    } else {
        y
    }
}

fn is_unit_at(t: &[Tok], i: usize) -> bool {
    matches!(t.get(i), Some(Tok::Word(w)) if unit_of(w).is_some())
}

/// Parse `+hh`, `+hhmm`, `+hh:mm` starting at token `i` (an SNum).
fn zone_offset(t: &[Tok], i: &mut usize) -> Option<i32> {
    let Some(Tok::SNum(v, nd)) = t.get(*i) else { return None };
    let (v, nd) = (*v, *nd);
    *i += 1;
    let neg = v < 0;
    let a = v.abs();
    let secs = if let (Some(Tok::Colon), Some(Tok::Num(m, _))) = (t.get(*i), t.get(*i + 1)) {
        *i += 2;
        if *m >= 60 {
            return None;
        }
        a * 3600 + m * 60
    } else if nd <= 2 {
        a * 3600
    } else if nd <= 4 {
        if a % 100 >= 60 {
            return None;
        }
        (a / 100) * 3600 + (a % 100) * 60
    } else {
        return None;
    };
    if secs > 24 * 3600 {
        return None;
    }
    Some(if neg { -(secs as i32) } else { secs as i32 })
}

fn parse_epoch(s: &str) -> Option<(i64, u32)> {
    let s = s.trim();
    let (neg, body) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let (ip, fp) = match body.find(['.', ',']) {
        Some(p) => (&body[..p], &body[p + 1..]),
        None => (body, ""),
    };
    if ip.is_empty() && fp.is_empty() {
        return None;
    }
    if !ip.bytes().all(|b| b.is_ascii_digit()) || !fp.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let secs: i64 = if ip.is_empty() { 0 } else { ip.parse().ok()? };
    let mut ns: u32 = 0;
    for (k, c) in fp.bytes().take(9).enumerate() {
        ns += (c - b'0') as u32 * 10u32.pow(8 - k as u32);
    }
    if neg {
        if ns > 0 { Some((-secs - 1, 1_000_000_000 - ns)) } else { Some((-secs, 0)) }
    } else {
        Some((secs, ns))
    }
}

/// Parse a free-form date string like GNU `date -d`: `@EPOCH`, ISO 8601,
/// `MM/DD/YYYY`, `DD Mon YYYY`, RFC 2822, times, zones, and relative items
/// (`yesterday`, `2 days ago`, `next friday`, `+1 month`). Returns
/// (seconds since epoch, nanoseconds).
pub fn parse_datetime(s: &str, now: (i64, u32), zone: &Zone) -> Option<(i64, u32)> {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix('@') {
        return parse_epoch(rest);
    }
    // Optional leading TZ="..." override.
    let mut zone_override: Option<Zone> = None;
    let mut s = s;
    if s.len() > 4 && s[..4].eq_ignore_ascii_case("tz=\"") {
        let rest = &s[4..];
        let end = rest.find('"')?;
        zone_override = Some(time::parse_tz(&rest[..end])?);
        s = rest[end + 1..].trim_start();
    }
    let zone = zone_override.as_ref().unwrap_or(zone);
    let lower = s.to_ascii_lowercase().replace("a.m.", "am").replace("p.m.", "pm");
    let t = tokenize(&lower)?;
    let mut st = St::default();
    let now_tm = time::to_tm(now.0, now.1, zone);
    let mut i = 0;
    while i < t.len() {
        match &t[i] {
            Tok::Comma | Tok::Dot => i += 1,
            Tok::Num(n, nd) => {
                let (n, nd) = (*n, *nd);
                match t.get(i + 1) {
                    Some(Tok::Colon) => {
                        if st.time.is_some() {
                            return None;
                        }
                        parse_time(&t, &mut i, &mut st)?;
                    }
                    Some(Tok::Slash) => {
                        // MM/DD[/YYYY] (or YYYY/MM/DD)
                        if st.date.is_some() {
                            return None;
                        }
                        let Some(Tok::Num(b, _)) = t.get(i + 2) else { return None };
                        i += 3;
                        if let (Some(Tok::Slash), Some(Tok::Num(c, cnd))) = (t.get(i), t.get(i + 1)) {
                            i += 2;
                            if nd >= 3 {
                                st.date = Some((n, *b, *c));
                            } else {
                                st.date = Some((two_digit_year(*c, *cnd), n, *b));
                            }
                            st.year_given = true;
                        } else {
                            st.date = Some((now_tm.year, n, *b));
                        }
                    }
                    Some(Tok::SNum(m, _))
                        if *m < 0 && matches!(t.get(i + 2), Some(Tok::SNum(d, _)) if *d < 0) && !is_unit_at(&t, i + 3) =>
                    {
                        // ISO 8601 date YYYY-MM-DD.
                        if st.date.is_some() {
                            return None;
                        }
                        let Some(Tok::SNum(d, _)) = t.get(i + 2) else { return None };
                        st.date = Some((two_digit_year(n, nd), -m, -d));
                        st.year_given = true;
                        i += 3;
                        // 'T' separator before a time.
                        if let (Some(Tok::Word(w)), Some(Tok::Num(..)), Some(Tok::Colon)) =
                            (t.get(i), t.get(i + 1), t.get(i + 2))
                        {
                            if w == "t" {
                                i += 1;
                            }
                        }
                    }
                    Some(Tok::Word(w)) if unit_of(w).is_some() => {
                        let (slot, mult) = unit_of(w)?;
                        st.add_rel(slot, n.checked_mul(mult)?)?;
                        i += 2;
                    }
                    Some(Tok::Word(w)) if w == "am" || w == "pm" => {
                        if st.time.is_some() || n > 12 || n == 0 {
                            return None;
                        }
                        let h = if w == "am" { n % 12 } else { n % 12 + 12 };
                        st.time = Some((h, 0, 0, 0));
                        i += 2;
                    }
                    Some(Tok::Word(w)) if month_of(w).is_some() => {
                        // DD Mon [YYYY]
                        if st.date.is_some() {
                            return None;
                        }
                        let m = month_of(w)? as i64;
                        i += 2;
                        let mut year = now_tm.year;
                        let mut yg = false;
                        if matches!(t.get(i), Some(Tok::Sign('-'))) {
                            i += 1;
                        }
                        match t.get(i) {
                            Some(Tok::Num(y, ynd)) if !matches!(t.get(i + 1), Some(Tok::Colon)) => {
                                year = two_digit_year(*y, *ynd);
                                yg = true;
                                i += 1;
                            }
                            Some(Tok::SNum(y, ynd)) if *y < 0 => {
                                year = two_digit_year(-*y, *ynd);
                                yg = true;
                                i += 1;
                            }
                            _ => {}
                        }
                        st.date = Some((year, m, n));
                        st.year_given = yg;
                    }
                    _ => {
                        // Bare number (gnulib rules).
                        if st.date.is_some() && !st.year_given && !st.rels_seen && (st.time.is_some() || nd > 2) {
                            let (_, m, d) = st.date?;
                            st.date = Some((two_digit_year(n, nd), m, d));
                            st.year_given = true;
                        } else if nd > 4 {
                            if st.date.is_some() {
                                return None;
                            }
                            st.date = Some((n / 10000, (n / 100) % 100, n % 100));
                            st.year_given = true;
                        } else {
                            if st.time.is_some() {
                                return None;
                            }
                            st.time = Some(if nd <= 2 { (n, 0, 0, 0) } else { (n / 100, n % 100, 0, 0) });
                        }
                        i += 1;
                    }
                }
            }
            Tok::SNum(v, _) => {
                let v = *v;
                if let Some(Tok::Word(w)) = t.get(i + 1) {
                    if let Some((slot, mult)) = unit_of(w) {
                        st.add_rel(slot, v.checked_mul(mult)?)?;
                        i += 2;
                        continue;
                    }
                }
                if st.zone.is_some() {
                    return None;
                }
                st.zone = Some(zone_offset(&t, &mut i)?);
            }
            Tok::Word(w) => {
                let w = w.as_str();
                if let Some(m) = month_of(w) {
                    // Mon DD[,] [YYYY]
                    if st.date.is_some() {
                        return None;
                    }
                    i += 1;
                    if matches!(t.get(i), Some(Tok::Sign('-'))) {
                        i += 1;
                    }
                    let Some(Tok::Num(d, _)) = t.get(i) else { return None };
                    let d = *d;
                    i += 1;
                    let mut year = now_tm.year;
                    let mut yg = false;
                    let mut j = i;
                    if matches!(t.get(j), Some(Tok::Comma) | Some(Tok::Sign('-'))) {
                        j += 1;
                    }
                    match t.get(j) {
                        Some(Tok::Num(y, ynd)) if !matches!(t.get(j + 1), Some(Tok::Colon)) && !is_unit_at(&t, j + 1) => {
                            year = two_digit_year(*y, *ynd);
                            yg = true;
                            i = j + 1;
                        }
                        Some(Tok::SNum(y, ynd)) if *y < 0 && !is_unit_at(&t, j + 1) => {
                            year = two_digit_year(-*y, *ynd);
                            yg = true;
                            i = j + 1;
                        }
                        _ => {}
                    }
                    st.date = Some((year, m as i64, d));
                    st.year_given = yg;
                } else if let Some(wd) = wday_of(w) {
                    if st.wday.is_some() {
                        return None;
                    }
                    st.wday = Some((0, wd));
                    i += 1;
                } else if let Some(ord) = ordinal_of(w) {
                    match t.get(i + 1) {
                        Some(Tok::Word(u)) if unit_of(u).is_some() => {
                            let (slot, mult) = unit_of(u)?;
                            st.add_rel(slot, ord * mult)?;
                        }
                        Some(Tok::Word(u)) if wday_of(u).is_some() => {
                            if st.wday.is_some() {
                                return None;
                            }
                            st.wday = Some((ord, wday_of(u)?));
                        }
                        _ => return None,
                    }
                    i += 2;
                } else if let Some((slot, mult)) = unit_of(w) {
                    st.add_rel(slot, mult)?;
                    i += 1;
                } else if w == "ago" {
                    let (slot, amount) = st.last_rel.take()?;
                    st.rel[slot] = st.rel[slot].checked_sub(amount.checked_mul(2)?)?;
                    i += 1;
                } else if w == "now" || w == "today" {
                    st.rels_seen = true;
                    i += 1;
                } else if w == "yesterday" {
                    st.add_rel(2, -1)?;
                    i += 1;
                } else if w == "tomorrow" {
                    st.add_rel(2, 1)?;
                    i += 1;
                } else if w == "t" && matches!(t.get(i + 1), Some(Tok::Num(..))) && matches!(t.get(i + 2), Some(Tok::Colon)) {
                    i += 1;
                } else if let Some(off) = zone_word(w) {
                    if st.zone.is_some() {
                        return None;
                    }
                    i += 1;
                    let mut off = off;
                    if matches!(t.get(i), Some(Tok::Word(x)) if x == "dst") {
                        off += 3600;
                        i += 1;
                    }
                    // "UTC+3", "GMT-05:00"
                    if matches!(t.get(i), Some(Tok::SNum(..))) && !is_unit_at(&t, i + 1) {
                        off += zone_offset(&t, &mut i)?;
                    }
                    st.zone = Some(off);
                } else {
                    return None;
                }
            }
            Tok::Sign(_) | Tok::Colon | Tok::Slash => return None,
        }
    }
    finish(&st, now, &now_tm, zone)
}

fn parse_time(t: &[Tok], i: &mut usize, st: &mut St) -> Option<()> {
    let Some(Tok::Num(h, _)) = t.get(*i) else { return None };
    let Some(Tok::Num(m, _)) = t.get(*i + 2) else { return None };
    let (mut h, m) = (*h, *m);
    *i += 3;
    let mut s = 0;
    let mut ns = 0u32;
    if let (Some(Tok::Colon), Some(Tok::Num(sv, _))) = (t.get(*i), t.get(*i + 1)) {
        s = *sv;
        *i += 2;
        if let (Some(Tok::Dot | Tok::Comma), Some(Tok::Num(f, fnd))) = (t.get(*i), t.get(*i + 1)) {
            // Fraction: scale to nanoseconds.
            let (mut f, mut fnd) = (*f, *fnd);
            while fnd > 9 {
                f /= 10;
                fnd -= 1;
            }
            ns = (f * 10i64.pow((9 - fnd) as u32)) as u32;
            *i += 2;
        }
    }
    if let Some(Tok::Word(w)) = t.get(*i) {
        if w == "am" || w == "pm" {
            if h == 0 || h > 12 {
                return None;
            }
            h = if w == "am" { h % 12 } else { h % 12 + 12 };
            *i += 1;
        }
    }
    if h > 23 || m > 59 || s > 60 {
        return None;
    }
    st.time = Some((h, m, s.min(59), ns));
    // Directly attached numeric zone (ISO "...:05+02:00", RFC 2822 "+0000").
    if let Some(Tok::SNum(..)) = t.get(*i) {
        if !is_unit_at(t, *i + 1) {
            if st.zone.is_some() {
                return None;
            }
            st.zone = Some(zone_offset(t, i)?);
        }
    }
    Some(())
}

fn finish(st: &St, now: (i64, u32), now_tm: &time::Tm, zone: &Zone) -> Option<(i64, u32)> {
    let has_abs = st.date.is_some() || st.time.is_some() || st.wday.is_some() || st.zone.is_some();
    if !has_abs && st.rels_seen && st.rel[0] == 0 && st.rel[1] == 0 && st.rel[2] == 0 {
        let secs = now.0.checked_add(st.rel[3])?;
        return Some((secs, now.1));
    }
    let (y, mo, mut d) = st.date.unwrap_or((now_tm.year, now_tm.mon as i64, now_tm.mday as i64));
    if !(-1_000_000..=1_000_000).contains(&y)
        || !(1..=12).contains(&mo)
        || d < 1
        || d > time::days_in_month(y, mo as u32) as i64
    {
        return None;
    }
    if let Some((h, m, s, _)) = st.time {
        if !(0..=23).contains(&h) || !(0..=59).contains(&m) || !(0..=60).contains(&s) {
            return None;
        }
    }
    let use_now_time = st.time.is_none() && st.rels_seen && st.date.is_none() && st.wday.is_none();
    let (h, mi, s, ns) = match st.time {
        Some(t) => t,
        None if use_now_time => (now_tm.hour as i64, now_tm.min as i64, now_tm.sec as i64, now.1),
        None => (0, 0, 0, 0),
    };
    if let (Some((ord, wd)), None) = (st.wday, st.date) {
        let cur = (time::days_from_civil(y, mo as u32, d as u32) + 4).rem_euclid(7);
        let wd = wd as i64;
        d += (wd - cur + 7) % 7 + 7 * (ord - (ord > 0 && cur != wd) as i64);
    }
    let y = y.checked_add(st.rel[0])?;
    let mo = mo.checked_add(st.rel[1])?;
    let d = d.checked_add(st.rel[2])?;
    if !(-1_000_000..=1_000_000).contains(&y) || mo.abs() > 12_000_000 || d.abs() > 400_000_000 {
        return None;
    }
    let base = match st.zone {
        Some(off) => time::local_to_epoch(y, mo, d, h, mi, s, &Zone::Utc) - off as i64,
        None => time::local_to_epoch(y, mo, d, h, mi, s, zone),
    };
    Some((base.checked_add(st.rel[3])?, ns))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{TempDir, run, run_full, run_in};
    use crate::time::days_from_civil;

    fn ymd(y: i64, m: u32, d: u32, h: i64, mi: i64, s: i64) -> i64 {
        days_from_civil(y, m, d) * 86400 + h * 3600 + mi * 60 + s
    }

    // Fixed "now": Wednesday 2024-03-13 15:30:45.5 UTC.
    fn now() -> (i64, u32) {
        (ymd(2024, 3, 13, 15, 30, 45), 500_000_000)
    }

    fn p(s: &str) -> Option<i64> {
        parse_datetime(s, now(), &Zone::Utc).map(|x| x.0)
    }

    #[test]
    fn epoch_and_now() {
        assert_eq!(parse_datetime("@1700000000", now(), &Zone::Utc), Some((1_700_000_000, 0)));
        assert_eq!(parse_datetime("@1.5", now(), &Zone::Utc), Some((1, 500_000_000)));
        assert_eq!(parse_datetime("@-1.5", now(), &Zone::Utc), Some((-2, 500_000_000)));
        assert_eq!(parse_datetime("now", now(), &Zone::Utc), Some(now()));
        assert_eq!(p("today"), Some(now().0));
        assert_eq!(p("yesterday"), Some(now().0 - 86400));
        assert_eq!(p("tomorrow"), Some(now().0 + 86400));
        assert_eq!(p(""), Some(ymd(2024, 3, 13, 0, 0, 0)));
        assert_eq!(p("@x"), None);
    }

    #[test]
    fn relative() {
        let n = now().0;
        assert_eq!(p("1 day ago"), Some(n - 86400));
        assert_eq!(p("3 days"), Some(n + 3 * 86400));
        assert_eq!(p("-2 hours"), Some(n - 7200));
        assert_eq!(p("+1 week"), Some(n + 7 * 86400));
        assert_eq!(p("2 hours ago"), Some(n - 7200));
        // gnulib: "ago" negates only the immediately preceding item.
        assert_eq!(p("2 hours 30 minutes ago"), Some(n + 7200 - 1800));
        assert_eq!(p("next week"), Some(n + 7 * 86400));
        assert_eq!(p("last month"), Some(ymd(2024, 2, 13, 15, 30, 45)));
        assert_eq!(p("1 year"), Some(ymd(2025, 3, 13, 15, 30, 45)));
        assert_eq!(p("fortnight ago"), Some(n - 14 * 86400));
        assert_eq!(p("10 secs"), Some(n + 10));
        assert_eq!(p("5 min ago"), Some(n - 300));
        assert_eq!(p("2024-01-31 +1 month"), Some(ymd(2024, 3, 2, 0, 0, 0)));
        assert_eq!(p("tomorrow 10:00"), Some(ymd(2024, 3, 14, 10, 0, 0)));
    }

    #[test]
    fn weekdays() {
        // now is a Wednesday
        assert_eq!(p("friday"), Some(ymd(2024, 3, 15, 0, 0, 0)));
        assert_eq!(p("next friday"), Some(ymd(2024, 3, 15, 0, 0, 0)));
        assert_eq!(p("wednesday"), Some(ymd(2024, 3, 13, 0, 0, 0)));
        assert_eq!(p("next wednesday"), Some(ymd(2024, 3, 20, 0, 0, 0)));
        assert_eq!(p("last monday"), Some(ymd(2024, 3, 11, 0, 0, 0)));
        assert_eq!(p("thurs"), Some(ymd(2024, 3, 14, 0, 0, 0)));
    }

    #[test]
    fn absolute() {
        assert_eq!(p("2024-01-02"), Some(ymd(2024, 1, 2, 0, 0, 0)));
        assert_eq!(p("2024-01-02 03:04"), Some(ymd(2024, 1, 2, 3, 4, 0)));
        assert_eq!(p("2024-01-02 03:04:05"), Some(ymd(2024, 1, 2, 3, 4, 5)));
        assert_eq!(parse_datetime("2024-01-02 03:04:05.25", now(), &Zone::Utc), Some((ymd(2024, 1, 2, 3, 4, 5), 250_000_000)));
        assert_eq!(p("2024-01-02T03:04:05Z"), Some(ymd(2024, 1, 2, 3, 4, 5)));
        assert_eq!(p("2024-01-02T03:04:05+02:00"), Some(ymd(2024, 1, 2, 1, 4, 5)));
        assert_eq!(p("2024-01-02T03:04:05-0130"), Some(ymd(2024, 1, 2, 4, 34, 5)));
        assert_eq!(
            parse_datetime("2024-01-02T03:04:05.123456789Z", now(), &Zone::Utc),
            Some((ymd(2024, 1, 2, 3, 4, 5), 123_456_789))
        );
        assert_eq!(p("10:20"), Some(ymd(2024, 3, 13, 10, 20, 0)));
        assert_eq!(p("10:20:30"), Some(ymd(2024, 3, 13, 10, 20, 30)));
        assert_eq!(p("3pm"), Some(ymd(2024, 3, 13, 15, 0, 0)));
        assert_eq!(p("12:30 am"), Some(ymd(2024, 3, 13, 0, 30, 0)));
        assert_eq!(p("12/25/2023"), Some(ymd(2023, 12, 25, 0, 0, 0)));
        assert_eq!(p("12/25"), Some(ymd(2024, 12, 25, 0, 0, 0)));
        assert_eq!(p("25 Dec 2023"), Some(ymd(2023, 12, 25, 0, 0, 0)));
        assert_eq!(p("Dec 25, 2023"), Some(ymd(2023, 12, 25, 0, 0, 0)));
        assert_eq!(p("Dec 25 2023 10:00:00"), Some(ymd(2023, 12, 25, 10, 0, 0)));
        assert_eq!(p("Tue, 14 Nov 2023 22:13:20 +0000"), Some(1_700_000_000));
        assert_eq!(p("Tue, 14 Nov 2023 23:13:20 +0100"), Some(1_700_000_000));
        assert_eq!(p("Tue Nov 14 22:13:20 UTC 2023"), Some(1_700_000_000));
        assert_eq!(p("Tue Nov 14 17:13:20 EST 2023"), Some(1_700_000_000));
        assert_eq!(p("2023-11-14 22:13:20 UTC"), Some(1_700_000_000));
        assert_eq!(p("20231114"), Some(ymd(2023, 11, 14, 0, 0, 0)));
        assert_eq!(p("2023-11-14 2213"), Some(ymd(2023, 11, 14, 22, 13, 0)));
        assert_eq!(p("TZ=\"UTC0\" 2024-01-01 00:00"), Some(ymd(2024, 1, 1, 0, 0, 0)));
        assert_eq!(p("2024-02-30"), None);
        assert_eq!(p("xyz"), None);
        assert_eq!(p("25:00"), None);
        assert_eq!(p("2024-13-01"), None);
    }

    #[test]
    fn with_local_zone() {
        let z = time::parse_tz("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        let t = parse_datetime("2024-07-01 14:00", now(), &z).unwrap().0;
        assert_eq!(t, ymd(2024, 7, 1, 12, 0, 0));
        let t = parse_datetime("2024-01-15 13:00", now(), &z).unwrap().0;
        assert_eq!(t, ymd(2024, 1, 15, 12, 0, 0));
        // Explicit zone overrides TZ.
        let t = parse_datetime("2024-01-15 13:00 UTC", now(), &z).unwrap().0;
        assert_eq!(t, ymd(2024, 1, 15, 13, 0, 0));
    }

    #[test]
    fn applet_formats() {
        assert_eq!(run(date, &["date", "-u", "-d", "@1700000000", "+%F %T"], b"").1, "2023-11-14 22:13:20\n");
        assert_eq!(run(date, &["date", "-d", "@1700000000"], b"").1, "Tue Nov 14 22:13:20 UTC 2023\n");
        assert_eq!(run(date, &["date", "-d", "@1700000000", "-I"], b"").1, "2023-11-14\n");
        assert_eq!(run(date, &["date", "-d", "@1700000000", "-Iseconds"], b"").1, "2023-11-14T22:13:20+00:00\n");
        assert_eq!(run(date, &["date", "-d", "@1700000000", "--iso-8601=minutes"], b"").1, "2023-11-14T22:13+00:00\n");
        assert_eq!(run(date, &["date", "-d", "@1700000000", "--iso=h"], b"").1, "2023-11-14T22+00:00\n");
        assert_eq!(
            run(date, &["date", "-d", "@1700000000.5", "--iso-8601=ns"], b"").1,
            "2023-11-14T22:13:20,500000000+00:00\n"
        );
        assert_eq!(run(date, &["date", "-d", "@1700000000", "-R"], b"").1, "Tue, 14 Nov 2023 22:13:20 +0000\n");
        assert_eq!(run(date, &["date", "-d", "@1700000000", "--rfc-3339=seconds"], b"").1, "2023-11-14 22:13:20+00:00\n");
        assert_eq!(run(date, &["date", "-d", "@1700000000", "--rfc-3339=ns"], b"").1, "2023-11-14 22:13:20.000000000+00:00\n");
        assert_eq!(run(date, &["date", "-d", "@1700000000", "--rfc-3339=date"], b"").1, "2023-11-14\n");
        assert_eq!(run(date, &["date", "--date=@0", "+%s %Y"], b"").1, "0 1970\n");
        // Default output (now) is non-empty and ends in the year.
        let (c, o, _) = run(date, &["date"], b"");
        assert_eq!(c, 0);
        assert!(o.trim_end().ends_with(|c: char| c.is_ascii_digit()));
    }

    #[test]
    fn applet_tz_env() {
        let host = qcore::NullHost;
        let r = run_full(
            date,
            &["date", "-d", "@1719835200", "+%H:%M %Z %z"],
            b"",
            &std::env::temp_dir(),
            &[("TZ", "CET-1CEST,M3.5.0,M10.5.0/3")],
            &host,
        );
        assert_eq!(r.out(), "14:00 CEST +0200\n");
        let r = run_full(
            date,
            &["date", "-u", "-d", "@1719835200", "+%H:%M %Z"],
            b"",
            &std::env::temp_dir(),
            &[("TZ", "CET-1CEST,M3.5.0,M10.5.0/3")],
            &host,
        );
        assert_eq!(r.out(), "12:00 UTC\n");
    }

    #[test]
    fn applet_errors() {
        let (c, _, e) = run(date, &["date", "-d", "garbage"], b"");
        assert_eq!(c, 1);
        assert_eq!(e, "date: invalid date 'garbage'\n");
        let (c, _, e) = run(date, &["date", "-s", "2024-01-01"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("cannot set date: Operation not permitted"));
        let (c, _, e) = run(date, &["date", "010203042024"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("cannot set date"));
        let (c, _, e) = run(date, &["date", "-Ibogus"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("invalid argument 'bogus'"));
        let (c, _, e) = run(date, &["date", "-d", "now", "-r", "x"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("mutually exclusive"));
        let (c, _, _) = run(date, &["date", "+%Y", "+%m"], b"");
        assert_eq!(c, 1);
        let (c, o, _) = run(date, &["date", "--help"], b"");
        assert_eq!(c, 0);
        assert!(o.starts_with("Usage: date"));
    }

    #[test]
    fn applet_file_and_reference() {
        let t = TempDir::new("date");
        t.write("dates", b"@0\n2023-11-14 22:13:20\nbad\n");
        let r = run_in(date, &["date", "-f", "dates", "+%s"], b"", t.path());
        assert_eq!(r.code, 1);
        assert_eq!(r.out(), "0\n1700000000\n");
        assert!(r.err.contains("invalid date 'bad'"));
        let r = run_in(date, &["date", "-f", "-", "+%F"], b"@86400\n", t.path());
        assert_eq!(r.out(), "1970-01-02\n");
        let f = t.write("ref", b"x");
        let fh = std::fs::OpenOptions::new().write(true).open(&f).unwrap();
        fh.set_modified(crate::meta::unix_systime(1_600_000_000, 0)).unwrap();
        drop(fh);
        let r = run_in(date, &["date", "-r", "ref", "+%s"], b"", t.path());
        assert_eq!(r.out(), "1600000000\n");
        let r = run_in(date, &["date", "-r", "missing"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("No such file"));
    }
}
