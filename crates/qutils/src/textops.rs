//! Text-processing applets: uniq cut paste join comm tr shuf column tsort
//! numfmt split csplit.

use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::Path;

use crate::common::{
    self, BUF, Getopt, HELP, HasArg, LineReader, LongOpt, VERSION_OPT, chomp, err, lo, squote, usage_err,
    write_failed,
};
use qcore::Ctx;

pub const APPLETS: &[(&str, crate::common::Applet)] = &[
    ("uniq", uniq),
    ("cut", cut),
    ("paste", paste),
    ("join", join),
    ("comm", comm),
    ("tr", tr),
    ("shuf", shuf),
    ("column", column),
    ("tsort", tsort),
    ("numfmt", numfmt),
    ("split", split),
    ("csplit", csplit),
];

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Where an applet's main output goes.
enum OutSel {
    Stdout,
    Stderr,
    Null,
    File(File),
    Clipboard(qcore::clipboard::Writer),
}

fn sel_output(cwd: &Path, name: Option<&str>) -> io::Result<OutSel> {
    let Some(n) = name else { return Ok(OutSel::Stdout) };
    Ok(match common::special_output(n) {
        Some(qcore::Dev::Stdout) | Some(qcore::Dev::Tty) => OutSel::Stdout,
        Some(qcore::Dev::Stderr) => OutSel::Stderr,
        Some(qcore::Dev::Clipboard) => OutSel::Clipboard(qcore::clipboard::Writer::default()),
        Some(_) => OutSel::Null,
        None => OutSel::File(common::create_output(cwd, n, false)?),
    })
}

/// Failure inside an applet body.
enum Fail {
    /// Write error on the main output.
    W(io::Error),
    /// Exit with this status (message already printed).
    Code(i32),
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Fail {
        Fail::W(e)
    }
}

fn finish(r: Result<(), Fail>, stderr: &mut dyn Write, prog: &str, ok: i32) -> i32 {
    match r {
        Ok(()) => ok,
        Err(Fail::Code(c)) => c,
        Err(Fail::W(e)) => write_failed(stderr, prog, &e),
    }
}

macro_rules! getopt_loop {
    ($g:ident, $ctx:ident, $prog:expr, $code:expr, |$c:ident, $v:ident| $body:block) => {
        while let Some(r) = $g.next() {
            let ($c, $v) = match r {
                Ok(x) => x,
                Err(e) => {
                    usage_err($ctx.stderr, $prog, e);
                    return $code;
                }
            };
            #[allow(unused_variables)]
            let $v: String = $v.unwrap_or_default();
            $body
        }
    };
}

#[inline]
fn is_blank(c: u8) -> bool {
    c == b' ' || c == b'\t'
}

/// Interpret backslash escapes used by paste -d / tr / --output-delimiter.
fn unescape_list(s: &str) -> Vec<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            let c = b[i + 1];
            i += 2;
            out.push(match c {
                b'n' => vec![b'\n'],
                b't' => vec![b'\t'],
                b'\\' => vec![b'\\'],
                b'0' => vec![],
                b'b' => vec![8],
                b'f' => vec![12],
                b'r' => vec![b'\r'],
                b'v' => vec![11],
                other => vec![other],
            });
        } else {
            out.push(vec![b[i]]);
            i += 1;
        }
    }
    out
}

fn parse_usize(s: &str) -> Option<usize> {
    let t = s.trim();
    let t = t.strip_prefix('+').unwrap_or(t);
    t.parse::<usize>().ok().or_else(|| if !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit()) { Some(usize::MAX) } else { None })
}

// ---------------------------------------------------------------------------
// uniq
// ---------------------------------------------------------------------------

const UNIQ_USAGE: &str = "\
Usage: uniq [OPTION]... [INPUT [OUTPUT]]
Filter adjacent matching lines from INPUT (or standard input),
writing to OUTPUT (or standard output).

  -c, --count           prefix lines by the number of occurrences
  -d, --repeated        only print duplicate lines, one for each group
  -D                    print all duplicate lines
      --all-repeated[=METHOD]  like -D, but allow separating groups
                                 with an empty line; METHOD={none(default),prepend,separate}
  -f, --skip-fields=N   avoid comparing the first N fields
      --group[=METHOD]  show all items, separating groups with an empty line;
                          METHOD={separate(default),prepend,append,both}
  -i, --ignore-case     ignore differences in case when comparing
  -s, --skip-chars=N    avoid comparing the first N characters
  -u, --unique          only print unique lines
  -z, --zero-terminated  line delimiter is NUL, not newline
  -w, --check-chars=N   compare no more than N characters in lines
";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sep {
    None,
    Prepend,
    Separate,
    Append,
    Both,
}

struct UniqCfg {
    count: bool,
    dup: bool,
    uniq: bool,
    all_rep: Option<Sep>,
    group: Option<Sep>,
    icase: bool,
    skipf: usize,
    skipc: usize,
    checkw: Option<usize>,
    delim: u8,
}

impl UniqCfg {
    fn key<'a>(&self, l: &'a [u8]) -> &'a [u8] {
        let mut i = 0;
        for _ in 0..self.skipf {
            while i < l.len() && is_blank(l[i]) {
                i += 1;
            }
            while i < l.len() && !is_blank(l[i]) {
                i += 1;
            }
            if i >= l.len() {
                break;
            }
        }
        i = i.saturating_add(self.skipc).min(l.len());
        let k = &l[i..];
        match self.checkw {
            Some(w) => &k[..w.min(k.len())],
            None => k,
        }
    }
    fn same(&self, a: &[u8], b: &[u8]) -> bool {
        let (x, y) = (self.key(a), self.key(b));
        if self.icase { x.eq_ignore_ascii_case(y) } else { x == y }
    }
}

pub fn uniq(args: &[String], ctx: &mut Ctx) -> i32 {
    const L_ALL: char = '\u{E200}';
    const L_GROUP: char = '\u{E201}';
    const LONG: &[LongOpt] = &[
        lo("count", HasArg::No, 'c'),
        lo("repeated", HasArg::No, 'd'),
        lo("all-repeated", HasArg::Opt, L_ALL),
        lo("unique", HasArg::No, 'u'),
        lo("ignore-case", HasArg::No, 'i'),
        lo("skip-fields", HasArg::Req, 'f'),
        lo("skip-chars", HasArg::Req, 's'),
        lo("check-chars", HasArg::Req, 'w'),
        lo("zero-terminated", HasArg::No, 'z'),
        lo("group", HasArg::Opt, L_GROUP),
    ];
    let prog = "uniq";
    let mut cfg = UniqCfg {
        count: false,
        dup: false,
        uniq: false,
        all_rep: None,
        group: None,
        icase: false,
        skipf: 0,
        skipc: 0,
        checkw: None,
        delim: b'\n',
    };
    let mut g = Getopt::new(args, "cdDuif:s:w:z", LONG);
    getopt_loop!(g, ctx, prog, 1, |c, v| {
        match c {
            'c' => cfg.count = true,
            'd' => cfg.dup = true,
            'D' => cfg.all_rep = Some(Sep::None),
            L_ALL => {
                cfg.all_rep = Some(match v.as_str() {
                    "" | "none" => Sep::None,
                    "prepend" => Sep::Prepend,
                    "separate" => Sep::Separate,
                    _ => {
                        usage_err(ctx.stderr, prog, format!("invalid argument {} for '--all-repeated'", squote(&v)));
                        return 1;
                    }
                })
            }
            L_GROUP => {
                cfg.group = Some(match v.as_str() {
                    "" | "separate" => Sep::Separate,
                    "prepend" => Sep::Prepend,
                    "append" => Sep::Append,
                    "both" => Sep::Both,
                    _ => {
                        usage_err(ctx.stderr, prog, format!("invalid argument {} for '--group'", squote(&v)));
                        return 1;
                    }
                })
            }
            'u' => cfg.uniq = true,
            'i' => cfg.icase = true,
            'f' | 's' | 'w' => {
                let Some(n) = parse_usize(&v) else {
                    let what = match c {
                        'f' => "number of fields to skip",
                        's' => "number of bytes to skip",
                        _ => "number of bytes to compare",
                    };
                    err(ctx.stderr, prog, format!("{}: invalid {what}", v));
                    return 1;
                };
                match c {
                    'f' => cfg.skipf = n,
                    's' => cfg.skipc = n,
                    _ => cfg.checkw = Some(n),
                }
            }
            'z' => cfg.delim = 0,
            HELP => return common::help(ctx.stdout, UNIQ_USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    });
    let ops = g.operands();
    if ops.len() > 2 {
        usage_err(ctx.stderr, prog, format!("extra operand {}", squote(&ops[2])));
        return 1;
    }
    if cfg.group.is_some() && (cfg.count || cfg.dup || cfg.uniq || cfg.all_rep.is_some()) {
        usage_err(ctx.stderr, prog, "--group is mutually exclusive with -c/-d/-D/-u");
        return 1;
    }
    if cfg.count && cfg.all_rep.is_some() {
        usage_err(ctx.stderr, prog, "printing all duplicated lines and repeat counts is meaningless");
        return 1;
    }
    let inname = ops.first().map(|s| s.as_str()).unwrap_or("-");
    let tty_size = ctx.out_buffer(BUF);
    let input = match common::open_input(&mut *ctx.stdin, ctx.cwd, inname) {
        Ok(i) => i,
        Err(e) => {
            common::file_err(ctx.stderr, prog, inname, &e);
            return 1;
        }
    };
    let mut sel = match sel_output(ctx.cwd, ops.get(1).map(|s| s.as_str())) {
        Ok(s) => s,
        Err(e) => {
            common::file_err(ctx.stderr, prog, &ops[1], &e);
            return 1;
        }
    };
    let mut ebuf = Vec::new();
    let mut sink = io::sink();
    let size = if matches!(sel, OutSel::Stdout) { tty_size } else { BUF };
    let w: &mut dyn Write = match &mut sel {
        OutSel::Stdout => &mut *ctx.stdout,
        OutSel::Stderr => &mut ebuf,
        OutSel::Null => &mut sink,
        OutSel::File(f) => f,
        OutSel::Clipboard(w) => w,
    };
    let mut out = BufWriter::with_capacity(size, w);
    let r = uniq_run(&cfg, input, &mut out, ctx.stderr, inname);
    let r = r.and_then(|_| out.flush().map_err(Fail::W));
    drop(out);
    let _ = ctx.stderr.write_all(&ebuf);
    finish(r, ctx.stderr, prog, 0)
}

fn uniq_run(cfg: &UniqCfg, input: impl Read, out: &mut dyn Write, stderr: &mut dyn Write, name: &str) -> Result<(), Fail> {
    let d = cfg.delim;
    let mut lr = LineReader::with_delim(input, d);
    let mut prev: Vec<u8> = Vec::new();
    let mut have = false;
    let mut count: u64 = 0;
    let mut groups_printed = false;
    // Without options a line is out when it comes, not when the next one does.
    let at_once = !cfg.dup && !cfg.uniq && !cfg.count && cfg.all_rep.is_none() && cfg.group.is_none();
    let emit = |out: &mut dyn Write, line: &[u8], count: u64| -> io::Result<()> {
        if at_once || cfg.all_rep.is_some() || cfg.group.is_some() {
            return Ok(());
        }
        let show = match (cfg.dup, cfg.uniq) {
            (false, false) => true,
            (true, false) => count > 1,
            (false, true) => count == 1,
            (true, true) => false,
        };
        if show {
            if cfg.count {
                write!(out, "{count:7} ")?;
            }
            out.write_all(line)?;
            out.write_all(&[d])?;
        }
        Ok(())
    };
    let mut n = 0u64;
    loop {
        let line = match lr.next_line() {
            Ok(Some(l)) => chomp(l, d),
            Ok(None) => break,
            Err(e) => {
                common::file_err(stderr, "uniq", name, &e);
                return Err(Fail::Code(1));
            }
        };
        n += 1;
        if n & 0xFFFF == 0 && qcore::interrupted() {
            return Err(Fail::Code(130));
        }
        if have && cfg.same(&prev, line) {
            count += 1;
            if let Some(sep) = cfg.all_rep {
                if count == 2 {
                    if sep == Sep::Prepend || (sep == Sep::Separate && groups_printed) {
                        out.write_all(&[d])?;
                    }
                    groups_printed = true;
                    out.write_all(&prev)?;
                    out.write_all(&[d])?;
                }
                out.write_all(line)?;
                out.write_all(&[d])?;
            }
            if cfg.group.is_some() {
                out.write_all(line)?;
                out.write_all(&[d])?;
            }
        } else {
            if have {
                emit(out, &prev, count)?;
            }
            if let Some(sep) = cfg.group {
                if have && matches!(sep, Sep::Append | Sep::Both | Sep::Separate) {
                    out.write_all(&[d])?;
                }
                if matches!(sep, Sep::Prepend | Sep::Both) || (sep == Sep::Prepend && !have) {
                    out.write_all(&[d])?;
                }
                out.write_all(line)?;
                out.write_all(&[d])?;
            }
            if at_once {
                out.write_all(line)?;
                out.write_all(&[d])?;
            }
            prev.clear();
            prev.extend_from_slice(line);
            have = true;
            count = 1;
        }
    }
    if have {
        emit(out, &prev, count)?;
        if let Some(Sep::Append | Sep::Both) = cfg.group {
            out.write_all(&[d])?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// cut
// ---------------------------------------------------------------------------

const CUT_USAGE: &str = "\
Usage: cut OPTION... [FILE]...
Print selected parts of lines from each FILE to standard output.

  -b, --bytes=LIST        select only these bytes
  -c, --characters=LIST   select only these characters
  -d, --delimiter=DELIM   use DELIM instead of TAB for field delimiter
  -f, --fields=LIST       select only these fields;  also print any line
                            that contains no delimiter character, unless
                            the -s option is specified
  -n                      (ignored)
      --complement        complement the set of selected bytes, characters
                            or fields
  -s, --only-delimited    do not print lines not containing delimiters
      --output-delimiter=STRING  use STRING as the output delimiter
                            the default is to use the input delimiter
  -z, --zero-terminated   line delimiter is NUL, not newline
";

/// Parse a cut-style LIST into sorted, merged, 1-based inclusive ranges.
fn parse_ranges(s: &str, fields: bool) -> Result<Vec<(usize, usize)>, String> {
    let mut v: Vec<(usize, usize)> = Vec::new();
    let invalid = || {
        if fields {
            format!("invalid field value {}", squote(s))
        } else {
            "invalid byte or character range".to_string()
        }
    };
    for item in s.split([',', ' ', '\t']) {
        if item.is_empty() {
            return Err(invalid());
        }
        let num = |t: &str| -> Result<usize, String> {
            if !t.bytes().all(|c| c.is_ascii_digit()) {
                return Err(invalid());
            }
            let n = t.parse::<usize>().unwrap_or(usize::MAX);
            if n == 0 {
                return Err("fields and positions are numbered from 1".into());
            }
            Ok(n)
        };
        if let Some(p) = item.find('-') {
            let (a, b) = (&item[..p], &item[p + 1..]);
            if a.is_empty() && b.is_empty() {
                return Err("invalid range with no endpoint: -".into());
            }
            let lo = if a.is_empty() { 1 } else { num(a)? };
            let hi = if b.is_empty() { usize::MAX } else { num(b)? };
            if hi < lo {
                return Err("invalid decreasing range".into());
            }
            v.push((lo, hi));
        } else {
            let n = num(item)?;
            v.push((n, n));
        }
    }
    v.sort_unstable();
    let mut m: Vec<(usize, usize)> = Vec::with_capacity(v.len());
    for (lo, hi) in v {
        if let Some(last) = m.last_mut() {
            if lo <= last.1.saturating_add(1) {
                last.1 = last.1.max(hi);
                continue;
            }
        }
        m.push((lo, hi));
    }
    Ok(m)
}

fn complement_ranges(r: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut next = 1usize;
    for &(lo, hi) in r {
        if lo > next {
            out.push((next, lo - 1));
        }
        if hi == usize::MAX {
            return out;
        }
        next = hi + 1;
    }
    out.push((next, usize::MAX));
    out
}

pub fn cut(args: &[String], ctx: &mut Ctx) -> i32 {
    const L_COMPL: char = '\u{E210}';
    const L_ODELIM: char = '\u{E211}';
    const LONG: &[LongOpt] = &[
        lo("bytes", HasArg::Req, 'b'),
        lo("characters", HasArg::Req, 'c'),
        lo("delimiter", HasArg::Req, 'd'),
        lo("fields", HasArg::Req, 'f'),
        lo("complement", HasArg::No, L_COMPL),
        lo("only-delimited", HasArg::No, 's'),
        lo("output-delimiter", HasArg::Req, L_ODELIM),
        lo("zero-terminated", HasArg::No, 'z'),
    ];
    let prog = "cut";
    let mut list: Option<(char, String)> = None;
    let mut delim: Option<Vec<u8>> = None;
    let mut odelim: Option<Vec<u8>> = None;
    let mut only_delim = false;
    let mut compl = false;
    let mut eol = b'\n';
    let mut g = Getopt::new(args, "b:c:d:f:nsz", LONG);
    getopt_loop!(g, ctx, prog, 1, |c, v| {
        match c {
            'b' | 'c' | 'f' => {
                if list.is_some() {
                    usage_err(ctx.stderr, prog, "only one list may be specified");
                    return 1;
                }
                list = Some((c, v));
            }
            'd' => {
                // One character, which may take several bytes in UTF-8.
                if v.chars().count() > 1 {
                    usage_err(ctx.stderr, prog, "the delimiter must be a single character");
                    return 1;
                }
                delim = Some(if v.is_empty() { vec![0] } else { v.into_bytes() });
            }
            's' => only_delim = true,
            'z' => eol = 0,
            'n' => {}
            L_COMPL => compl = true,
            L_ODELIM => odelim = Some(v.into_bytes()),
            HELP => return common::help(ctx.stdout, CUT_USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    });
    let Some((mode, spec)) = list else {
        usage_err(ctx.stderr, prog, "you must specify a list of bytes, characters, or fields");
        return 1;
    };
    let fields = mode == 'f';
    // -c counts characters (POSIX; GNU coreutils counts bytes, which cuts
    // UTF-8 characters apart).
    let chars = mode == 'c';
    if !fields && delim.is_some() {
        usage_err(ctx.stderr, prog, "an input delimiter may be specified only when operating on fields");
        return 1;
    }
    if !fields && only_delim {
        usage_err(ctx.stderr, prog, "suppressing non-delimited lines makes sense\n\tonly when operating on fields");
        return 1;
    }
    let mut ranges = match parse_ranges(&spec, fields) {
        Ok(r) => r,
        Err(e) => {
            usage_err(ctx.stderr, prog, e);
            return 1;
        }
    };
    if compl {
        ranges = complement_ranges(&ranges);
    }
    let delim = delim.unwrap_or_else(|| vec![b'\t']);
    let odelim_v = odelim.clone().unwrap_or_else(|| delim.clone());
    let find = |hay: &[u8]| -> Option<usize> {
        if delim.len() == 1 {
            return common::memchr(delim[0], hay);
        }
        let mut from = 0;
        while let Some(k) = common::memchr(delim[0], &hay[from..]) {
            if hay[from + k..].starts_with(&delim) {
                return Some(from + k);
            }
            from += k + 1;
        }
        None
    };
    let mut starts: Vec<usize> = Vec::new();
    let mut files = g.operands();
    if files.is_empty() {
        files.push("-".into());
    }
    let mut status = 0;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    for f in &files {
        let input = match common::open_input(&mut *ctx.stdin, ctx.cwd, f) {
            Ok(i) => i,
            Err(e) => {
                common::file_err(ctx.stderr, prog, f, &e);
                status = 1;
                continue;
            }
        };
        let mut lr = LineReader::with_delim(input, eol);
        let mut n = 0u64;
        let r: Result<(), Fail> = (|| {
            loop {
                let line = match lr.next_line() {
                    Ok(Some(l)) => chomp(l, eol),
                    Ok(None) => return Ok(()),
                    Err(e) => {
                        common::file_err(ctx.stderr, prog, f, &e);
                        return Err(Fail::Code(1));
                    }
                };
                n += 1;
                if n & 0xFFFF == 0 && qcore::interrupted() {
                    return Err(Fail::Code(130));
                }
                if !fields {
                    // Character mode on a non-ASCII line: positions are
                    // character starts (an invalid byte is one character).
                    let by_char = chars && !line.is_ascii();
                    if by_char {
                        starts.clear();
                        let mut i = 0;
                        while i < line.len() {
                            starts.push(i);
                            i += utf8_len(&line[i..]);
                        }
                        starts.push(line.len());
                    }
                    let n = if by_char { starts.len() - 1 } else { line.len() };
                    let mut first = true;
                    for &(lo, hi) in &ranges {
                        if lo > n {
                            break;
                        }
                        if !first {
                            if let Some(od) = &odelim {
                                out.write_all(od)?;
                            }
                        }
                        let (a, b) = if by_char { (starts[lo - 1], starts[hi.min(n)]) } else { (lo - 1, hi.min(n)) };
                        out.write_all(&line[a..b])?;
                        first = false;
                    }
                    out.write_all(&[eol])?;
                    continue;
                }
                if find(line).is_none() {
                    if !only_delim {
                        out.write_all(line)?;
                        out.write_all(&[eol])?;
                    }
                    continue;
                }
                let mut fno = 0usize;
                let mut ri = 0usize;
                let mut first = true;
                let mut s = 0usize;
                loop {
                    fno += 1;
                    let e = find(&line[s..]).map(|k| s + k);
                    while ri < ranges.len() && ranges[ri].1 < fno {
                        ri += 1;
                    }
                    if ri >= ranges.len() {
                        break;
                    }
                    let end = e.unwrap_or(line.len());
                    if ranges[ri].0 <= fno {
                        if !first {
                            out.write_all(&odelim_v)?;
                        }
                        out.write_all(&line[s..end])?;
                        first = false;
                    }
                    match e {
                        Some(k) => s = k + delim.len(),
                        None => break,
                    }
                }
                out.write_all(&[eol])?;
            }
        })();
        match r {
            Ok(()) => {}
            Err(Fail::Code(130)) => return 130,
            Err(Fail::Code(c)) => status = c,
            Err(Fail::W(e)) => return write_failed(ctx.stderr, prog, &e),
        }
    }
    if let Err(e) = out.flush() {
        return write_failed(ctx.stderr, prog, &e);
    }
    status
}

/// Length of the UTF-8 character starting `b`; an invalid byte is one.
fn utf8_len(b: &[u8]) -> usize {
    let n = match b[0] {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return 1,
    };
    if b.len() >= n && std::str::from_utf8(&b[..n]).is_ok() { n } else { 1 }
}

// ---------------------------------------------------------------------------
// paste
// ---------------------------------------------------------------------------

const PASTE_USAGE: &str = "\
Usage: paste [OPTION]... [FILE]...
Write lines consisting of the sequentially corresponding lines from
each FILE, separated by TABs, to standard output.

  -d, --delimiters=LIST   reuse characters from LIST instead of TABs
  -s, --serial            paste one file at a time instead of in parallel
  -z, --zero-terminated   line delimiter is NUL, not newline
";

pub fn paste(args: &[String], ctx: &mut Ctx) -> i32 {
    const LONG: &[LongOpt] = &[
        lo("delimiters", HasArg::Req, 'd'),
        lo("serial", HasArg::No, 's'),
        lo("zero-terminated", HasArg::No, 'z'),
    ];
    let prog = "paste";
    let mut delims: Vec<Vec<u8>> = vec![vec![b'\t']];
    let mut serial = false;
    let mut eol = b'\n';
    let mut g = Getopt::new(args, "d:sz", LONG);
    getopt_loop!(g, ctx, prog, 1, |c, v| {
        match c {
            'd' => {
                delims = unescape_list(&v);
                if delims.is_empty() {
                    delims = vec![vec![]];
                }
            }
            's' => serial = true,
            'z' => eol = 0,
            HELP => return common::help(ctx.stdout, PASTE_USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    });
    let mut files = g.operands();
    if files.is_empty() {
        files.push("-".into());
    }
    let is_stdin = |f: &str| f == "-" || matches!(qcore::special_dev(f), Some(qcore::Dev::Stdin));
    // Open everything up front.
    let mut readers: Vec<Option<LineReader<File>>> = Vec::new();
    let mut status = 0;
    for f in &files {
        if is_stdin(f) {
            readers.push(None);
            continue;
        }
        if qcore::special_dev(f) == Some(qcore::Dev::Null) {
            readers.push(Some(LineReader::with_delim(match File::open(qcore::NULL_DEVICE) {
                Ok(x) => x,
                Err(e) => {
                    common::file_err(ctx.stderr, prog, f, &e);
                    return 1;
                }
            }, eol)));
            continue;
        }
        let p = qcore::resolve(ctx.cwd, f);
        let file = if qcore::special_dev(f) == Some(qcore::Dev::Clipboard) { qcore::clipboard::reader() } else { File::open(&p) };
        match file {
            Ok(fh) => {
                if fh.metadata().map(|m| m.is_dir()).unwrap_or(false) {
                    common::file_err(ctx.stderr, prog, f, &io::Error::new(io::ErrorKind::IsADirectory, "dir"));
                    return 1;
                }
                readers.push(Some(LineReader::with_delim(fh, eol)))
            }
            Err(e) => {
                common::file_err(ctx.stderr, prog, f, &e);
                return 1;
            }
        }
    }
    let size = ctx.out_buffer(BUF);
    let mut stdin_lr = LineReader::with_delim(&mut *ctx.stdin, eol);
    let mut out = BufWriter::with_capacity(size, &mut *ctx.stdout);
    let r: Result<(), Fail> = (|| {
        if serial {
            for (idx, rd) in readers.iter_mut().enumerate() {
                let mut di = 0usize;
                let mut any = false;
                loop {
                    let line = match rd {
                        Some(lr) => lr.next_line(),
                        None => stdin_lr.next_line(),
                    };
                    let line = match line {
                        Ok(Some(l)) => chomp(l, eol),
                        Ok(None) => break,
                        Err(e) => {
                            common::file_err(ctx.stderr, prog, &files[idx], &e);
                            status = 1;
                            break;
                        }
                    };
                    if any {
                        out.write_all(&delims[di % delims.len()])?;
                        di += 1;
                    }
                    out.write_all(line)?;
                    any = true;
                }
                out.write_all(&[eol])?;
            }
            return Ok(());
        }
        let n = readers.len();
        let mut done = vec![false; n];
        let mut buf: Vec<u8> = Vec::new();
        loop {
            if qcore::interrupted() {
                return Err(Fail::Code(130));
            }
            buf.clear();
            let mut got = false;
            for i in 0..n {
                if !done[i] {
                    let line = match &mut readers[i] {
                        Some(lr) => lr.next_line(),
                        None => stdin_lr.next_line(),
                    };
                    match line {
                        Ok(Some(l)) => {
                            buf.extend_from_slice(chomp(l, eol));
                            got = true;
                        }
                        Ok(None) => done[i] = true,
                        Err(e) => {
                            common::file_err(ctx.stderr, prog, &files[i], &e);
                            status = 1;
                            done[i] = true;
                        }
                    }
                }
                if i + 1 < n {
                    buf.extend_from_slice(&delims[i % delims.len()]);
                }
            }
            if !got {
                return Ok(());
            }
            buf.push(eol);
            out.write_all(&buf)?;
        }
    })();
    let r = r.and_then(|_| out.flush().map_err(Fail::W));
    finish(r, ctx.stderr, prog, status)
}

// ---------------------------------------------------------------------------
// join
// ---------------------------------------------------------------------------

const JOIN_USAGE: &str = "\
Usage: join [OPTION]... FILE1 FILE2
For each pair of input lines with identical join fields, write a line to
standard output.  The default join field is the first, delimited by blanks.

  -a FILENUM        also print unpairable lines from file FILENUM
  -e STRING         replace missing (empty) input fields with STRING
  -i, --ignore-case  ignore differences in case when comparing fields
  -j FIELD          equivalent to '-1 FIELD -2 FIELD'
  -o FORMAT         obey FORMAT while constructing output line
  -t CHAR           use CHAR as input and output field separator
  -v FILENUM        like -a FILENUM, but suppress joined output lines
  -1 FIELD          join on this FIELD of file 1
  -2 FIELD          join on this FIELD of file 2
      --check-order   check that the input is correctly sorted
      --nocheck-order  do not check that the input is correctly sorted
      --header        treat the first line in each file as field headers
  -z, --zero-terminated     line delimiter is NUL, not newline
";

fn split_fields(line: &[u8], tab: Option<u8>) -> Vec<&[u8]> {
    match tab {
        Some(t) => line.split(|&c| c == t).collect(),
        None => line.split(|&c| is_blank(c)).filter(|f| !f.is_empty()).collect(),
    }
}

#[derive(Clone, Copy)]
enum OSpec {
    Join,
    F(usize, usize),
}

pub fn join(args: &[String], ctx: &mut Ctx) -> i32 {
    const L_CHECK: char = '\u{E220}';
    const L_NOCHECK: char = '\u{E221}';
    const L_HEADER: char = '\u{E222}';
    const LONG: &[LongOpt] = &[
        lo("ignore-case", HasArg::No, 'i'),
        lo("check-order", HasArg::No, L_CHECK),
        lo("nocheck-order", HasArg::No, L_NOCHECK),
        lo("header", HasArg::No, L_HEADER),
        lo("zero-terminated", HasArg::No, 'z'),
    ];
    let prog = "join";
    let mut jf = [0usize; 2];
    let mut tab: Option<u8> = None;
    let mut print_unp = [false; 2];
    let mut only_unp = false;
    let mut empty: Option<Vec<u8>> = None;
    let mut format: Option<Vec<OSpec>> = None;
    let mut auto = false;
    let mut icase = false;
    let mut header = false;
    let mut check: Option<bool> = None;
    let mut eol = b'\n';
    let mut g = Getopt::new(args, "a:e:ij:o:t:v:1:2:z", LONG);
    let field_num = |v: &str| -> Option<usize> { v.parse::<usize>().ok().filter(|&n| n > 0).map(|n| n - 1) };
    getopt_loop!(g, ctx, prog, 1, |c, v| {
        match c {
            'a' | 'v' => {
                let fnum = match v.as_str() {
                    "1" => 0,
                    "2" => 1,
                    _ => {
                        usage_err(ctx.stderr, prog, format!("invalid file number: {}", squote(&v)));
                        return 1;
                    }
                };
                print_unp[fnum] = true;
                if c == 'v' {
                    only_unp = true;
                }
            }
            'e' => empty = Some(v.into_bytes()),
            'i' => icase = true,
            'j' | '1' | '2' => {
                let Some(n) = field_num(&v) else {
                    usage_err(ctx.stderr, prog, format!("invalid field number: {}", squote(&v)));
                    return 1;
                };
                match c {
                    '1' => jf[0] = n,
                    '2' => jf[1] = n,
                    _ => jf = [n, n],
                }
            }
            'o' => {
                if v == "auto" {
                    auto = true;
                    continue;
                }
                let mut specs = format.take().unwrap_or_default();
                for item in v.split([',', ' ', '\t']).filter(|s| !s.is_empty()) {
                    if item == "0" {
                        specs.push(OSpec::Join);
                        continue;
                    }
                    let parsed = item.split_once('.').and_then(|(a, b)| {
                        let f = match a {
                            "1" => 0,
                            "2" => 1,
                            _ => return None,
                        };
                        field_num(b).map(|n| OSpec::F(f, n))
                    });
                    match parsed {
                        Some(s) => specs.push(s),
                        None => {
                            usage_err(ctx.stderr, prog, format!("invalid field specifier: {}", squote(item)));
                            return 1;
                        }
                    }
                }
                format = Some(specs);
            }
            't' => {
                let b = v.as_bytes();
                if b.len() > 1 && v != "\\0" {
                    usage_err(ctx.stderr, prog, format!("multi-character tab {}", squote(&v)));
                    return 1;
                }
                tab = Some(if b.is_empty() || v == "\\0" { if b.is_empty() { b'\n' } else { 0 } } else { b[0] });
            }
            'z' => eol = 0,
            L_CHECK => check = Some(true),
            L_NOCHECK => check = Some(false),
            L_HEADER => header = true,
            HELP => return common::help(ctx.stdout, JOIN_USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    });
    let ops = g.operands();
    if ops.len() < 2 {
        if ops.is_empty() {
            usage_err(ctx.stderr, prog, "missing operand");
        } else {
            usage_err(ctx.stderr, prog, format!("missing operand after {}", squote(&ops[0])));
        }
        return 1;
    }
    if ops.len() > 2 {
        usage_err(ctx.stderr, prog, format!("extra operand {}", squote(&ops[2])));
        return 1;
    }
    if ops[0] == "-" && ops[1] == "-" {
        err(ctx.stderr, prog, "both files cannot be standard input");
        return 1;
    }
    let mut data: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
    for i in 0..2 {
        match common::read_input(&mut *ctx.stdin, ctx.cwd, &ops[i]) {
            Ok(d) => data[i] = d,
            Err(e) => {
                common::file_err(ctx.stderr, prog, &ops[i], &e);
                return 1;
            }
        }
    }
    let lines: [Vec<&[u8]>; 2] = [common::split_records(&data[0], eol), common::split_records(&data[1], eol)];
    let flds: [Vec<Vec<&[u8]>>; 2] =
        [lines[0].iter().map(|l| split_fields(l, tab)).collect(), lines[1].iter().map(|l| split_fields(l, tab)).collect()];
    if auto && format.is_none() {
        let mut specs = vec![OSpec::Join];
        for f in 0..2 {
            let n = flds[f].first().map(|v| v.len()).unwrap_or(0);
            for k in 0..n {
                if k != jf[f] {
                    specs.push(OSpec::F(f, k));
                }
            }
        }
        format = Some(specs);
    }
    let osep: Vec<u8> = match tab {
        Some(t) => vec![t],
        None => vec![b' '],
    };
    let key = |f: usize, i: usize| -> &[u8] { flds[f][i].get(jf[f]).copied().unwrap_or(b"") };
    let cmpk = |a: &[u8], b: &[u8]| -> std::cmp::Ordering {
        if icase {
            a.iter().map(|c| c.to_ascii_lowercase()).cmp(b.iter().map(|c| c.to_ascii_lowercase()))
        } else {
            a.cmp(b)
        }
    };
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    let empty_v = empty.clone().unwrap_or_default();
    let write_line = |out: &mut dyn Write, l1: Option<&Vec<&[u8]>>, l2: Option<&Vec<&[u8]>>| -> io::Result<()> {
        let jkey: &[u8] = match (l1, l2) {
            (Some(a), _) => a.get(jf[0]).copied().unwrap_or(b""),
            (None, Some(b)) => b.get(jf[1]).copied().unwrap_or(b""),
            _ => b"",
        };
        let mut first = true;
        let mut put = |out: &mut dyn Write, s: &[u8]| -> io::Result<()> {
            if !first {
                out.write_all(&osep)?;
            }
            first = false;
            out.write_all(s)
        };
        if let Some(fmt) = &format {
            for s in fmt {
                match *s {
                    OSpec::Join => put(out, if jkey.is_empty() && l1.is_none() && l2.is_none() { &empty_v } else { jkey })?,
                    OSpec::F(f, n) => {
                        let src = if f == 0 { l1 } else { l2 };
                        match src.and_then(|v| v.get(n)) {
                            Some(x) => put(out, x)?,
                            None => put(out, &empty_v)?,
                        }
                    }
                }
            }
        } else {
            put(out, if jkey.is_empty() && empty.is_some() { &empty_v } else { jkey })?;
            if let Some(a) = l1 {
                for (k, x) in a.iter().enumerate() {
                    if k != jf[0] {
                        put(out, x)?;
                    }
                }
            }
            if let Some(b) = l2 {
                for (k, x) in b.iter().enumerate() {
                    if k != jf[1] {
                        put(out, x)?;
                    }
                }
            }
        }
        out.write_all(&[eol])
    };
    let mut disorder = false;
    let r: Result<(), Fail> = (|| {
        let (mut i, mut j) = (0usize, 0usize);
        let (n1, n2) = (lines[0].len(), lines[1].len());
        if header && n1 > 0 && n2 > 0 {
            write_line(&mut out, Some(&flds[0][0]), Some(&flds[1][0]))?;
            i = 1;
            j = 1;
        } else if header {
            if n1 > 0 {
                write_line(&mut out, Some(&flds[0][0]), None)?;
                i = 1;
            }
            if n2 > 0 {
                write_line(&mut out, None, Some(&flds[1][0]))?;
                j = 1;
            }
        }
        let do_check = check != Some(false);
        let mut reported = [false; 2];
        let mut checkf = |f: usize, idx: usize, start: usize, out_err: &mut dyn Write| {
            if do_check && idx > start && !reported[f] && cmpk(key(f, idx - 1), key(f, idx)) == std::cmp::Ordering::Greater {
                reported[f] = true;
                disorder = true;
                let _ = writeln!(
                    out_err,
                    "join: {}:{}: is not sorted: {}",
                    ops[f],
                    idx + 1,
                    String::from_utf8_lossy(lines[f][idx])
                );
            }
        };
        let (s1, s2) = (i, j);
        while i < n1 && j < n2 {
            let c = cmpk(key(0, i), key(1, j));
            match c {
                std::cmp::Ordering::Less => {
                    checkf(0, i, s1, ctx.stderr);
                    if print_unp[0] {
                        write_line(&mut out, Some(&flds[0][i]), None)?;
                    }
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    checkf(1, j, s2, ctx.stderr);
                    if print_unp[1] {
                        write_line(&mut out, None, Some(&flds[1][j]))?;
                    }
                    j += 1;
                }
                std::cmp::Ordering::Equal => {
                    let mut ie = i + 1;
                    while ie < n1 && cmpk(key(0, ie), key(0, i)) == std::cmp::Ordering::Equal {
                        ie += 1;
                    }
                    let mut je = j + 1;
                    while je < n2 && cmpk(key(1, je), key(1, j)) == std::cmp::Ordering::Equal {
                        je += 1;
                    }
                    checkf(0, i, s1, ctx.stderr);
                    checkf(1, j, s2, ctx.stderr);
                    if !only_unp {
                        for a in i..ie {
                            for b in j..je {
                                write_line(&mut out, Some(&flds[0][a]), Some(&flds[1][b]))?;
                            }
                        }
                    }
                    i = ie;
                    j = je;
                }
            }
        }
        while i < n1 {
            checkf(0, i, s1, ctx.stderr);
            if print_unp[0] {
                write_line(&mut out, Some(&flds[0][i]), None)?;
            }
            i += 1;
        }
        while j < n2 {
            checkf(1, j, s2, ctx.stderr);
            if print_unp[1] {
                write_line(&mut out, None, Some(&flds[1][j]))?;
            }
            j += 1;
        }
        Ok(())
    })();
    let r = r.and_then(|_| out.flush().map_err(Fail::W));
    let code = finish(r, ctx.stderr, prog, 0);
    if code == 0 && disorder {
        err(ctx.stderr, prog, "input is not in sorted order");
        return 1;
    }
    code
}

// ---------------------------------------------------------------------------
// comm
// ---------------------------------------------------------------------------

const COMM_USAGE: &str = "\
Usage: comm [OPTION]... FILE1 FILE2
Compare sorted files FILE1 and FILE2 line by line.

  -1              suppress column 1 (lines unique to FILE1)
  -2              suppress column 2 (lines unique to FILE2)
  -3              suppress column 3 (lines that appear in both files)
      --check-order     check that the input is correctly sorted
      --nocheck-order   do not check that the input is correctly sorted
      --output-delimiter=STR  separate columns with STR
      --total           output a summary
  -z, --zero-terminated    line delimiter is NUL, not newline
";

pub fn comm(args: &[String], ctx: &mut Ctx) -> i32 {
    const L_CHECK: char = '\u{E230}';
    const L_NOCHECK: char = '\u{E231}';
    const L_ODELIM: char = '\u{E232}';
    const L_TOTAL: char = '\u{E233}';
    const LONG: &[LongOpt] = &[
        lo("check-order", HasArg::No, L_CHECK),
        lo("nocheck-order", HasArg::No, L_NOCHECK),
        lo("output-delimiter", HasArg::Req, L_ODELIM),
        lo("total", HasArg::No, L_TOTAL),
        lo("zero-terminated", HasArg::No, 'z'),
    ];
    let prog = "comm";
    let mut show = [true; 3];
    let mut check: Option<bool> = None;
    let mut odelim: Vec<u8> = b"\t".to_vec();
    let mut total = false;
    let mut eol = b'\n';
    let mut g = Getopt::new(args, "123z", LONG);
    getopt_loop!(g, ctx, prog, 1, |c, v| {
        match c {
            '1' => show[0] = false,
            '2' => show[1] = false,
            '3' => show[2] = false,
            'z' => eol = 0,
            L_CHECK => check = Some(true),
            L_NOCHECK => check = Some(false),
            L_ODELIM => {
                if v.is_empty() {
                    odelim = vec![0];
                } else {
                    odelim = v.into_bytes();
                }
            }
            L_TOTAL => total = true,
            HELP => return common::help(ctx.stdout, COMM_USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    });
    let ops = g.operands();
    if ops.len() != 2 {
        if ops.len() < 2 {
            if ops.is_empty() {
                usage_err(ctx.stderr, prog, "missing operand");
            } else {
                usage_err(ctx.stderr, prog, format!("missing operand after {}", squote(&ops[0])));
            }
        } else {
            usage_err(ctx.stderr, prog, format!("extra operand {}", squote(&ops[2])));
        }
        return 1;
    }
    let mut data: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
    for i in 0..2 {
        match common::read_input(&mut *ctx.stdin, ctx.cwd, &ops[i]) {
            Ok(d) => data[i] = d,
            Err(e) => {
                common::file_err(ctx.stderr, prog, &ops[i], &e);
                return 1;
            }
        }
    }
    let a = common::split_records(&data[0], eol);
    let b = common::split_records(&data[1], eol);
    // Column prefixes.
    let pre2: Vec<u8> = if show[0] { odelim.clone() } else { Vec::new() };
    let mut pre3: Vec<u8> = Vec::new();
    if show[0] {
        pre3.extend_from_slice(&odelim);
    }
    if show[1] {
        pre3.extend_from_slice(&odelim);
    }
    let mut counts = [0u64; 3];
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    let mut disorder = false;
    let do_check = check != Some(false);
    let r: Result<(), Fail> = (|| {
        let (mut i, mut j) = (0, 0);
        let mut reported = [false; 2];
        let mut chk = |f: usize, v: &[&[u8]], idx: usize, e: &mut dyn Write| {
            if do_check && idx > 0 && !reported[f] && v[idx - 1] > v[idx] {
                reported[f] = true;
                disorder = true;
                let _ = writeln!(e, "comm: file {} is not in sorted order", f + 1);
            }
        };
        while i < a.len() || j < b.len() {
            let c = if i >= a.len() {
                std::cmp::Ordering::Greater
            } else if j >= b.len() {
                std::cmp::Ordering::Less
            } else {
                a[i].cmp(b[j])
            };
            match c {
                std::cmp::Ordering::Less => {
                    chk(0, &a, i, ctx.stderr);
                    counts[0] += 1;
                    if show[0] {
                        out.write_all(a[i])?;
                        out.write_all(&[eol])?;
                    }
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    chk(1, &b, j, ctx.stderr);
                    counts[1] += 1;
                    if show[1] {
                        out.write_all(&pre2)?;
                        out.write_all(b[j])?;
                        out.write_all(&[eol])?;
                    }
                    j += 1;
                }
                std::cmp::Ordering::Equal => {
                    chk(0, &a, i, ctx.stderr);
                    chk(1, &b, j, ctx.stderr);
                    counts[2] += 1;
                    if show[2] {
                        out.write_all(&pre3)?;
                        out.write_all(a[i])?;
                        out.write_all(&[eol])?;
                    }
                    i += 1;
                    j += 1;
                }
            }
        }
        if total {
            let d = &odelim;
            out.write_all(counts[0].to_string().as_bytes())?;
            out.write_all(d)?;
            out.write_all(counts[1].to_string().as_bytes())?;
            out.write_all(d)?;
            out.write_all(counts[2].to_string().as_bytes())?;
            out.write_all(d)?;
            out.write_all(b"total")?;
            out.write_all(&[eol])?;
        }
        Ok(())
    })();
    let r = r.and_then(|_| out.flush().map_err(Fail::W));
    let code = finish(r, ctx.stderr, prog, 0);
    if code == 0 && disorder && check != Some(false) {
        err(ctx.stderr, prog, "input is not in sorted order");
        return 1;
    }
    code
}

// ---------------------------------------------------------------------------
// tr
// ---------------------------------------------------------------------------

const TR_USAGE: &str = "\
Usage: tr [OPTION]... STRING1 [STRING2]
Translate, squeeze, and/or delete characters from standard input,
writing to standard output.

  -c, -C, --complement    use the complement of STRING1
  -d, --delete            delete characters in STRING1, do not translate
  -s, --squeeze-repeats   replace each sequence of a repeated character
                            that is listed in the last specified STRING,
                            with a single occurrence of that character
  -t, --truncate-set1     first truncate STRING1 to length of STRING2

STRINGs support \\NNN, \\\\, \\a \\b \\f \\n \\r \\t \\v, CHAR1-CHAR2, [CHAR*],
[CHAR*REPEAT], [:alnum:] [:alpha:] [:blank:] [:cntrl:] [:digit:] [:graph:]
[:lower:] [:print:] [:punct:] [:space:] [:upper:] [:xdigit:], [=CHAR=].
";

#[derive(Clone, Debug)]
enum TrEl {
    Ch(u32),
    Range(u32, u32),
    Class(&'static str),
    Repeat(u32, Option<usize>),
}

fn tr_class(name: &str) -> Option<&'static str> {
    const C: [&str; 12] = ["alnum", "alpha", "blank", "cntrl", "digit", "graph", "lower", "print", "punct", "space", "upper", "xdigit"];
    C.iter().find(|c| **c == name).copied()
}

fn class_has(name: &str, c: u8) -> bool {
    match name {
        "alnum" => c.is_ascii_alphanumeric(),
        "alpha" => c.is_ascii_alphabetic(),
        "blank" => c == b' ' || c == b'\t',
        "cntrl" => c.is_ascii_control(),
        "digit" => c.is_ascii_digit(),
        "graph" => c.is_ascii_graphic(),
        "lower" => c.is_ascii_lowercase(),
        "print" => c.is_ascii_graphic() || c == b' ',
        "punct" => c.is_ascii_punctuation(),
        "space" => matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c),
        "upper" => c.is_ascii_uppercase(),
        "xdigit" => c.is_ascii_hexdigit(),
        _ => false,
    }
}

/// Read one (possibly escaped) character at `s[*i]`: a code point (octal
/// escapes give 0-255).
fn tr_char(s: &[u8], i: &mut usize) -> u32 {
    let c = s[*i];
    if c >= 0x80 {
        // A whole UTF-8 character (the operands are valid UTF-8).
        let n = utf8_len(&s[*i..]);
        let ch = if n > 1 { std::str::from_utf8(&s[*i..*i + n]).ok().and_then(|t| t.chars().next()) } else { None };
        if let Some(ch) = ch {
            *i += ch.len_utf8();
            return ch as u32;
        }
        *i += 1;
        return c as u32;
    }
    *i += 1;
    if c != b'\\' || *i >= s.len() {
        return c as u32;
    }
    let e = s[*i];
    if e >= 0x80 {
        return tr_char(s, i);
    }
    *i += 1;
    (match e {
        b'a' => 7,
        b'b' => 8,
        b'f' => 12,
        b'n' => b'\n',
        b'r' => b'\r',
        b't' => b'\t',
        b'v' => 11,
        b'0'..=b'7' => {
            let mut v = (e - b'0') as u32;
            let mut k = 1;
            while k < 3 && *i < s.len() && (b'0'..=b'7').contains(&s[*i]) {
                let nv = v * 8 + (s[*i] - b'0') as u32;
                if nv > 255 {
                    break;
                }
                v = nv;
                *i += 1;
                k += 1;
            }
            v as u8
        }
        other => other,
    }) as u32
}

fn tr_parse(s: &str) -> Result<Vec<TrEl>, String> {
    let b = &*qcore::bytes::raw(s);
    let mut v = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'[' && i + 1 < b.len() {
            // [:class:]
            if b[i + 1] == b':' {
                if let Some(e) = s[i + 2..].find(":]") {
                    let name = &s[i + 2..i + 2 + e];
                    match tr_class(name) {
                        Some(c) => {
                            v.push(TrEl::Class(c));
                            i += e + 4;
                            continue;
                        }
                        None => {
                            if !name.is_empty() {
                                return Err(format!("invalid character class {}", squote(name)));
                            }
                        }
                    }
                }
            }
            // [=c=]
            if b[i + 1] == b'=' {
                let mut j = i + 2;
                if j < b.len() {
                    let c = tr_char(b, &mut j);
                    if j + 1 < b.len() && b[j] == b'=' && b[j + 1] == b']' {
                        v.push(TrEl::Ch(c));
                        i = j + 2;
                        continue;
                    }
                }
            }
            // [c*n] / [c*]
            {
                let mut j = i + 1;
                let c = tr_char(b, &mut j);
                if j < b.len() && b[j] == b'*' {
                    let st = j + 1;
                    let mut k = st;
                    while k < b.len() && b[k].is_ascii_digit() {
                        k += 1;
                    }
                    if k < b.len() && b[k] == b']' {
                        let digits = &s[st..k];
                        let n = if digits.is_empty() {
                            None
                        } else {
                            let r = if digits.starts_with('0') {
                                usize::from_str_radix(digits, 8)
                            } else {
                                digits.parse::<usize>()
                            };
                            match r {
                                Ok(0) => None,
                                Ok(n) => Some(n),
                                Err(_) => return Err(format!("invalid repeat count {} in [c*n] construct", squote(digits))),
                            }
                        };
                        v.push(TrEl::Repeat(c, n));
                        i = k + 1;
                        continue;
                    }
                }
            }
        }
        let c = tr_char(b, &mut i);
        if i + 1 < b.len() && b[i] == b'-' {
            let mut j = i + 1;
            let d = tr_char(b, &mut j);
            if d < c {
                let ch = |x: u32| char::from_u32(x).unwrap_or('?');
                return Err(format!("range-endpoints of '{}-{}' are in reverse collating sequence order", ch(c), ch(d)));
            }
            v.push(TrEl::Range(c, d));
            i = j;
            continue;
        }
        v.push(TrEl::Ch(c));
    }
    Ok(v)
}

fn tr_expand(els: &[TrEl], fill_to: Option<usize>) -> Vec<u32> {
    let fixed: usize = els
        .iter()
        .map(|e| match e {
            TrEl::Ch(_) => 1,
            TrEl::Range(a, b) => ((*b - *a) as usize + 1).min(1 << 20),
            TrEl::Class(c) => (0..=255u8).filter(|&x| class_has(c, x)).count(),
            TrEl::Repeat(_, Some(n)) => *n,
            TrEl::Repeat(_, None) => 0,
        })
        .sum();
    let mut out = Vec::new();
    for e in els {
        match e {
            TrEl::Ch(c) => out.push(*c),
            TrEl::Range(a, b) => out.extend((*a..=*b).take(1 << 20)),
            TrEl::Class(c) => out.extend((0..=255u8).filter(|&x| class_has(c, x)).map(u32::from)),
            TrEl::Repeat(c, Some(n)) => out.extend(std::iter::repeat_n(*c, (*n).min(1 << 20))),
            TrEl::Repeat(c, None) => {
                let n = fill_to.map(|f| f.saturating_sub(fixed)).unwrap_or(0);
                out.extend(std::iter::repeat_n(*c, n));
            }
        }
    }
    out
}

/// Characters in a row that all move by as much, as a-z do to A-Z: the first,
/// how many follow it, how far.
type Run = (u8, u8, u8);

fn map_runs(map: &[u8; 256]) -> Vec<Run> {
    let mut v: Vec<Run> = Vec::new();
    for c in 0..=255u8 {
        let by = map[c as usize].wrapping_sub(c);
        match v.last_mut() {
            Some((from, n, d)) if by != 0 && *d == by && u16::from(*from) + u16::from(*n) + 1 == u16::from(c) => *n += 1,
            _ if by != 0 => v.push((c, 0, by)),
            _ => {}
        }
    }
    v
}

/// Those moves for few runs, 32 characters at a time; how many were done.
/// (By hand: a build with a profile makes the compiler save space here.)
#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
fn shift(b: &mut [u8], runs: &[Run]) -> usize {
    use std::arch::x86_64::*;
    let blocks = b.as_chunks_mut::<32>().0;
    // SAFETY: AVX2 is there, and each block is 32 bytes.
    unsafe {
        let all = |c: u8| _mm256_set1_epi8(c as i8);
        for b in blocks.iter_mut() {
            let v = _mm256_loadu_si256(b.as_ptr() as *const __m256i);
            let mut by = _mm256_setzero_si256();
            for &(from, n, d) in runs {
                let at = _mm256_sub_epi8(v, all(from));
                let inside = _mm256_cmpeq_epi8(_mm256_min_epu8(at, all(n)), at);
                by = _mm256_or_si256(by, _mm256_and_si256(inside, all(d)));
            }
            _mm256_storeu_si256(b.as_mut_ptr() as *mut __m256i, _mm256_add_epi8(v, by));
        }
    }
    blocks.len() * 32
}

#[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
fn shift(_: &mut [u8], _: &[Run]) -> usize {
    0
}

pub fn tr(args: &[String], ctx: &mut Ctx) -> i32 {
    const LONG: &[LongOpt] = &[
        lo("complement", HasArg::No, 'c'),
        lo("delete", HasArg::No, 'd'),
        lo("squeeze-repeats", HasArg::No, 's'),
        lo("truncate-set1", HasArg::No, 't'),
    ];
    let prog = "tr";
    let (mut compl, mut del, mut sq, mut trunc) = (false, false, false, false);
    let mut g = Getopt::new(args, "cCdst", LONG);
    getopt_loop!(g, ctx, prog, 1, |c, v| {
        match c {
            'c' | 'C' => compl = true,
            'd' => del = true,
            's' => sq = true,
            't' => trunc = true,
            HELP => return common::help(ctx.stdout, TR_USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    });
    let ops = g.operands();
    let translating = !del && ops.len() >= 2;
    let need = if del && sq { 2 } else if del || (sq && ops.len() < 2) { 1 } else { 2 };
    if ops.is_empty() {
        usage_err(ctx.stderr, prog, "missing operand");
        return 1;
    }
    if ops.len() < need {
        let msg = if del && sq {
            format!("missing operand after {}\nTwo strings must be given when both deleting and squeezing repeats.", squote(&ops[0]))
        } else {
            format!("missing operand after {}\nTwo strings must be given when translating.", squote(&ops[0]))
        };
        usage_err(ctx.stderr, prog, msg);
        return 1;
    }
    if ops.len() > need {
        let mut msg = format!("extra operand {}", squote(&ops[need]));
        if del && !sq {
            msg.push_str("\nOnly one string may be given when deleting without squeezing repeats.");
        }
        usage_err(ctx.stderr, prog, msg);
        return 1;
    }
    let e1 = match tr_parse(&ops[0]) {
        Ok(v) => v,
        Err(e) => {
            err(ctx.stderr, prog, e);
            return 1;
        }
    };
    if e1.iter().any(|e| matches!(e, TrEl::Repeat(..))) {
        err(ctx.stderr, prog, "the [c*] repeat construct may not appear in string1");
        return 1;
    }
    // Operands with non-ASCII characters: work on characters (POSIX; GNU
    // tr works on bytes and garbles UTF-8 then). ASCII operands can't
    // match UTF-8 bytes, so the byte tables below handle them exactly.
    let by_char = ops.iter().any(|o| !o.is_ascii());
    let set1_full = tr_expand(&e1, None);
    let mut set1: Vec<u32> = set1_full.clone();
    if compl && !by_char {
        let mut inset = [false; 256];
        for &c in &set1 {
            inset[c as usize] = true;
        }
        set1 = (0..=255u32).filter(|&c| !inset[c as usize]).collect();
    }
    let mut set2: Vec<u32> = Vec::new();
    if ops.len() >= 2 {
        let e2 = match tr_parse(&ops[1]) {
            Ok(v) => v,
            Err(e) => {
                err(ctx.stderr, prog, e);
                return 1;
            }
        };
        if e2.iter().filter(|e| matches!(e, TrEl::Repeat(_, None))).count() > 1 {
            err(ctx.stderr, prog, "only one [c*] repeat construct may appear in string2");
            return 1;
        }
        if translating
            && e2.iter().any(|e| matches!(e, TrEl::Class(c) if *c != "upper" && *c != "lower"))
        {
            err(ctx.stderr, prog, "when translating, the only character classes that may appear in\nstring2 are 'upper' and 'lower'");
            return 1;
        }
        set2 = tr_expand(&e2, Some(set1.len()));
    }
    if by_char {
        if translating && set2.is_empty() && !set1.is_empty() {
            err(ctx.stderr, prog, "when not truncating set1, string2 must be non-empty");
            return 1;
        }
        let r = tr_chars(ctx, &set1, &set2, compl, del, sq, trunc, translating);
        return finish(r, ctx.stderr, prog, 0);
    }
    let set1: Vec<u8> = set1.iter().map(|&c| c as u8).collect();
    let set2: Vec<u8> = set2.iter().map(|&c| c as u8).collect();
    // Build tables.
    let mut map = [0u8; 256];
    for (i, m) in map.iter_mut().enumerate() {
        *m = i as u8;
    }
    let mut delete = [false; 256];
    let mut squeeze = [false; 256];
    if translating {
        if set2.is_empty() && !set1.is_empty() {
            err(ctx.stderr, prog, "when not truncating set1, string2 must be non-empty");
            return 1;
        }
        let n = if trunc { set1.len().min(set2.len()) } else { set1.len() };
        for i in 0..n {
            let to = if i < set2.len() { set2[i] } else { *set2.last().unwrap_or(&set1[i]) };
            map[set1[i] as usize] = to;
        }
        if sq {
            for &c in &set2 {
                squeeze[c as usize] = true;
            }
        }
    } else if del {
        for &c in &set1 {
            delete[c as usize] = true;
        }
        if sq {
            for &c in &set2 {
                squeeze[c as usize] = true;
            }
        }
    } else if sq {
        for &c in &set1 {
            squeeze[c as usize] = true;
        }
    }
    let any_delete = del;
    let any_squeeze = sq;
    let runs = map_runs(&map);
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    let mut buf = vec![0u8; BUF];
    let mut obuf = vec![0u8; BUF];
    // The last character written, for -s (256: none yet).
    let mut last = 256u16;
    let r: Result<(), Fail> = (|| {
        loop {
            if qcore::interrupted() {
                return Err(Fail::Code(130));
            }
            let n = match ctx.stdin.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    err(ctx.stderr, prog, format!("read error: {}", qcore::strerror(&e)));
                    return Err(Fail::Code(1));
                }
            };
            let chunk = &mut buf[..n];
            if !any_delete && !any_squeeze {
                let done = if runs.len() <= 6 { shift(chunk, &runs) } else { 0 };
                chunk[done..].iter_mut().for_each(|c| *c = map[*c as usize]);
                out.write_all(chunk)?;
                continue;
            }
            // Every character is stored, and the next one overwrites it if it
            // is to go: no branch, which text would make hard to predict.
            let mut k = 0;
            if any_squeeze {
                for &c in chunk.iter() {
                    let m = map[c as usize];
                    let gone = delete[c as usize];
                    let again = squeeze[m as usize] & (last == u16::from(m));
                    obuf[k] = m;
                    k += usize::from(!(gone | again));
                    last = if gone { last } else { u16::from(m) };
                }
            } else {
                for &c in chunk.iter() {
                    obuf[k] = c;
                    k += usize::from(!delete[c as usize]);
                }
            }
            out.write_all(&obuf[..k])?;
        }
    })();
    let r = r.and_then(|_| out.flush().map_err(Fail::W));
    finish(r, ctx.stderr, prog, 0)
}

/// tr on characters, for operands with non-ASCII characters. With -c the
/// complement is every character not in set1; translated, they all become
/// set2's last character.
#[allow(clippy::too_many_arguments)]
fn tr_chars(ctx: &mut Ctx, set1: &[u32], set2: &[u32], compl: bool, del: bool, sq: bool, trunc: bool, translating: bool) -> Result<(), Fail> {
    use std::collections::{HashMap, HashSet};
    let in1: HashSet<u32> = set1.iter().copied().collect();
    let mut map: HashMap<u32, u32> = HashMap::new();
    let mut compl_to: Option<u32> = None;
    if translating {
        if compl {
            compl_to = set2.last().copied();
        } else {
            let n = if trunc { set1.len().min(set2.len()) } else { set1.len() };
            for i in 0..n {
                let to = if i < set2.len() { set2[i] } else { *set2.last().unwrap_or(&set1[i]) };
                map.insert(set1[i], to);
            }
        }
    }
    let sq_set: HashSet<u32> = if !sq {
        HashSet::new()
    } else if translating || del {
        set2.iter().copied().collect()
    } else {
        set1.iter().copied().collect()
    };
    // -s without translating or deleting squeezes set1 (or its complement).
    let sq_compl = sq && compl && !translating && !del;
    let selected = |c: u32| in1.contains(&c) != compl;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    let mut data = Vec::new();
    loop {
        if qcore::interrupted() {
            return Err(Fail::Code(130));
        }
        let mut buf = vec![0u8; BUF];
        match ctx.stdin.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => data.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                err(ctx.stderr, "tr", format!("read error: {}", qcore::strerror(&e)));
                return Err(Fail::Code(1));
            }
        }
    }
    let mut last: Option<u32> = None;
    let mut i = 0;
    let mut tmp = [0u8; 4];
    while i < data.len() {
        let n = utf8_len(&data[i..]);
        let ch = if n == 1 && data[i] >= 0x80 { None } else { std::str::from_utf8(&data[i..i + n]).ok().and_then(|t| t.chars().next()) };
        let Some(ch) = ch else {
            // Not UTF-8: passed through as it is.
            out.write_all(&data[i..i + 1])?;
            last = None;
            i += 1;
            continue;
        };
        i += n;
        let c = ch as u32;
        if del && selected(c) {
            continue;
        }
        let m = if translating {
            if compl {
                if selected(c) { compl_to.unwrap_or(c) } else { c }
            } else {
                map.get(&c).copied().unwrap_or(c)
            }
        } else {
            c
        };
        let squeezable = if sq_compl { !in1.contains(&m) } else { sq_set.contains(&m) };
        if sq && squeezable && last == Some(m) {
            continue;
        }
        last = Some(m);
        let mc = char::from_u32(m).unwrap_or(ch);
        out.write_all(mc.encode_utf8(&mut tmp).as_bytes())?;
    }
    out.flush().map_err(Fail::W)
}

// ---------------------------------------------------------------------------
// shuf
// ---------------------------------------------------------------------------

const SHUF_USAGE: &str = "\
Usage: shuf [OPTION]... [FILE]
  or:  shuf -e [OPTION]... [ARG]...
  or:  shuf -i LO-HI [OPTION]...
Write a random permutation of the input lines to standard output.

  -e, --echo                treat each ARG as an input line
  -i, --input-range=LO-HI   treat each number LO through HI as an input line
  -n, --head-count=COUNT    output at most COUNT lines
  -o, --output=FILE         write result to FILE instead of standard output
      --random-source=FILE  get random bytes from FILE
  -r, --repeat              output lines can be repeated
  -z, --zero-terminated     line delimiter is NUL, not newline
";

pub fn shuf(args: &[String], ctx: &mut Ctx) -> i32 {
    const L_RAND: char = '\u{E240}';
    const LONG: &[LongOpt] = &[
        lo("echo", HasArg::No, 'e'),
        lo("input-range", HasArg::Req, 'i'),
        lo("head-count", HasArg::Req, 'n'),
        lo("output", HasArg::Req, 'o'),
        lo("random-source", HasArg::Req, L_RAND),
        lo("repeat", HasArg::No, 'r'),
        lo("zero-terminated", HasArg::No, 'z'),
    ];
    let prog = "shuf";
    let mut echo = false;
    let mut range: Option<(u64, u64)> = None;
    let mut count: Option<u64> = None;
    let mut output: Option<String> = None;
    let mut repeat = false;
    let mut eol = b'\n';
    let mut rand_src: Option<String> = None;
    let mut g = Getopt::new(args, "ei:n:o:rz", LONG);
    getopt_loop!(g, ctx, prog, 1, |c, v| {
        match c {
            'e' => echo = true,
            'i' => {
                let parsed = v.split_once('-').and_then(|(a, b)| Some((a.trim().parse::<u64>().ok()?, b.trim().parse::<u64>().ok()?)));
                match parsed {
                    Some((a, b)) if b.wrapping_add(1) >= a => range = Some((a, b)),
                    _ => {
                        err(ctx.stderr, prog, format!("invalid input range: {}", squote(&v)));
                        return 1;
                    }
                }
            }
            'n' => match v.trim().parse::<u64>() {
                Ok(n) => count = Some(count.map_or(n, |c: u64| c.min(n))),
                Err(_) => {
                    err(ctx.stderr, prog, format!("invalid line count: {}", squote(&v)));
                    return 1;
                }
            },
            'o' => output = Some(v),
            'r' => repeat = true,
            'z' => eol = 0,
            L_RAND => rand_src = Some(v),
            HELP => return common::help(ctx.stdout, SHUF_USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    });
    let ops = g.operands();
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
                return 1;
            }
        }
    }
    // Gather items.
    let data: Vec<u8>;
    let mut items: Vec<&[u8]> = Vec::new();
    let mut nums: Option<(u64, u64)> = None;
    if echo {
        if range.is_some() {
            usage_err(ctx.stderr, prog, "cannot combine -e and -i options");
            return 1;
        }
        items = ops.iter().map(|s| s.as_bytes()).collect();
    } else if let Some(r) = range {
        if !ops.is_empty() {
            usage_err(ctx.stderr, prog, format!("extra operand {}", squote(&ops[0])));
            return 1;
        }
        nums = Some(r);
    } else {
        if ops.len() > 1 {
            usage_err(ctx.stderr, prog, format!("extra operand {}", squote(&ops[1])));
            return 1;
        }
        let name = ops.first().map(|s| s.as_str()).unwrap_or("-");
        data = match common::read_input(&mut *ctx.stdin, ctx.cwd, name) {
            Ok(d) => d,
            Err(e) => {
                common::file_err(ctx.stderr, prog, name, &e);
                return 1;
            }
        };
        items = common::split_records(&data, eol);
    }
    let mut sel = match sel_output(ctx.cwd, output.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            common::file_err(ctx.stderr, prog, output.as_deref().unwrap_or("-"), &e);
            return 1;
        }
    };
    let mut ebuf = Vec::new();
    let mut sink = io::sink();
    let size = if matches!(sel, OutSel::Stdout) { ctx.out_buffer(BUF) } else { BUF };
    let w: &mut dyn Write = match &mut sel {
        OutSel::Stdout => &mut *ctx.stdout,
        OutSel::Stderr => &mut ebuf,
        OutSel::Null => &mut sink,
        OutSel::File(f) => f,
        OutSel::Clipboard(w) => w,
    };
    let mut out = BufWriter::with_capacity(size, w);
    let mut st = seed;
    let rnd = |st: &mut u64, n: u64| -> u64 {
        // Unbiased bounded random via rejection.
        if n <= 1 {
            return 0;
        }
        let zone = u64::MAX - (u64::MAX % n);
        loop {
            let v = common::splitmix(st);
            if v < zone {
                return v % n;
            }
        }
    };
    let r: Result<(), Fail> = (|| {
        let total: u64 = match nums {
            Some((a, b)) => b + 1 - a,
            None => items.len() as u64,
        };
        let emit = |out: &mut dyn Write, idx: u64| -> io::Result<()> {
            match nums {
                Some((a, _)) => {
                    write!(out, "{}", a + idx)?;
                }
                None => out.write_all(items[idx as usize])?,
            }
            out.write_all(&[eol])
        };
        if repeat {
            if total == 0 {
                if count.unwrap_or(0) > 0 || count.is_none() {
                    err(ctx.stderr, prog, "no lines to repeat");
                    return Err(Fail::Code(1));
                }
                return Ok(());
            }
            let mut k = 0u64;
            while count.is_none_or(|c| k < c) {
                if k & 0xFFF == 0 && qcore::interrupted() {
                    return Err(Fail::Code(130));
                }
                emit(&mut out, rnd(&mut st, total))?;
                k += 1;
            }
            return Ok(());
        }
        let want = count.unwrap_or(total).min(total);
        if nums.is_some() && total > 10_000_000 {
            // Sparse selection without materialising the whole range.
            let mut chosen: std::collections::HashMap<u64, u64> = std::collections::HashMap::new();
            for i in 0..want {
                let j = i + rnd(&mut st, total - i);
                let vj = *chosen.get(&j).unwrap_or(&j);
                let vi = *chosen.get(&i).unwrap_or(&i);
                chosen.insert(j, vi);
                emit(&mut out, vj)?;
            }
            return Ok(());
        }
        let mut idx: Vec<u64> = (0..total).collect();
        for i in 0..want as usize {
            let j = i + rnd(&mut st, (idx.len() - i) as u64) as usize;
            idx.swap(i, j);
            emit(&mut out, idx[i])?;
        }
        Ok(())
    })();
    let r = r.and_then(|_| out.flush().map_err(Fail::W));
    drop(out);
    let _ = ctx.stderr.write_all(&ebuf);
    finish(r, ctx.stderr, prog, 0)
}

// ---------------------------------------------------------------------------
// column
// ---------------------------------------------------------------------------

const COLUMN_USAGE: &str = "\
Usage: column [options] [<file>...]
Columnate lists.

  -t, --table              create a table
  -s, --separator <string> possible table delimiters
  -o, --output-separator <string>  columns separator for table output (default is two spaces)
  -c, --output-width <width>       width of output in number of characters
  -x, --fillrows           fill rows before columns
  -R, --table-right <columns>  right align text in these columns
";

fn disp_width(s: &[u8]) -> usize {
    // Count UTF-8 code points (continuation bytes don't advance).
    s.iter().filter(|&&c| (c & 0xC0) != 0x80).count()
}

pub fn column(args: &[String], ctx: &mut Ctx) -> i32 {
    const LONG: &[LongOpt] = &[
        lo("table", HasArg::No, 't'),
        lo("separator", HasArg::Req, 's'),
        lo("output-separator", HasArg::Req, 'o'),
        lo("output-width", HasArg::Req, 'c'),
        lo("columns", HasArg::Req, 'c'),
        lo("fillrows", HasArg::No, 'x'),
        lo("table-right", HasArg::Req, 'R'),
        lo("table-noextreme", HasArg::Req, 'E'),
        lo("table-columns", HasArg::Req, 'N'),
        lo("keep-empty-lines", HasArg::No, 'L'),
    ];
    let prog = "column";
    let mut table = false;
    let mut seps: Option<Vec<u8>> = None;
    let mut osep: Vec<u8> = b"  ".to_vec();
    let mut width: Option<usize> = None;
    let mut fillrows = false;
    let mut right: Vec<usize> = Vec::new();
    let mut keep_empty = false;
    let mut g = Getopt::new(args, "ts:o:c:xR:E:N:Lne", LONG);
    getopt_loop!(g, ctx, prog, 1, |c, v| {
        match c {
            't' => table = true,
            's' => seps = Some(unescape_list(&v).concat()),
            'o' => osep = unescape_list(&v).concat(),
            'c' => match v.trim().parse::<usize>() {
                Ok(n) => width = Some(n),
                Err(_) => {
                    err(ctx.stderr, prog, format!("invalid columns argument: '{v}'"));
                    return 1;
                }
            },
            'x' => fillrows = true,
            'R' => {
                for p in v.split(',') {
                    if let Ok(n) = p.trim().parse::<usize>() {
                        if n > 0 {
                            right.push(n - 1);
                        }
                    }
                }
            }
            'L' => keep_empty = true,
            'E' | 'N' | 'n' | 'e' => {}
            HELP => return common::help(ctx.stdout, COLUMN_USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    });
    let mut files = g.operands();
    if files.is_empty() {
        files.push("-".into());
    }
    let mut data: Vec<u8> = Vec::new();
    let mut status = 0;
    for f in &files {
        match common::read_input(&mut *ctx.stdin, ctx.cwd, f) {
            Ok(d) => {
                data.extend_from_slice(&d);
                if !data.is_empty() && data.last() != Some(&b'\n') {
                    data.push(b'\n');
                }
            }
            Err(e) => {
                common::file_err(ctx.stderr, prog, f, &e);
                status = 1;
            }
        }
    }
    let width = width.unwrap_or_else(|| if ctx.stdout_tty { ctx.host.term_width().unwrap_or(80) } else { 80 });
    let lines: Vec<&[u8]> = common::split_records(&data, b'\n')
        .into_iter()
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
        .collect();
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    let r: io::Result<()> = (|| {
        if table {
            let is_sep = |c: u8| match &seps {
                Some(s) => s.contains(&c),
                None => c == b' ' || c == b'\t',
            };
            let mut rows: Vec<Option<Vec<&[u8]>>> = Vec::new();
            for l in &lines {
                if l.is_empty() {
                    if keep_empty {
                        rows.push(None);
                    }
                    continue;
                }
                let cells: Vec<&[u8]> = l.split(|&c| is_sep(c)).filter(|c| !c.is_empty()).collect();
                rows.push(Some(cells));
            }
            let ncols = rows.iter().flatten().map(|r| r.len()).max().unwrap_or(0);
            let mut w = vec![0usize; ncols];
            for r in rows.iter().flatten() {
                for (i, c) in r.iter().enumerate() {
                    w[i] = w[i].max(disp_width(c));
                }
            }
            for r in &rows {
                let Some(r) = r else {
                    out.write_all(b"\n")?;
                    continue;
                };
                for (i, c) in r.iter().enumerate() {
                    let last = i + 1 == r.len();
                    let pad = w[i] - disp_width(c);
                    if right.contains(&i) {
                        out.write_all(&b" ".repeat(pad))?;
                        out.write_all(c)?;
                    } else {
                        out.write_all(c)?;
                        if !last {
                            out.write_all(&b" ".repeat(pad))?;
                        }
                    }
                    if !last {
                        out.write_all(&osep)?;
                    }
                }
                out.write_all(b"\n")?;
            }
            return Ok(());
        }
        let items: Vec<&[u8]> = lines.iter().copied().filter(|l| !l.is_empty()).collect();
        if items.is_empty() {
            return Ok(());
        }
        let maxlen = items.iter().map(|l| disp_width(l)).max().unwrap_or(0);
        let maxlength = (maxlen + 8) & !7;
        if maxlength > width {
            for it in &items {
                out.write_all(it)?;
                out.write_all(b"\n")?;
            }
            return Ok(());
        }
        let numcols = (width / maxlength).max(1);
        let tabs_to = |out: &mut dyn Write, chcnt: &mut usize, endcol: usize| -> io::Result<()> {
            loop {
                let cnt = (*chcnt + 8) & !7;
                if cnt > endcol {
                    break;
                }
                out.write_all(b"\t")?;
                *chcnt = cnt;
            }
            Ok(())
        };
        if fillrows {
            let mut chcnt = 0usize;
            let mut col = 0usize;
            let mut endcol = maxlength;
            for it in &items {
                out.write_all(it)?;
                chcnt += disp_width(it);
                col += 1;
                if col == numcols {
                    chcnt = 0;
                    col = 0;
                    endcol = maxlength;
                    out.write_all(b"\n")?;
                    continue;
                }
                tabs_to(&mut out, &mut chcnt, endcol)?;
                endcol += maxlength;
            }
            if chcnt > 0 || col > 0 {
                out.write_all(b"\n")?;
            }
        } else {
            let numrows = items.len().div_ceil(numcols);
            for row in 0..numrows {
                let mut endcol = maxlength;
                let mut chcnt = 0usize;
                let mut base = row;
                for _ in 0..numcols {
                    out.write_all(items[base])?;
                    chcnt += disp_width(items[base]);
                    base += numrows;
                    if base >= items.len() {
                        break;
                    }
                    tabs_to(&mut out, &mut chcnt, endcol)?;
                    endcol += maxlength;
                }
                out.write_all(b"\n")?;
            }
        }
        Ok(())
    })();
    let r = r.and_then(|_| out.flush());
    match r {
        Ok(()) => status,
        Err(e) => write_failed(ctx.stderr, prog, &e),
    }
}

// ---------------------------------------------------------------------------
// tsort
// ---------------------------------------------------------------------------

const TSORT_USAGE: &str = "\
Usage: tsort [OPTION] [FILE]
Write totally ordered list consistent with the partial ordering in FILE.
";

pub fn tsort(args: &[String], ctx: &mut Ctx) -> i32 {
    let prog = "tsort";
    let mut g = Getopt::new(args, "", &[]);
    getopt_loop!(g, ctx, prog, 1, |c, v| {
        match c {
            HELP => return common::help(ctx.stdout, TSORT_USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    });
    let ops = g.operands();
    if ops.len() > 1 {
        usage_err(ctx.stderr, prog, format!("extra operand {}", squote(&ops[1])));
        return 1;
    }
    let name = ops.first().map(|s| s.as_str()).unwrap_or("-");
    let data = match common::read_input(&mut *ctx.stdin, ctx.cwd, name) {
        Ok(d) => d,
        Err(e) => {
            common::file_err(ctx.stderr, prog, name, &e);
            return 1;
        }
    };
    let toks: Vec<&[u8]> = data.split(|c| c.is_ascii_whitespace()).filter(|t| !t.is_empty()).collect();
    if toks.len() % 2 == 1 {
        err(ctx.stderr, prog, format!("{name}: input contains an odd number of tokens"));
        return 1;
    }
    let mut ids: std::collections::HashMap<&[u8], usize> = std::collections::HashMap::new();
    let mut names: Vec<&[u8]> = Vec::new();
    let mut intern = Vec::with_capacity(toks.len());
    for t in &toks {
        let n = names.len();
        let i = *ids.entry(t).or_insert(n);
        if i == n {
            names.push(t);
        }
        intern.push(i);
    }
    let n = names.len();
    let mut succ: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];
    for p in intern.chunks(2) {
        let (a, b) = (p[0], p[1]);
        if a != b {
            succ[a].push(b);
            indeg[b] += 1;
        }
    }
    // Initial zero-indegree nodes in sorted order (GNU walks a sorted tree).
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&x, &y| names[x].cmp(names[y]));
    let mut queue: std::collections::VecDeque<usize> = order.iter().copied().filter(|&i| indeg[i] == 0).collect();
    let mut done = vec![false; n];
    let mut remaining = n;
    let mut status = 0;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    let r: io::Result<()> = (|| {
        while remaining > 0 {
            while let Some(v) = queue.pop_front() {
                if done[v] {
                    continue;
                }
                done[v] = true;
                remaining -= 1;
                out.write_all(names[v])?;
                out.write_all(b"\n")?;
                for &s in succ[v].iter().rev() {
                    if !done[s] {
                        indeg[s] -= 1;
                        if indeg[s] == 0 {
                            queue.push_back(s);
                        }
                    }
                }
            }
            if remaining == 0 {
                break;
            }
            // Loop: find a cycle starting from the first remaining node.
            status = 1;
            let start = *order.iter().find(|&&i| !done[i]).unwrap_or(&0);
            let mut path = vec![start];
            let mut seen = vec![usize::MAX; n];
            seen[start] = 0;
            let mut cur = start;
            let cycle_from;
            loop {
                let next = succ[cur].iter().copied().find(|&s| !done[s]);
                match next {
                    Some(s) if seen[s] != usize::MAX => {
                        cycle_from = seen[s];
                        break;
                    }
                    Some(s) => {
                        seen[s] = path.len();
                        path.push(s);
                        cur = s;
                    }
                    None => {
                        cycle_from = path.len() - 1;
                        break;
                    }
                }
            }
            let _ = writeln!(ctx.stderr, "tsort: {name}: input contains a loop:");
            for &v in &path[cycle_from..] {
                let _ = writeln!(ctx.stderr, "tsort: {}", String::from_utf8_lossy(names[v]));
            }
            // Break the loop by releasing the first node of the cycle.
            let v = path[cycle_from];
            indeg[v] = 0;
            queue.push_back(v);
        }
        Ok(())
    })();
    let r = r.and_then(|_| out.flush());
    match r {
        Ok(()) => status,
        Err(e) => write_failed(ctx.stderr, prog, &e),
    }
}

// ---------------------------------------------------------------------------
// numfmt
// ---------------------------------------------------------------------------

const NUMFMT_USAGE: &str = "\
Usage: numfmt [OPTION]... [NUMBER]...
Reformat NUMBER(s), or the numbers from standard input if none are specified.

      --debug          print warnings about invalid input
  -d, --delimiter=X    use X instead of whitespace for field delimiter
      --field=FIELDS   replace the numbers in these input fields (default=1)
      --format=FORMAT  use printf style floating-point FORMAT
      --from=UNIT      auto-scale input numbers to UNITs; default is 'none'
      --from-unit=N    specify the input unit size (instead of the default 1)
      --grouping       use locale-defined grouping of digits
      --header[=N]     print (without converting) the first N header lines
      --invalid=MODE   failure mode for invalid numbers: abort, fail, warn, ignore
      --padding=N      pad the output to N characters
      --round=METHOD   use METHOD for rounding when scaling: up, down,
                         from-zero (default), towards-zero, nearest
      --suffix=SUFFIX  add SUFFIX to output numbers
      --to=UNIT        auto-scale output numbers to UNITs
      --to-unit=N      the output unit size (instead of the default 1)
  -z, --zero-terminated    line delimiter is NUL, not newline

UNIT options: none, auto, si, iec, iec-i
";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scale {
    None,
    Auto,
    Si,
    Iec,
    IecI,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Round {
    Up,
    Down,
    FromZero,
    TowardsZero,
    Nearest,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Invalid {
    Abort,
    Fail,
    Warn,
    Ignore,
}

struct NumFmt {
    from: Scale,
    to: Scale,
    from_unit: f64,
    to_unit: f64,
    suffix: Option<String>,
    padding: i64,
    round: Round,
    fmt: Option<(String, String, bool, bool, Option<usize>, Option<usize>)>,
}

fn do_round(v: f64, r: Round) -> f64 {
    match r {
        Round::Up => v.ceil(),
        Round::Down => v.floor(),
        Round::FromZero => {
            if v < 0.0 {
                v.floor()
            } else {
                v.ceil()
            }
        }
        Round::TowardsZero => v.trunc(),
        Round::Nearest => v.round(),
    }
}

impl NumFmt {
    /// Parse a number with optional unit suffix. Err(message).
    fn parse(&self, tok: &str) -> Result<(f64, usize), String> {
        let mut s = tok.trim_start();
        if let Some(suf) = &self.suffix {
            if let Some(t) = s.strip_suffix(suf.as_str()) {
                s = t;
            }
        }
        let b = s.as_bytes();
        let mut i = 0;
        if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
            i += 1;
        }
        let ds = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let mut prec = 0;
        if i < b.len() && b[i] == b'.' {
            i += 1;
            let fs = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            prec = i - fs;
        }
        if i == ds || (i == ds + 1 && b[ds] == b'.') {
            return Err(format!("invalid number: {}", squote(tok)));
        }
        let mut v: f64 = s[..i].parse().map_err(|_| format!("invalid number: {}", squote(tok)))?;
        let rest = &s[i..];
        if !rest.is_empty() {
            let rb = rest.as_bytes();
            let pow = match rb[0].to_ascii_uppercase() {
                b'K' => 1,
                b'M' => 2,
                b'G' => 3,
                b'T' => 4,
                b'P' => 5,
                b'E' => 6,
                b'Z' => 7,
                b'Y' => 8,
                _ => 0,
            };
            if pow == 0 {
                return Err(format!("invalid suffix in input: {}", squote(tok)));
            }
            if self.from == Scale::None {
                return Err(format!("rejecting suffix in input: {} (consider using --from)", squote(tok)));
            }
            let has_i = rb.len() >= 2 && rb[1] == b'i';
            let extra = if has_i { 2 } else { 1 };
            if rb.len() > extra {
                return Err(format!("invalid suffix in input: {}", squote(tok)));
            }
            let base: f64 = match self.from {
                Scale::Si => 1000.0,
                Scale::Iec => 1024.0,
                Scale::IecI => {
                    if !has_i {
                        return Err(format!("missing 'i' suffix in input: {} (e.g. Ki/Mi/Gi)", squote(tok)));
                    }
                    1024.0
                }
                Scale::Auto => {
                    if has_i {
                        1024.0
                    } else {
                        1000.0
                    }
                }
                Scale::None => 1.0,
            };
            if has_i && self.from == Scale::Si {
                return Err(format!("invalid suffix in input: {}", squote(tok)));
            }
            v *= base.powi(pow);
            // GNU ignores the input precision once a suffix scaled it.
            prec = 0;
        }
        Ok((v * self.from_unit, prec))
    }

    fn format(&self, v: f64, in_prec: usize) -> String {
        let v = v / self.to_unit;
        let user_prec = self.fmt.as_ref().and_then(|f| f.5);
        let mut s = match self.to {
            Scale::None | Scale::Auto => {
                let p = user_prec.unwrap_or(in_prec);
                if p == 0 {
                    format!("{}", do_round(v, self.round) as i128)
                } else {
                    let m = 10f64.powi(p as i32);
                    format!("{:.*}", p, do_round(v * m, self.round) / m)
                }
            }
            _ => {
                let base: f64 = if self.to == Scale::Si { 1000.0 } else { 1024.0 };
                let units = ['K', 'M', 'G', 'T', 'P', 'E', 'Z', 'Y'];
                let neg = v < 0.0;
                let mut a = v.abs();
                let mut pow = 0usize;
                while a >= base && pow < units.len() {
                    a /= base;
                    pow += 1;
                }
                let mut txt;
                loop {
                    let p = user_prec.unwrap_or(if pow > 0 && a < 10.0 { 1 } else { 0 });
                    let m = 10f64.powi(p as i32);
                    let signed = if neg { -a } else { a };
                    let r = do_round(signed * m, self.round) / m;
                    if r.abs() >= base && pow < units.len() {
                        a = r.abs() / base;
                        pow += 1;
                        continue;
                    }
                    txt = format!("{:.*}", p, r);
                    if pow > 0 && user_prec.is_none() && p == 1 && r.abs() >= 10.0 {
                        txt = format!("{:.0}", r);
                    }
                    break;
                }
                if pow > 0 {
                    txt.push(units[pow - 1]);
                    if self.to == Scale::IecI {
                        txt.push('i');
                    }
                }
                txt
            }
        };
        if let Some(suf) = &self.suffix {
            s.push_str(suf);
        }
        if let Some((pre, post, zero, left, width, _)) = &self.fmt {
            if let Some(w) = width {
                let len = s.chars().count();
                if len < *w {
                    let fill = w - len;
                    if *left {
                        s.push_str(&" ".repeat(fill));
                    } else if *zero {
                        let (sign, digits) = if let Some(d) = s.strip_prefix('-') { ("-", d.to_string()) } else { ("", s.clone()) };
                        s = format!("{sign}{}{digits}", "0".repeat(fill));
                    } else {
                        s = format!("{}{s}", " ".repeat(fill));
                    }
                }
            }
            s = format!("{pre}{s}{post}");
        }
        if self.padding != 0 {
            let w = self.padding.unsigned_abs() as usize;
            let len = s.chars().count();
            if len < w {
                if self.padding > 0 {
                    s = format!("{}{s}", " ".repeat(w - len));
                } else {
                    s.push_str(&" ".repeat(w - len));
                }
            }
        }
        s
    }
}

fn parse_numfmt_format(f: &str) -> Result<(String, String, bool, bool, Option<usize>, Option<usize>), String> {
    let bad = || format!("invalid format {}", squote(f));
    let b = f.as_bytes();
    let mut i = 0;
    let mut pre = String::new();
    while i < b.len() {
        if b[i] == b'%' {
            if i + 1 < b.len() && b[i + 1] == b'%' {
                pre.push('%');
                i += 2;
                continue;
            }
            break;
        }
        pre.push(b[i] as char);
        i += 1;
    }
    if i >= b.len() {
        return Err(format!("format {} has no % directive", squote(f)));
    }
    i += 1;
    let (mut zero, mut left) = (false, false);
    while i < b.len() && matches!(b[i], b'0' | b'-' | b'\'' | b' ' | b'+') {
        match b[i] {
            b'0' => zero = true,
            b'-' => left = true,
            _ => {}
        }
        i += 1;
    }
    let ws = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let width = if i > ws { f[ws..i].parse().ok() } else { None };
    let mut prec = None;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let ps = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        prec = Some(f[ps..i].parse().unwrap_or(0));
    }
    if i >= b.len() || b[i] != b'f' {
        return Err(bad());
    }
    i += 1;
    let post = f[i..].replace("%%", "%");
    if post.contains('%') {
        return Err(format!("format {} has too many % directives", squote(f)));
    }
    Ok((pre, post, zero, left, width, prec))
}

pub fn numfmt(args: &[String], ctx: &mut Ctx) -> i32 {
    const L_DEBUG: char = '\u{E250}';
    const L_FIELD: char = '\u{E251}';
    const L_FORMAT: char = '\u{E252}';
    const L_FROM: char = '\u{E253}';
    const L_FROMU: char = '\u{E254}';
    const L_GROUP: char = '\u{E255}';
    const L_HEADER: char = '\u{E256}';
    const L_INVALID: char = '\u{E257}';
    const L_PAD: char = '\u{E258}';
    const L_ROUND: char = '\u{E259}';
    const L_SUFFIX: char = '\u{E25A}';
    const L_TO: char = '\u{E25B}';
    const L_TOU: char = '\u{E25C}';
    const LONG: &[LongOpt] = &[
        lo("debug", HasArg::No, L_DEBUG),
        lo("delimiter", HasArg::Req, 'd'),
        lo("field", HasArg::Req, L_FIELD),
        lo("format", HasArg::Req, L_FORMAT),
        lo("from", HasArg::Req, L_FROM),
        lo("from-unit", HasArg::Req, L_FROMU),
        lo("grouping", HasArg::No, L_GROUP),
        lo("header", HasArg::Opt, L_HEADER),
        lo("invalid", HasArg::Req, L_INVALID),
        lo("padding", HasArg::Req, L_PAD),
        lo("round", HasArg::Req, L_ROUND),
        lo("suffix", HasArg::Req, L_SUFFIX),
        lo("to", HasArg::Req, L_TO),
        lo("to-unit", HasArg::Req, L_TOU),
        lo("zero-terminated", HasArg::No, 'z'),
    ];
    let prog = "numfmt";
    let mut nf = NumFmt {
        from: Scale::None,
        to: Scale::None,
        from_unit: 1.0,
        to_unit: 1.0,
        suffix: None,
        padding: 0,
        round: Round::FromZero,
        fmt: None,
    };
    let mut delim: Option<u8> = None;
    let mut fields: Vec<(usize, usize)> = vec![(1, 1)];
    let mut header = 0usize;
    let mut invalid = Invalid::Abort;
    let mut eol = b'\n';
    let scale = |v: &str, allow_auto: bool| -> Option<Scale> {
        Some(match v {
            "none" => Scale::None,
            "auto" if allow_auto => Scale::Auto,
            "si" => Scale::Si,
            "iec" => Scale::Iec,
            "iec-i" => Scale::IecI,
            _ => return None,
        })
    };
    let unit = |v: &str| -> Option<f64> {
        let t = v.trim();
        if let Ok(n) = t.parse::<f64>() {
            return if n > 0.0 { Some(n) } else { None };
        }
        common::parse_size(t).filter(|&n| n > 0).map(|n| n as f64)
    };
    let mut g = Getopt::new(args, "d:z", LONG);
    getopt_loop!(g, ctx, prog, 1, |c, v| {
        let bad = |what: &str, v: &str, ctx: &mut Ctx| {
            usage_err(ctx.stderr, prog, format!("invalid argument {} for '--{what}'", squote(v)));
        };
        match c {
            'd' => {
                if v.len() != 1 {
                    err(ctx.stderr, prog, "the delimiter must be a single character");
                    return 1;
                }
                delim = Some(v.as_bytes()[0]);
            }
            'z' => eol = 0,
            L_DEBUG | L_GROUP => {}
            L_FIELD => {
                if v == "-" {
                    fields = vec![(1, usize::MAX)];
                } else {
                    match parse_ranges(&v, true) {
                        Ok(r) => fields = r,
                        Err(e) => {
                            err(ctx.stderr, prog, e);
                            return 1;
                        }
                    }
                }
            }
            L_FORMAT => match parse_numfmt_format(&v) {
                Ok(f) => nf.fmt = Some(f),
                Err(e) => {
                    err(ctx.stderr, prog, e);
                    return 1;
                }
            },
            L_FROM => match scale(&v, true) {
                Some(s) => nf.from = s,
                None => {
                    bad("from", &v, ctx);
                    return 1;
                }
            },
            L_TO => match scale(&v, false) {
                Some(s) => nf.to = s,
                None => {
                    bad("to", &v, ctx);
                    return 1;
                }
            },
            L_FROMU | L_TOU => match unit(&v) {
                Some(u) => {
                    if c == L_FROMU {
                        nf.from_unit = u
                    } else {
                        nf.to_unit = u
                    }
                }
                None => {
                    err(ctx.stderr, prog, format!("invalid unit size: {}", squote(&v)));
                    return 1;
                }
            },
            L_HEADER => {
                header = if v.is_empty() {
                    1
                } else {
                    match v.parse::<usize>() {
                        Ok(n) if n > 0 => n,
                        _ => {
                            err(ctx.stderr, prog, format!("invalid header value {}", squote(&v)));
                            return 1;
                        }
                    }
                }
            }
            L_INVALID => {
                invalid = match v.as_str() {
                    "abort" => Invalid::Abort,
                    "fail" => Invalid::Fail,
                    "warn" => Invalid::Warn,
                    "ignore" => Invalid::Ignore,
                    _ => {
                        bad("invalid", &v, ctx);
                        return 1;
                    }
                }
            }
            L_PAD => match v.trim().parse::<i64>() {
                Ok(n) if n != 0 => nf.padding = n,
                _ => {
                    err(ctx.stderr, prog, format!("invalid padding value {}", squote(&v)));
                    return 1;
                }
            },
            L_ROUND => {
                nf.round = match v.as_str() {
                    "up" => Round::Up,
                    "down" => Round::Down,
                    "from-zero" => Round::FromZero,
                    "towards-zero" => Round::TowardsZero,
                    "nearest" => Round::Nearest,
                    _ => {
                        bad("round", &v, ctx);
                        return 1;
                    }
                }
            }
            L_SUFFIX => nf.suffix = Some(v),
            HELP => return common::help(ctx.stdout, NUMFMT_USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    });
    let ops = g.operands();
    let mut status = 0;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    // Convert one token; Ok(Some(text)) converted, Ok(None) keep original.
    let mut convert = |tok: &str, stderr: &mut dyn Write| -> Result<Option<String>, i32> {
        match nf.parse(tok) {
            Ok((v, p)) => Ok(Some(nf.format(v, p))),
            Err(m) => match invalid {
                Invalid::Abort => {
                    err(stderr, prog, m);
                    Err(2)
                }
                Invalid::Fail => {
                    err(stderr, prog, m);
                    status = 2;
                    Ok(None)
                }
                Invalid::Warn => {
                    err(stderr, prog, m);
                    Ok(None)
                }
                Invalid::Ignore => Ok(None),
            },
        }
    };
    let in_fields = |n: usize| fields.iter().any(|&(a, b)| a <= n && n <= b);
    let r: Result<(), Fail> = (|| {
        let mut process_line = |line: &[u8], out: &mut dyn Write, stderr: &mut dyn Write| -> Result<(), Fail> {
            let text = String::from_utf8_lossy(line);
            let mut res = String::with_capacity(text.len() + 8);
            match delim {
                Some(d) => {
                    let d = d as char;
                    for (k, f) in text.split(d).enumerate() {
                        if k > 0 {
                            res.push(d);
                        }
                        if in_fields(k + 1) {
                            match convert(f, stderr) {
                                Ok(Some(s)) => res.push_str(&s),
                                Ok(None) => res.push_str(f),
                                Err(c) => return Err(Fail::Code(c)),
                            }
                        } else {
                            res.push_str(f);
                        }
                    }
                }
                None => {
                    // Fields are (leading whitespace, token) pairs.
                    let tb = text.as_bytes();
                    let mut i = 0;
                    let mut k = 0;
                    while i < tb.len() {
                        let ws = i;
                        while i < tb.len() && (tb[i] == b' ' || tb[i] == b'\t') {
                            i += 1;
                        }
                        let ts = i;
                        while i < tb.len() && tb[i] != b' ' && tb[i] != b'\t' {
                            i += 1;
                        }
                        if ts == i {
                            res.push_str(&text[ws..i]);
                            break;
                        }
                        k += 1;
                        let tok = &text[ts..i];
                        if in_fields(k) {
                            match convert(tok, stderr) {
                                Ok(Some(s)) => {
                                    // Keep right alignment within the original field width.
                                    let orig = i - ws;
                                    if k > 1 || ts > ws {
                                        let lead = orig.saturating_sub(s.chars().count()).max(if ts > ws { 1 } else { 0 });
                                        res.push_str(&" ".repeat(if ts > ws { lead } else { 0 }));
                                    }
                                    res.push_str(&s);
                                }
                                Ok(None) => res.push_str(&text[ws..i]),
                                Err(c) => return Err(Fail::Code(c)),
                            }
                        } else {
                            res.push_str(&text[ws..i]);
                        }
                    }
                }
            }
            out.write_all(res.as_bytes())?;
            out.write_all(&[eol])?;
            Ok(())
        };
        if !ops.is_empty() {
            if header > 0 {
                err(ctx.stderr, prog, "--header ignored with command-line input");
            }
            for o in &ops {
                match convert(o, ctx.stderr) {
                    Ok(Some(s)) => {
                        out.write_all(s.as_bytes())?;
                        out.write_all(&[eol])?;
                    }
                    Ok(None) => {
                        out.write_all(o.as_bytes())?;
                        out.write_all(&[eol])?;
                    }
                    Err(c) => return Err(Fail::Code(c)),
                }
            }
            return Ok(());
        }
        let mut lr = LineReader::with_delim(&mut *ctx.stdin, eol);
        let mut n = 0usize;
        loop {
            let line = match lr.next_line() {
                Ok(Some(l)) => chomp(l, eol),
                Ok(None) => return Ok(()),
                Err(e) => {
                    err(ctx.stderr, prog, format!("read error: {}", qcore::strerror(&e)));
                    return Err(Fail::Code(2));
                }
            };
            n += 1;
            if n <= header {
                out.write_all(line)?;
                out.write_all(&[eol])?;
                continue;
            }
            process_line(line, &mut out, ctx.stderr)?;
        }
    })();
    let r = r.and_then(|_| out.flush().map_err(Fail::W));
    finish(r, ctx.stderr, prog, status)
}

// ---------------------------------------------------------------------------
// split
// ---------------------------------------------------------------------------

const SPLIT_USAGE: &str = "\
Usage: split [OPTION]... [FILE [PREFIX]]
Output pieces of FILE to PREFIXaa, PREFIXab, ...;
default size is 1000 lines, and default PREFIX is 'x'.

  -a, --suffix-length=N   generate suffixes of length N (default 2)
      --additional-suffix=SUFFIX  append an additional SUFFIX to file names
  -b, --bytes=SIZE        put SIZE bytes per output file
  -C, --line-bytes=SIZE   put at most SIZE bytes of records per output file
  -d                      use numeric suffixes starting at 0, not alphabetic
      --numeric-suffixes[=FROM]  same as -d, but allow setting the start value
  -x                      use hex suffixes starting at 0, not alphabetic
      --hex-suffixes[=FROM]  same as -x, but allow setting the start value
  -e, --elide-empty-files  do not generate empty output files with '-n'
  -l, --lines=NUMBER      put NUMBER lines/records per output file
  -n, --number=CHUNKS     generate CHUNKS output files (N or l/N)
  -t, --separator=SEP     use SEP instead of newline as the record separator
      --verbose           print a diagnostic just before each output file is opened
";

struct Namer {
    prefix: String,
    addsuf: String,
    alphabet: &'static [u8],
    digits: Vec<usize>,
    /// Number of leading alphabet-last chars added by auto-widening.
    widen_prefix: usize,
    fixed: bool,
    started: bool,
}

impl Namer {
    fn next(&mut self) -> Option<String> {
        if self.started {
            let base = self.alphabet.len();
            let mut i = self.digits.len();
            loop {
                if i == 0 {
                    return None;
                }
                i -= 1;
                self.digits[i] += 1;
                if self.digits[i] < base {
                    break;
                }
                self.digits[i] = 0;
            }
            if !self.fixed && self.digits[0] == base - 1 && self.digits[1..].iter().all(|&d| d == 0) {
                // Widen: "yz" → "zaaa".
                self.widen_prefix += 1;
                let n = self.digits.len() + 1;
                self.digits = vec![0; n];
            }
        }
        self.started = true;
        let mut s = self.prefix.clone();
        let last = self.alphabet[self.alphabet.len() - 1] as char;
        for _ in 0..self.widen_prefix {
            s.push(last);
        }
        for &d in &self.digits {
            s.push(self.alphabet[d] as char);
        }
        s.push_str(&self.addsuf);
        Some(s)
    }
}

pub fn split(args: &[String], ctx: &mut Ctx) -> i32 {
    const L_ADD: char = '\u{E260}';
    const L_NUM: char = '\u{E261}';
    const L_HEX: char = '\u{E262}';
    const L_VERBOSE: char = '\u{E263}';
    const L_FILTER: char = '\u{E264}';
    const LONG: &[LongOpt] = &[
        lo("suffix-length", HasArg::Req, 'a'),
        lo("additional-suffix", HasArg::Req, L_ADD),
        lo("bytes", HasArg::Req, 'b'),
        lo("line-bytes", HasArg::Req, 'C'),
        lo("numeric-suffixes", HasArg::Opt, L_NUM),
        lo("hex-suffixes", HasArg::Opt, L_HEX),
        lo("elide-empty-files", HasArg::No, 'e'),
        lo("lines", HasArg::Req, 'l'),
        lo("number", HasArg::Req, 'n'),
        lo("separator", HasArg::Req, 't'),
        lo("unbuffered", HasArg::No, 'u'),
        lo("verbose", HasArg::No, L_VERBOSE),
        lo("filter", HasArg::Req, L_FILTER),
    ];
    #[derive(PartialEq)]
    enum M {
        Lines(u64),
        Bytes(u64),
        LineBytes(u64),
        Chunks(u64, bool),
    }
    let prog = "split";
    let mut mode = M::Lines(1000);
    let mut suflen: Option<usize> = None;
    let mut addsuf = String::new();
    let mut alphabet: &'static [u8] = b"abcdefghijklmnopqrstuvwxyz";
    let mut start: Option<u64> = None;
    let mut elide = false;
    let mut verbose = false;
    let mut sep = b'\n';
    // Legacy -NUM.
    let mut args2: Vec<String> = Vec::with_capacity(args.len());
    for (i, a) in args.iter().enumerate() {
        if i > 0 && a.len() > 1 && a.starts_with('-') && a[1..].bytes().all(|c| c.is_ascii_digit()) {
            args2.push(format!("-l{}", &a[1..]));
        } else {
            args2.push(a.clone());
        }
    }
    let mut g = Getopt::new(&args2, "a:b:C:dxel:n:t:u", LONG);
    getopt_loop!(g, ctx, prog, 1, |c, v| {
        match c {
            'a' => match v.parse::<usize>() {
                Ok(n) if n > 0 => suflen = Some(n),
                _ => {
                    err(ctx.stderr, prog, format!("invalid suffix length: {}", squote(&v)));
                    return 1;
                }
            },
            L_ADD => {
                if v.contains('/') || v.contains('\\') {
                    err(ctx.stderr, prog, format!("invalid suffix {}, contains directory separator", squote(&v)));
                    return 1;
                }
                addsuf = v;
            }
            'b' | 'C' | 'l' => {
                let n = if c == 'l' { v.parse::<u64>().ok() } else { common::parse_size(&v) };
                match n {
                    Some(n) if n > 0 => {
                        mode = match c {
                            'b' => M::Bytes(n),
                            'C' => M::LineBytes(n),
                            _ => M::Lines(n),
                        }
                    }
                    _ => {
                        let what = match c {
                            'l' => "number of lines",
                            _ => "number of bytes",
                        };
                        err(ctx.stderr, prog, format!("invalid {what}: {}", squote(&v)));
                        return 1;
                    }
                }
            }
            'n' => {
                let (by_line, num) = match v.strip_prefix("l/") {
                    Some(r) => (true, r),
                    None => (false, v.as_str()),
                };
                match num.parse::<u64>() {
                    Ok(n) if n > 0 => mode = M::Chunks(n, by_line),
                    _ => {
                        err(ctx.stderr, prog, format!("invalid number of chunks: {}", squote(&v)));
                        return 1;
                    }
                }
            }
            'd' | 'x' | L_NUM | L_HEX => {
                alphabet = if c == 'd' || c == L_NUM { b"0123456789" } else { b"0123456789abcdef" };
                if !v.is_empty() {
                    let radix = if alphabet.len() == 10 { 10 } else { 16 };
                    match u64::from_str_radix(&v, radix) {
                        Ok(n) => start = Some(n),
                        Err(_) => {
                            err(ctx.stderr, prog, format!("invalid start value for numerical suffix: {}", squote(&v)));
                            return 1;
                        }
                    }
                }
            }
            'e' => elide = true,
            'u' => {}
            't' => {
                let u = unescape_list(&v).concat();
                if u.len() != 1 && v != "\\0" {
                    err(ctx.stderr, prog, "multi-character separator");
                    return 1;
                }
                sep = u.first().copied().unwrap_or(0);
            }
            L_VERBOSE => verbose = true,
            L_FILTER => {
                err(ctx.stderr, prog, "--filter is not supported");
                return 1;
            }
            HELP => return common::help(ctx.stdout, SPLIT_USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    });
    let ops = g.operands();
    if ops.len() > 2 {
        usage_err(ctx.stderr, prog, format!("extra operand {}", squote(&ops[2])));
        return 1;
    }
    let inname = ops.first().map(|s| s.as_str()).unwrap_or("-");
    let prefix = ops.get(1).cloned().unwrap_or_else(|| "x".to_string());
    let base = alphabet.len();
    let mut len = suflen.unwrap_or(2);
    let fixed = suflen.is_some() || start.is_some() || matches!(mode, M::Chunks(..));
    if let M::Chunks(n, _) = mode {
        // Make sure there are enough suffixes.
        let mut cap = base as u64;
        let mut l = 1;
        while cap < n + start.unwrap_or(0) {
            cap = cap.saturating_mul(base as u64);
            l += 1;
        }
        if suflen.is_none() {
            len = len.max(l);
        } else if l > len {
            err(ctx.stderr, prog, "the suffix length needs to be at least ".to_string() + &l.to_string());
            return 1;
        }
    }
    let mut digits = vec![0usize; len];
    if let Some(mut s) = start {
        for d in digits.iter_mut().rev() {
            *d = (s % base as u64) as usize;
            s /= base as u64;
        }
        if s > 0 {
            err(ctx.stderr, prog, "numerical suffix start value is too large for the suffix length");
            return 1;
        }
    }
    let mut namer = Namer { prefix, addsuf, alphabet, digits, widen_prefix: 0, fixed, started: false };
    let data = match common::read_input(&mut *ctx.stdin, ctx.cwd, inname) {
        Ok(d) => d,
        Err(e) => {
            common::file_err(ctx.stderr, prog, inname, &e);
            return 1;
        }
    };
    // Compute pieces as byte ranges.
    let mut pieces: Vec<(usize, usize)> = Vec::new();
    match mode {
        M::Lines(n) => {
            let mut s = 0;
            while s < data.len() {
                let mut e = s;
                let mut k = 0;
                while k < n && e < data.len() {
                    e = match common::memchr(sep, &data[e..]) {
                        Some(p) => e + p + 1,
                        None => data.len(),
                    };
                    k += 1;
                }
                pieces.push((s, e));
                s = e;
            }
        }
        M::Bytes(n) => {
            let n = n.min(usize::MAX as u64) as usize;
            let mut s = 0;
            while s < data.len() {
                let e = s.saturating_add(n).min(data.len());
                pieces.push((s, e));
                s = e;
            }
        }
        M::LineBytes(n) => {
            let n = n.min(usize::MAX as u64) as usize;
            let mut s = 0;
            while s < data.len() {
                let limit = s.saturating_add(n).min(data.len());
                let e = if limit == data.len() {
                    limit
                } else {
                    match common::memrchr(sep, &data[s..limit]) {
                        Some(p) => s + p + 1,
                        None => limit,
                    }
                };
                pieces.push((s, e));
                s = e;
            }
        }
        M::Chunks(n, by_line) => {
            let total = data.len() as u64;
            let chunk = total / n;
            let mut s = 0usize;
            for k in 0..n {
                let mut e = if k + 1 == n { data.len() } else { ((k + 1) * chunk) as usize };
                if by_line && e < data.len() && e > 0 {
                    // Extend to the end of the line containing byte e-1.
                    e = match common::memchr(sep, &data[e - 1..]) {
                        Some(p) => e - 1 + p + 1,
                        None => data.len(),
                    };
                }
                let e = e.max(s);
                if !(elide && e == s) {
                    pieces.push((s, e));
                }
                s = e;
            }
        }
    }
    for (s, e) in pieces {
        if qcore::interrupted() {
            return 130;
        }
        let Some(name) = namer.next() else {
            err(ctx.stderr, prog, "output file suffixes exhausted");
            return 1;
        };
        if verbose {
            let _ = writeln!(ctx.stdout, "creating file {}", squote(&name));
        }
        let r = common::create_output(ctx.cwd, &name, false).and_then(|mut f| f.write_all(&data[s..e]));
        if let Err(er) = r {
            common::file_err(ctx.stderr, prog, &name, &er);
            return 1;
        }
    }
    0
}

// ---------------------------------------------------------------------------
// csplit
// ---------------------------------------------------------------------------

const CSPLIT_USAGE: &str = "\
Usage: csplit [OPTION]... FILE PATTERN...
Output pieces of FILE separated by PATTERN(s) to files 'xx00', 'xx01', ...,
and output byte counts of each piece to standard output.

  -b, --suffix-format=FORMAT  use sprintf FORMAT instead of %02d
  -f, --prefix=PREFIX        use PREFIX instead of 'xx'
  -k, --keep-files           do not remove output files on errors
  -n, --digits=DIGITS        use specified number of digits instead of 2
  -s, --quiet, --silent      do not print counts of output file sizes
  -z, --elide-empty-files    remove empty output files

Each PATTERN may be:
  INTEGER            copy up to but not including specified line number
  /REGEXP/[OFFSET]   copy up to but not including a matching line
  %REGEXP%[OFFSET]   skip to, but not including a matching line
  {INTEGER}          repeat the previous pattern specified number of times
  {*}                repeat the previous pattern as many times as possible
";

enum CPat {
    Line(usize),
    Re { re: qregex::Regex, skip: bool, offset: i64, text: String },
}

/// Format a csplit suffix with a printf-like `%[0-][width]d|x|X|o` spec.
fn csplit_suffix(fmt: &str, n: usize) -> String {
    let b = fmt.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 1 < b.len() {
            if b[i + 1] == b'%' {
                out.push('%');
                i += 2;
                continue;
            }
            let mut j = i + 1;
            let (mut zero, mut left) = (false, false);
            while j < b.len() && matches!(b[j], b'0' | b'-' | b'#' | b'\'' | b'+' | b' ') {
                if b[j] == b'0' {
                    zero = true;
                }
                if b[j] == b'-' {
                    left = true;
                }
                j += 1;
            }
            let ws = j;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let w: usize = fmt[ws..j].parse().unwrap_or(0);
            if j < b.len() {
                let body = match b[j] {
                    b'd' | b'i' | b'u' => n.to_string(),
                    b'x' => format!("{n:x}"),
                    b'X' => format!("{n:X}"),
                    b'o' => format!("{n:o}"),
                    _ => {
                        out.push_str(&fmt[i..=j]);
                        i = j + 1;
                        continue;
                    }
                };
                let pad = w.saturating_sub(body.len());
                if left {
                    out.push_str(&body);
                    out.push_str(&" ".repeat(pad));
                } else {
                    out.push_str(&(if zero { "0" } else { " " }).repeat(pad));
                    out.push_str(&body);
                }
                i = j + 1;
                continue;
            }
        }
        out.push(b[i] as char);
        i += 1;
    }
    out
}

pub fn csplit(args: &[String], ctx: &mut Ctx) -> i32 {
    const LONG: &[LongOpt] = &[
        lo("suffix-format", HasArg::Req, 'b'),
        lo("prefix", HasArg::Req, 'f'),
        lo("keep-files", HasArg::No, 'k'),
        lo("digits", HasArg::Req, 'n'),
        lo("quiet", HasArg::No, 's'),
        lo("silent", HasArg::No, 's'),
        lo("elide-empty-files", HasArg::No, 'z'),
        lo("suppress-matched", HasArg::No, 'S'),
    ];
    let prog = "csplit";
    let mut prefix = "xx".to_string();
    let mut sufmt: Option<String> = None;
    let mut digits = 2usize;
    let mut keep = false;
    let mut quiet = false;
    let mut elide = false;
    let mut suppress = false;
    let mut g = Getopt::new(args, "+b:f:kn:sqz", LONG);
    // csplit patterns may start with '-' only as offsets inside /re/-N, which
    // are attached; GNU still permutes options, so allow it.
    getopt_loop!(g, ctx, prog, 1, |c, v| {
        match c {
            'b' => sufmt = Some(v),
            'f' => prefix = v,
            'k' => keep = true,
            'n' => match v.parse::<usize>() {
                Ok(n) => digits = n,
                Err(_) => {
                    err(ctx.stderr, prog, format!("invalid number: {}", squote(&v)));
                    return 1;
                }
            },
            's' | 'q' => quiet = true,
            'z' => elide = true,
            'S' => suppress = true,
            HELP => return common::help(ctx.stdout, CSPLIT_USAGE),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    });
    let ops = g.operands();
    if ops.is_empty() {
        usage_err(ctx.stderr, prog, "missing operand");
        return 1;
    }
    if ops.len() < 2 {
        usage_err(ctx.stderr, prog, format!("missing operand after {}", squote(&ops[0])));
        return 1;
    }
    // Parse patterns into (pattern, repeat) where repeat: Some(n) or None=forever.
    let mut pats: Vec<(CPat, Option<usize>)> = Vec::new();
    for p in &ops[1..] {
        if let Some(inner) = p.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
            let Some(last) = pats.last_mut() else {
                err(ctx.stderr, prog, format!("{}: '}}' is required in repeat count", squote(p)));
                return 1;
            };
            if inner == "*" {
                last.1 = None;
            } else {
                match inner.parse::<usize>() {
                    Ok(n) => last.1 = Some(n),
                    Err(_) => {
                        err(ctx.stderr, prog, format!("{}: invalid repeat count", squote(p)));
                        return 1;
                    }
                }
            }
            continue;
        }
        let first = p.as_bytes().first().copied();
        if first == Some(b'/') || first == Some(b'%') {
            let d = first.unwrap_or(b'/') as char;
            let body = &p[1..];
            let Some(end) = body.rfind(d) else {
                err(ctx.stderr, prog, format!("{}: closing delimiter '{d}' missing", squote(p)));
                return 1;
            };
            let re_s = &body[..end];
            let off_s = &body[end + 1..];
            let offset = if off_s.is_empty() {
                0
            } else {
                match off_s.strip_prefix('+').unwrap_or(off_s).parse::<i64>() {
                    Ok(n) => n,
                    Err(_) => {
                        err(ctx.stderr, prog, format!("{}: integer expected after delimiter", squote(p)));
                        return 1;
                    }
                }
            };
            let re = match qregex::Regex::new(re_s, qregex::Syntax::Basic) {
                Ok(r) => r,
                Err(e) => {
                    err(ctx.stderr, prog, format!("{}: invalid regular expression: {}", squote(re_s), e));
                    return 1;
                }
            };
            pats.push((CPat::Re { re, skip: d == '%', offset, text: p.clone() }, Some(0)));
        } else {
            match p.parse::<usize>() {
                Ok(n) if n > 0 => pats.push((CPat::Line(n), Some(0))),
                _ => {
                    err(ctx.stderr, prog, format!("{}: invalid pattern", squote(p)));
                    return 1;
                }
            }
        }
    }
    let data = match common::read_input(&mut *ctx.stdin, ctx.cwd, &ops[0]) {
        Ok(d) => d,
        Err(e) => {
            common::file_err(ctx.stderr, prog, &ops[0], &e);
            return 1;
        }
    };
    // Line start offsets.
    let mut starts: Vec<usize> = Vec::new();
    {
        let mut s = 0;
        while s < data.len() {
            starts.push(s);
            s = match common::memchr(b'\n', &data[s..]) {
                Some(k) => s + k + 1,
                None => data.len(),
            };
        }
    }
    let nlines = starts.len();
    let off = |i: usize| -> usize { if i >= nlines { data.len() } else { starts[i] } };
    let line_text = |i: usize| -> &[u8] {
        let s = starts[i];
        let e = off(i + 1);
        let l = &data[s..e];
        l.strip_suffix(b"\n").unwrap_or(l)
    };
    let mut created: Vec<String> = Vec::new();
    let mut fileno = 0usize;
    let mut cur = 0usize;
    let mut search_from = 0usize;
    let mut sizes: Vec<usize> = Vec::new();
    let make_name = |n: usize| -> String {
        match &sufmt {
            Some(f) => format!("{prefix}{}", csplit_suffix(f, n)),
            None => format!("{prefix}{:0width$}", n, width = digits),
        }
    };
    // Write lines [a, b) to the next file.
    let mut emit = |a: usize, b: usize, created: &mut Vec<String>, sizes: &mut Vec<usize>, stderr: &mut dyn Write| -> Result<(), ()> {
        let (s, e) = (off(a), off(b.max(a)));
        if elide && s == e {
            return Ok(());
        }
        let name = make_name(fileno);
        fileno += 1;
        let r = common::create_output(ctx.cwd, &name, false).and_then(|mut f| f.write_all(&data[s..e]));
        created.push(name.clone());
        if let Err(er) = r {
            common::file_err(stderr, prog, &name, &er);
            return Err(());
        }
        sizes.push(e - s);
        Ok(())
    };
    let mut failed = false;
    let mut last_line_pat = 0usize;
    'outer: for (pat, rep) in &pats {
        let mut iter = 0usize;
        loop {
            match rep {
                Some(n) if iter > *n => break,
                _ => {}
            }
            let forever = rep.is_none();
            match pat {
                CPat::Line(n) => {
                    let target = n.saturating_mul(iter + 1);
                    if target <= last_line_pat && iter == 0 {
                        err(ctx.stderr, prog, format!("line number '{target}' is smaller than preceding line number, {last_line_pat}"));
                        failed = true;
                        break 'outer;
                    }
                    if target > nlines {
                        if forever {
                            break;
                        }
                        err(ctx.stderr, prog, format!("'{target}': line number out of range"));
                        failed = true;
                        break 'outer;
                    }
                    let t = target - 1;
                    if emit(cur, t, &mut created, &mut sizes, ctx.stderr).is_err() {
                        failed = true;
                        break 'outer;
                    }
                    cur = t.max(cur);
                    search_from = cur;
                    last_line_pat = target;
                }
                CPat::Re { re, skip, offset, text } => {
                    let mut m = None;
                    for i in search_from..nlines {
                        if re.is_match(line_text(i)) {
                            m = Some(i);
                            break;
                        }
                    }
                    let Some(mi) = m else {
                        if forever {
                            break;
                        }
                        err(ctx.stderr, prog, format!("{}: match not found", squote(text)));
                        failed = true;
                        break 'outer;
                    };
                    let brk = mi as i64 + offset;
                    if brk < cur as i64 || brk > nlines as i64 {
                        err(ctx.stderr, prog, format!("{}: line number out of range", squote(text)));
                        failed = true;
                        break 'outer;
                    }
                    let brk = brk as usize;
                    if !skip && emit(cur, brk, &mut created, &mut sizes, ctx.stderr).is_err() {
                        failed = true;
                        break 'outer;
                    }
                    cur = brk;
                    if suppress && cur < nlines && cur == mi {
                        cur += 1;
                    }
                    search_from = if *offset > 0 { cur + 1 } else { mi + 1 };
                    search_from = search_from.max(cur);
                }
            }
            iter += 1;
            if qcore::interrupted() {
                failed = true;
                break 'outer;
            }
        }
    }
    if !failed && emit(cur, nlines, &mut created, &mut sizes, ctx.stderr).is_err() {
        failed = true;
    }
    if failed {
        if !keep {
            for f in &created {
                let _ = std::fs::remove_file(qcore::resolve(ctx.cwd, f));
            }
        }
        return 1;
    }
    if !quiet {
        let mut out = BufWriter::with_capacity(ctx.out_buffer(8192), &mut *ctx.stdout);
        for s in &sizes {
            let _ = writeln!(out, "{s}");
        }
        if let Err(e) = out.flush() {
            return write_failed(ctx.stderr, prog, &e);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{TempDir, run, run_in};

    fn ok(f: crate::common::Applet, args: &[&str], input: &str) -> String {
        let (c, o, e) = run(f, args, input.as_bytes());
        assert_eq!(c, 0, "{args:?}: stderr {e}");
        o
    }

    /// The quick way for few runs does what the table does.
    #[test]
    fn tr_runs() {
        let all: Vec<u8> = (0..=127).chain((0..=127).rev()).collect();
        for (a, b) in [("a-z", "A-Z"), (" ", "_"), ("a-zA-Z", "n-za-mN-ZA-M"), ("0-9a-f", "f0-9a-e"), ("a-y", "b-z"), ("\\0-\\177", "x")] {
            let got = run_in(tr, &["tr", a, b], &all, &std::env::temp_dir()).out;
            for (i, c) in all.iter().enumerate() {
                let one = run_in(tr, &["tr", a, b], &[*c], &std::env::temp_dir()).out;
                assert_eq!(got[i], one[0], "{a} {b} {c}");
            }
            // (One character at a time and by the table: the same again.)
            let sets = run_in(tr, &["tr", "-s", a, b], &all, &std::env::temp_dir()).out;
            assert!(sets.len() <= got.len() && sets.iter().all(|c| got.contains(c)));
        }
    }

    #[test]
    fn uniq_basic() {
        let inp = "a\na\nb\nc\nc\nc\nd\n";
        assert_eq!(ok(uniq, &["uniq"], inp), "a\nb\nc\nd\n");
        assert_eq!(ok(uniq, &["uniq", "-c"], inp), "      2 a\n      1 b\n      3 c\n      1 d\n");
        assert_eq!(ok(uniq, &["uniq", "-d"], inp), "a\nc\n");
        assert_eq!(ok(uniq, &["uniq", "-u"], inp), "b\nd\n");
        assert_eq!(ok(uniq, &["uniq", "-D"], inp), "a\na\nc\nc\nc\n");
        assert_eq!(ok(uniq, &["uniq", "--all-repeated=separate"], inp), "a\na\n\nc\nc\nc\n");
        assert_eq!(ok(uniq, &["uniq", "--all-repeated=prepend"], inp), "\na\na\n\nc\nc\nc\n");
        assert_eq!(ok(uniq, &["uniq", "--group"], "a\na\nb\n"), "a\na\n\nb\n");
        assert_eq!(ok(uniq, &["uniq", "-i"], "A\na\nB\n"), "A\nB\n");
        assert_eq!(ok(uniq, &["uniq", "-f1"], "x a\ny a\nz b\n"), "x a\nz b\n");
        assert_eq!(ok(uniq, &["uniq", "-s2"], "xxa\nyya\nzzb\n"), "xxa\nzzb\n");
        assert_eq!(ok(uniq, &["uniq", "-w2"], "abX\nabY\nacZ\n"), "abX\nacZ\n");
        assert_eq!(ok(uniq, &["uniq"], "a\na"), "a\n");
        assert_eq!(ok(uniq, &["uniq", "-z"], "a\0a\0b\0"), "a\0b\0");
        let (c, _, e) = run(uniq, &["uniq", "-c", "-D"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("meaningless"));
        let t = TempDir::new("uniq");
        t.write("in", b"1\n1\n2\n");
        let r = run_in(uniq, &["uniq", "in", "out"], b"", t.path());
        assert_eq!(r.code, 0);
        assert_eq!(t.read("out"), b"1\n2\n");
    }

    #[test]
    fn multibyte_characters() {
        // cut -c counts characters; -b bytes; a delimiter may be multibyte.
        assert_eq!(ok(cut, &["cut", "-c2-3"], "čćž\nab\n"), "ćž\nb\n");
        assert_eq!(ok(cut, &["cut", "-c1,3"], "日本語x\n"), "日語\n");
        assert_eq!(ok(cut, &["cut", "-dž", "-f2"], "ažbžc\n"), "b\n");
        // tr with non-ASCII operands works on characters (GNU garbles them).
        assert_eq!(ok(tr, &["tr", "čć", "cC"], "čćžšđ\n"), "cCžšđ\n");
        assert_eq!(ok(tr, &["tr", "a-c", "αβγ"], "abcd\n"), "αβγd\n");
        assert_eq!(ok(tr, &["tr", "-d", "ž"], "ažbž\n"), "ab\n");
        assert_eq!(ok(tr, &["tr", "-s", "ž"], "ažžžb\n"), "ažb\n");
        assert_eq!(ok(tr, &["tr", "-cd", "čć\n"], "xčyćz\n"), "čć\n");
        assert_eq!(ok(tr, &["tr", "-c", "a-zž\n", "_"], "ažb-c日\n"), "ažb_c_\n");
        // ASCII operands keep the byte tables: UTF-8 passes through.
        assert_eq!(ok(tr, &["tr", "a-z", "A-Z"], "ažb\n"), "AžB\n");
        // Bytes that aren't UTF-8 pass through untouched.
        assert_eq!(run_in(tr, &["tr", "č", "c"], b"\xff\xc4\x8d\n", &std::env::temp_dir()).out, b"\xffc\n");
    }

    #[test]
    fn cut_basic() {
        assert_eq!(ok(cut, &["cut", "-c2-4"], "abcdef\nxy\n"), "bcd\ny\n");
        assert_eq!(ok(cut, &["cut", "-b1,3,5-"], "abcdefg\n"), "acefg\n");
        assert_eq!(ok(cut, &["cut", "-b-2,5"], "abcdef\n"), "abe\n");
        assert_eq!(ok(cut, &["cut", "-b3,1"], "abc\n"), "ac\n");
        assert_eq!(ok(cut, &["cut", "-d:", "-f2"], "a:b:c\nnodelim\n"), "b\nnodelim\n");
        assert_eq!(ok(cut, &["cut", "-d:", "-f2", "-s"], "a:b:c\nnodelim\n"), "b\n");
        assert_eq!(ok(cut, &["cut", "-d:", "-f1,3"], "a:b:c:d\n"), "a:c\n");
        assert_eq!(ok(cut, &["cut", "-d:", "-f3,1"], "a:b:c:d\n"), "a:c\n");
        assert_eq!(ok(cut, &["cut", "-d:", "-f2-"], "a:b:c:d\n"), "b:c:d\n");
        assert_eq!(ok(cut, &["cut", "-d:", "-f5"], "a:b\n"), "\n");
        assert_eq!(ok(cut, &["cut", "-f2"], "a\tb\tc\n"), "b\n");
        assert_eq!(ok(cut, &["cut", "-d:", "--complement", "-f2"], "a:b:c\n"), "a:c\n");
        assert_eq!(ok(cut, &["cut", "-c", "2", "--complement"], "abc\n"), "ac\n");
        assert_eq!(ok(cut, &["cut", "-d:", "-f1,3", "--output-delimiter=--"], "a:b:c\n"), "a--c\n");
        assert_eq!(ok(cut, &["cut", "-b1,3", "--output-delimiter=:"], "abc\n"), "a:c\n");
        assert_eq!(ok(cut, &["cut", "-d", " ", "-f2"], "x y z"), "y\n");
        let (c, _, e) = run(cut, &["cut"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("you must specify a list of bytes, characters, or fields"));
        let (c, _, e) = run(cut, &["cut", "-f0"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("numbered from 1"));
        let (c, _, e) = run(cut, &["cut", "-b3-1"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("decreasing"));
        let (c, _, _) = run(cut, &["cut", "-d", "ab", "-f1"], b"");
        assert_eq!(c, 1);
    }

    #[test]
    fn paste_basic() {
        let t = TempDir::new("paste");
        t.write("a", b"1\n2\n3\n");
        t.write("b", b"x\ny\n");
        let r = run_in(paste, &["paste", "a", "b"], b"", t.path());
        assert_eq!(r.out(), "1\tx\n2\ty\n3\t\n");
        let r = run_in(paste, &["paste", "-d", ",:", "a", "b", "a"], b"", t.path());
        assert_eq!(r.out(), "1,x:1\n2,y:2\n3,:3\n");
        let r = run_in(paste, &["paste", "-s", "a", "b"], b"", t.path());
        assert_eq!(r.out(), "1\t2\t3\nx\ty\n");
        let r = run_in(paste, &["paste", "-s", "-d", ",\\n", "a"], b"", t.path());
        assert_eq!(r.out(), "1,2\n3\n");
        assert_eq!(ok(paste, &["paste", "-", "-"], "a\nb\nc\n"), "a\tb\nc\t\n");
        assert_eq!(ok(paste, &["paste", "-d", "", "-", "-"], "a\nb\n"), "ab\n");
        assert_eq!(ok(paste, &["paste", "-sd", "+"], "1\n2\n3\n"), "1+2+3\n");
    }

    #[test]
    fn join_basic() {
        let t = TempDir::new("join");
        t.write("a", b"1 a1\n2 a2\n2 a2b\n4 a4\n");
        t.write("b", b"1 b1\n2 b2\n2 b2b\n3 b3\n");
        let r = run_in(join, &["join", "a", "b"], b"", t.path());
        assert_eq!(r.out(), "1 a1 b1\n2 a2 b2\n2 a2 b2b\n2 a2b b2\n2 a2b b2b\n");
        let r = run_in(join, &["join", "-a1", "a", "b"], b"", t.path());
        assert!(r.out().ends_with("4 a4\n"));
        let r = run_in(join, &["join", "-v2", "a", "b"], b"", t.path());
        assert_eq!(r.out(), "3 b3\n");
        let r = run_in(join, &["join", "-a1", "-a2", "-o", "0,1.2,2.2", "-e", "NA", "a", "b"], b"", t.path());
        assert!(r.out().contains("3 NA b3\n"), "{}", r.out());
        assert!(r.out().contains("4 a4 NA\n"));
        t.write("c", b"x:1:p\ny:2:q\n");
        t.write("d", b"1:A\n2:B\n");
        let r = run_in(join, &["join", "-t:", "-1", "2", "c", "d"], b"", t.path());
        assert_eq!(r.out(), "1:x:p:A\n2:y:q:B\n");
        let r = run_in(join, &["join", "-t:", "-1", "2", "-o", "auto", "c", "d"], b"", t.path());
        assert_eq!(r.out(), "1:x:p:A\n2:y:q:B\n");
        t.write("h1", b"id name\n1 x\n");
        t.write("h2", b"id val\n1 y\n");
        let r = run_in(join, &["join", "--header", "h1", "h2"], b"", t.path());
        assert_eq!(r.out(), "id name val\n1 x y\n");
        t.write("u", b"b\na\n");
        t.write("v", b"a\nb\n");
        let r = run_in(join, &["join", "u", "v"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("is not sorted"));
        let r = run_in(join, &["join", "-i", "a", "-"], b"1 X\n", t.path());
        assert_eq!(r.out(), "1 a1 X\n");
    }

    #[test]
    fn comm_basic() {
        let t = TempDir::new("comm");
        t.write("a", b"a\nb\nd\n");
        t.write("b", b"b\nc\nd\ne\n");
        let r = run_in(comm, &["comm", "a", "b"], b"", t.path());
        assert_eq!(r.out(), "a\n\t\tb\n\tc\n\t\td\n\te\n");
        let r = run_in(comm, &["comm", "-12", "a", "b"], b"", t.path());
        assert_eq!(r.out(), "b\nd\n");
        let r = run_in(comm, &["comm", "-3", "a", "b"], b"", t.path());
        assert_eq!(r.out(), "a\n\tc\n\te\n");
        let r = run_in(comm, &["comm", "-1", "--output-delimiter=|", "a", "b"], b"", t.path());
        assert_eq!(r.out(), "|b\nc\n|d\ne\n");
        let r = run_in(comm, &["comm", "--total", "-123", "a", "b"], b"", t.path());
        assert_eq!(r.out(), "1\t2\t2\ttotal\n");
        t.write("u", b"b\na\n");
        let r = run_in(comm, &["comm", "u", "b"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("file 1 is not in sorted order"));
    }

    #[test]
    fn tr_basic() {
        assert_eq!(ok(tr, &["tr", "a-z", "A-Z"], "hello"), "HELLO");
        assert_eq!(ok(tr, &["tr", "[:lower:]", "[:upper:]"], "abc XYZ"), "ABC XYZ");
        assert_eq!(ok(tr, &["tr", "[:upper:]", "[:lower:]"], "ABC xyz"), "abc xyz");
        assert_eq!(ok(tr, &["tr", "-d", "[:digit:]"], "a1b2c3"), "abc");
        assert_eq!(ok(tr, &["tr", "-s", " "], "a   b  c"), "a b c");
        assert_eq!(ok(tr, &["tr", "-cd", "a-z\\n"], "Hello, World!\n"), "elloorld\n");
        assert_eq!(ok(tr, &["tr", "-c", "a-z", "_"], "ab1c!"), "ab_c_");
        assert_eq!(ok(tr, &["tr", "-cs", "a-zA-Z", "\\n"], "one two,,three"), "one\ntwo\nthree");
        assert_eq!(ok(tr, &["tr", "abc", "x"], "aabbcc"), "xxxxxx");
        assert_eq!(ok(tr, &["tr", "-t", "abc", "x"], "aabbcc"), "xxbbcc");
        assert_eq!(ok(tr, &["tr", "a-c", "[x*]"], "abcd"), "xxxd");
        assert_eq!(ok(tr, &["tr", "abcd", "[x*2]yz"], "abcd"), "xxyz");
        assert_eq!(ok(tr, &["tr", "-ds", "a", "b"], "abbbcabb"), "bcb");
        assert_eq!(ok(tr, &["tr", "-s", "a-z", "A-Z"], "aabbcc"), "ABC");
        assert_eq!(ok(tr, &["tr", "\\n", " "], "a\nb\n"), "a b ");
        assert_eq!(ok(tr, &["tr", "\\101", "z"], "ABA"), "zBz");
        assert_eq!(ok(tr, &["tr", "[=a=]", "b"], "aXa"), "bXb");
        assert_eq!(ok(tr, &["tr", "-d", "\\-"], "a-b-c"), "abc");
        assert_eq!(ok(tr, &["tr", "a-", "xy"], "a-b"), "xyb");
        let (c, _, e) = run(tr, &["tr", "z-a", "x"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("reverse collating"));
        let (c, _, e) = run(tr, &["tr", "abc"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("Two strings must be given when translating"));
        let (c, _, e) = run(tr, &["tr", "-d", "a", "b"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("extra operand"));
        let (c, _, _) = run(tr, &["tr"], b"");
        assert_eq!(c, 1);
    }

    #[test]
    fn shuf_basic() {
        let o = ok(shuf, &["shuf", "-e", "a", "b", "c"], "");
        let mut v: Vec<&str> = o.lines().collect();
        v.sort();
        assert_eq!(v, vec!["a", "b", "c"]);
        let o = ok(shuf, &["shuf", "-i", "1-10", "-n", "3"], "");
        assert_eq!(o.lines().count(), 3);
        for l in o.lines() {
            let n: u32 = l.parse().unwrap();
            assert!((1..=10).contains(&n));
        }
        let o = ok(shuf, &["shuf", "-r", "-n", "5", "-e", "x"], "");
        assert_eq!(o, "x\nx\nx\nx\nx\n");
        let o = ok(shuf, &["shuf"], "1\n2\n3\n4\n");
        let mut v: Vec<&str> = o.lines().collect();
        v.sort();
        assert_eq!(v, vec!["1", "2", "3", "4"]);
        assert_eq!(ok(shuf, &["shuf", "-n", "0", "-e", "a"], ""), "");
        let (c, _, _) = run(shuf, &["shuf", "-i", "5-1"], b"");
        assert_eq!(c, 1);
    }

    #[test]
    fn column_basic() {
        assert_eq!(ok(column, &["column", "-t"], "a bb ccc\ndddd e f\n"), "a     bb  ccc\ndddd  e   f\n");
        assert_eq!(ok(column, &["column", "-t", "-s", ":"], "x:y\nlonger:z\n"), "x       y\nlonger  z\n");
        assert_eq!(ok(column, &["column", "-t", "-s", ":", "-o", "|"], "x:y\nlonger:z\n"), "x     |y\nlonger|z\n");
        assert_eq!(ok(column, &["column", "-c", "20"], "a\nb\nc\nd\n"), "a\tc\nb\td\n");
        assert_eq!(ok(column, &["column", "-c", "20", "-x"], "a\nb\nc\nd\n"), "a\tb\nc\td\n");
        assert_eq!(ok(column, &["column"], "a\nb\n"), "a\tb\n");
    }

    #[test]
    fn tsort_basic() {
        assert_eq!(ok(tsort, &["tsort"], "a b\nb c\n"), "a\nb\nc\n");
        assert_eq!(ok(tsort, &["tsort"], "a b c d"), "a\nc\nb\nd\n");
        let (c, o, e) = run(tsort, &["tsort"], b"a b\nb a\n");
        assert_eq!(c, 1);
        assert!(e.contains("input contains a loop"));
        assert_eq!(o.lines().count(), 2);
        let (c, _, e) = run(tsort, &["tsort"], b"a b c");
        assert_eq!(c, 1);
        assert!(e.contains("odd number"));
    }

    #[test]
    fn numfmt_basic() {
        assert_eq!(ok(numfmt, &["numfmt", "--to=si", "1000"], ""), "1.0K\n");
        assert_eq!(ok(numfmt, &["numfmt", "--to=iec", "2048"], ""), "2.0K\n");
        assert_eq!(ok(numfmt, &["numfmt", "--to=iec", "1023"], ""), "1023\n");
        assert_eq!(ok(numfmt, &["numfmt", "--to=si", "1500000"], ""), "1.5M\n");
        assert_eq!(ok(numfmt, &["numfmt", "--to=si", "123456"], ""), "124K\n");
        assert_eq!(ok(numfmt, &["numfmt", "--to=iec-i", "4096"], ""), "4.0Ki\n");
        assert_eq!(ok(numfmt, &["numfmt", "--from=si", "1K"], ""), "1000\n");
        assert_eq!(ok(numfmt, &["numfmt", "--from=iec", "1.5K"], ""), "1536\n");
        assert_eq!(ok(numfmt, &["numfmt", "--from=auto", "1Ki", "1K"], ""), "1024\n1000\n");
        assert_eq!(ok(numfmt, &["numfmt", "--to=si", "--round=down", "1999"], ""), "1.9K\n");
        assert_eq!(ok(numfmt, &["numfmt", "--to=si", "--suffix=B", "2000"], ""), "2.0KB\n");
        assert_eq!(ok(numfmt, &["numfmt", "--padding=6", "42"], ""), "    42\n");
        assert_eq!(ok(numfmt, &["numfmt", "--format=%08.2f", "3.14159"], ""), "00003.15\n");
        assert_eq!(ok(numfmt, &["numfmt", "--from-unit=1024", "2"], ""), "2048\n");
        assert_eq!(ok(numfmt, &["numfmt", "--header", "--to=si"], "size\n5000\n"), "size\n5.0K\n");
        assert_eq!(ok(numfmt, &["numfmt", "-d", ",", "--field=2", "--to=si"], "a,3000,b\n"), "a,3.0K,b\n");
        assert_eq!(ok(numfmt, &["numfmt", "--field=2", "--to=si"], "foo 3000 bar\n"), "foo 3.0K bar\n");
        let (c, _, e) = run(numfmt, &["numfmt", "abc"], b"");
        assert_eq!(c, 2);
        assert!(e.contains("invalid number"));
        let (c, _, e) = run(numfmt, &["numfmt", "1K"], b"");
        assert_eq!(c, 2);
        assert!(e.contains("rejecting suffix"));
        let (c, o, _) = run(numfmt, &["numfmt", "--invalid=ignore", "abc", "5"], b"");
        assert_eq!((c, o.as_str()), (0, "abc\n5\n"));
    }

    #[test]
    fn split_basic() {
        let t = TempDir::new("split");
        let mut inp = String::new();
        for i in 0..25 {
            inp.push_str(&format!("{i}\n"));
        }
        t.write("in", inp.as_bytes());
        let r = run_in(split, &["split", "-l", "10", "in"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(t.read("xaa").len(), 20);
        assert!(t.exists("xab") && t.exists("xac") && !t.exists("xad"));
        assert_eq!(t.read("xac"), b"20\n21\n22\n23\n24\n");
        let r = run_in(split, &["split", "-b", "5", "-d", "-a", "3", "in", "p_"], b"", t.path());
        assert_eq!(r.code, 0);
        assert_eq!(t.read("p_000"), b"0\n1\n2");
        let r = run_in(split, &["split", "-n", "2", "--additional-suffix=.txt", "in", "n"], b"", t.path());
        assert_eq!(r.code, 0);
        let a = t.read("naa.txt");
        let b = t.read("nab.txt");
        assert_eq!(a.len() + b.len(), inp.len());
        let r = run_in(split, &["split", "-C", "7", "in", "c"], b"", t.path());
        assert_eq!(r.code, 0);
        assert_eq!(t.read("caa"), b"0\n1\n2\n");
        let many: String = (0..30).map(|i| format!("{i}\n")).collect();
        let r = run_in(split, &["split", "-l1", "-a1", "-", "e"], many.as_bytes(), t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("output file suffixes exhausted"));
        // Auto-widening naming.
        let mut n = Namer { prefix: "x".into(), addsuf: String::new(), alphabet: b"abcdefghijklmnopqrstuvwxyz", digits: vec![0, 0], widen_prefix: 0, fixed: false, started: false };
        let names: Vec<String> = (0..652).map(|_| n.next().unwrap()).collect();
        assert_eq!(names[0], "xaa");
        assert_eq!(names[649], "xyz");
        assert_eq!(names[650], "xzaaa");
        assert_eq!(names[651], "xzaab");
        let mut n = Namer { prefix: "x".into(), addsuf: String::new(), alphabet: b"0123456789", digits: vec![0, 0], widen_prefix: 0, fixed: false, started: false };
        let names: Vec<String> = (0..92).map(|_| n.next().unwrap()).collect();
        assert_eq!(names[89], "x89");
        assert_eq!(names[90], "x9000");
        let r = run_in(split, &["split", "-2", "-", "s"], b"a\nb\nc\n", t.path());
        assert_eq!(r.code, 0);
        assert_eq!(t.read("sab"), b"c\n");
    }

    fn regex_works() -> bool {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let r = std::panic::catch_unwind(|| qregex::Regex::new("a", qregex::Syntax::Basic).map(|r| r.is_match(b"a")));
        std::panic::set_hook(prev);
        matches!(r, Ok(Ok(true)))
    }

    #[test]
    fn csplit_lines() {
        let t = TempDir::new("csplit");
        t.write("in", b"1\n2\n3\n4\n5\n6\n");
        let r = run_in(csplit, &["csplit", "in", "3", "5"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(r.out(), "4\n4\n4\n");
        assert_eq!(t.read("xx00"), b"1\n2\n");
        assert_eq!(t.read("xx01"), b"3\n4\n");
        assert_eq!(t.read("xx02"), b"5\n6\n");
        let r = run_in(csplit, &["csplit", "-s", "-f", "p", "-n", "3", "in", "2", "{1}"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(r.out(), "");
        assert_eq!(t.read("p000"), b"1\n");
        assert_eq!(t.read("p001"), b"2\n3\n");
        assert_eq!(t.read("p002"), b"4\n5\n6\n");
        let r = run_in(csplit, &["csplit", "-f", "q", "in", "10"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("out of range"));
        assert!(!t.exists("q00"));
        assert_eq!(csplit_suffix("%03d.txt", 7), "007.txt");
    }

    #[test]
    fn csplit_regex() {
        if !regex_works() {
            return;
        }
        let t = TempDir::new("csplitre");
        t.write("in", b"a\nb\na\nc\na\n");
        let r = run_in(csplit, &["csplit", "in", "/a/", "{*}"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(r.out(), "0\n4\n4\n2\n");
        assert_eq!(t.read("xx01"), b"a\nb\n");
        assert_eq!(t.read("xx03"), b"a\n");
        let r = run_in(csplit, &["csplit", "-f", "y", "in", "%c%"], b"", t.path());
        assert_eq!(r.code, 0);
        assert_eq!(t.read("y00"), b"c\na\n");
        let r = run_in(csplit, &["csplit", "-f", "z", "-z", "in", "/b/+1"], b"", t.path());
        assert_eq!(r.code, 0);
        assert_eq!(t.read("z00"), b"a\nb\n");
        let r = run_in(csplit, &["csplit", "-f", "w", "in", "/zzz/"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("match not found"));
    }
}
