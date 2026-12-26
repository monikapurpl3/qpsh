//! Stream applets: cat tac head tail wc tee rev fold expand unexpand nl.

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use crate::common::*;
use qcore::stream::{self, Error};
use qcore::Ctx;

pub const APPLETS: &[(&str, Applet)] = &[
    ("cat", cat),
    ("tac", tac),
    ("head", head),
    ("tail", tail),
    ("wc", wc),
    ("tee", tee),
    ("rev", rev),
    ("fold", fold),
    ("expand", expand),
    ("unexpand", unexpand),
    ("nl", nl),
];

use HasArg::{No, Opt, Req};

/// Error classification for stream processing.
enum Fail {
    R(io::Error),
    W(io::Error),
    Int,
}

type FR<T> = Result<T, Fail>;

#[inline]
fn rd<T>(r: io::Result<T>) -> FR<T> {
    r.map_err(Fail::R)
}
#[inline]
fn wr<T>(r: io::Result<T>) -> FR<T> {
    r.map_err(Fail::W)
}

/// `open_input` that reports directories as "Is a directory" (Windows
/// refuses to open them with "Access is denied").
pub(crate) fn open_in<'b>(stdin: &'b mut (dyn Read + Send), cwd: &std::path::Path, name: &str) -> io::Result<Input<'b>> {
    match open_input(stdin, cwd, name) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied && qcore::resolve(cwd, name).is_dir() => {
            Err(io::Error::new(io::ErrorKind::IsADirectory, "Is a directory"))
        }
        r => r,
    }
}

/// `read_input` with the same directory handling.
pub(crate) fn read_in(stdin: &mut (dyn Read + Send), cwd: &std::path::Path, name: &str) -> io::Result<Vec<u8>> {
    match read_input(stdin, cwd, name) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied && qcore::resolve(cwd, name).is_dir() => {
            Err(io::Error::new(io::ErrorKind::IsADirectory, "Is a directory"))
        }
        r => r,
    }
}

/// Read retrying on EINTR.
fn read_some(r: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match r.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            x => return x,
        }
    }
}

/// Copy everything from `r` to `w` (interruptible).
fn copy_all(r: &mut dyn Read, w: &mut dyn Write, buf: &mut [u8]) -> FR<u64> {
    let mut total = 0u64;
    loop {
        if qcore::interrupted() {
            return Err(Fail::Int);
        }
        let n = rd(read_some(r, buf))?;
        if n == 0 {
            return Ok(total);
        }
        wr(w.write_all(&buf[..n]))?;
        total += n as u64;
    }
}

/// Copy at most `limit` bytes.
fn copy_limit(r: &mut dyn Read, w: &mut dyn Write, mut limit: u64, buf: &mut [u8]) -> FR<u64> {
    let mut total = 0u64;
    while limit > 0 {
        if qcore::interrupted() {
            return Err(Fail::Int);
        }
        let want = (buf.len() as u64).min(limit) as usize;
        let n = rd(read_some(r, &mut buf[..want]))?;
        if n == 0 {
            break;
        }
        wr(w.write_all(&buf[..n]))?;
        limit -= n as u64;
        total += n as u64;
    }
    Ok(total)
}

/// Display name for an operand in headers/messages.
fn disp_name(name: &str) -> &str {
    if name == "-" { "standard input" } else { name }
}

/// Handle a Fail from writing/reading: returns Some(exit) when the applet
/// must stop now (write error, interrupt), None to continue with status 1.
fn handle_fail(stderr: &mut dyn Write, prog: &str, name: &str, f: Fail) -> Option<i32> {
    match f {
        Fail::R(e) => {
            file_err(stderr, prog, disp_name(name), &e);
            None
        }
        Fail::W(e) => Some(write_failed(stderr, prog, &e)),
        Fail::Int => Some(130),
    }
}

/// Is a regular, seekable file?
fn regular_file(src: &mut Input) -> Option<u64> {
    if let Input::File(f) = src {
        if let Ok(m) = f.metadata() {
            if m.is_file() {
                return Some(m.len());
            }
        }
    }
    None
}

// ===========================================================================
// cat
// ===========================================================================

const CAT_USAGE: &str = "Usage: cat [OPTION]... [FILE]...
Concatenate FILE(s) to standard output.

  -A, --show-all           equivalent to -vET
  -b, --number-nonblank    number nonempty output lines, overrides -n
  -e                       equivalent to -vE
  -E, --show-ends          display $ at end of each line
  -n, --number             number all output lines
  -s, --squeeze-blank      suppress repeated empty output lines
  -t                       equivalent to -vT
  -T, --show-tabs          display TAB characters as ^I
  -u                       (ignored)
  -v, --show-nonprinting   use ^ and M- notation, except for LFD and TAB
";

#[derive(Default)]
struct CatOpts {
    number: bool,
    nonblank: bool,
    ends: bool,
    squeeze: bool,
    tabs: bool,
    nonprint: bool,
}

struct CatState {
    lineno: u64,
    at_bol: bool,
    prev_blank: bool,
}

fn cat_body(out: &mut dyn Write, body: &[u8], o: &CatOpts) -> io::Result<()> {
    if !o.nonprint && !o.tabs {
        return out.write_all(body);
    }
    let mut start = 0;
    let mut tmp = [0u8; 4];
    for (i, &b) in body.iter().enumerate() {
        let plain = if b == b'\t' { !o.tabs } else { !o.nonprint || (32..127).contains(&b) };
        if plain {
            continue;
        }
        out.write_all(&body[start..i])?;
        start = i + 1;
        let mut n = 0;
        if b == b'\t' {
            tmp[0] = b'^';
            tmp[1] = b'I';
            n = 2;
        } else {
            let mut c = b;
            if c >= 128 {
                tmp[0] = b'M';
                tmp[1] = b'-';
                n = 2;
                c -= 128;
            }
            if c < 32 {
                tmp[n] = b'^';
                tmp[n + 1] = c + 64;
                n += 2;
            } else if c == 127 {
                tmp[n] = b'^';
                tmp[n + 1] = b'?';
                n += 2;
            } else {
                tmp[n] = c;
                n += 1;
            }
        }
        out.write_all(&tmp[..n])?;
    }
    out.write_all(&body[start..])
}

fn cat_formatted(src: &mut Input, out: &mut dyn Write, o: &CatOpts, st: &mut CatState) -> FR<()> {
    let mut lr = LineReader::new(src);
    let mut nbuf = itoa_buf();
    loop {
        if qcore::interrupted() {
            return Err(Fail::Int);
        }
        let line = match rd(lr.next_line())? {
            Some(l) => l,
            None => return Ok(()),
        };
        let has_nl = line.last() == Some(&b'\n');
        let body = if has_nl { &line[..line.len() - 1] } else { line };
        if st.at_bol {
            let blank = body.is_empty() && has_nl;
            if o.squeeze && blank && st.prev_blank {
                continue;
            }
            st.prev_blank = blank;
            if (o.number && !o.nonblank) || (o.nonblank && !blank) {
                st.lineno += 1;
                let s = fmt_num_right(&mut nbuf, st.lineno, 6);
                wr(out.write_all(s))?;
                wr(out.write_all(b"\t"))?;
            }
        }
        wr(cat_body(out, body, o))?;
        if has_nl {
            if o.ends {
                wr(out.write_all(b"$"))?;
            }
            wr(out.write_all(b"\n"))?;
            st.at_bol = true;
        } else {
            st.at_bol = false;
        }
    }
}

fn itoa_buf() -> [u8; 32] {
    [b' '; 32]
}

/// Right-align `n` in `width` (space padded) using `buf`; returns the slice.
fn fmt_num_right(buf: &mut [u8; 32], n: u64, width: usize) -> &[u8] {
    let mut i = buf.len();
    let mut v = n;
    loop {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    let w = width.min(buf.len());
    while buf.len() - i < w {
        i -= 1;
        buf[i] = b' ';
    }
    &buf[i..]
}

pub fn cat(args: &[String], ctx: &mut Ctx) -> i32 {
    const LONG: &[LongOpt] = &[
        lo("show-all", No, 'A'),
        lo("number-nonblank", No, 'b'),
        lo("show-ends", No, 'E'),
        lo("number", No, 'n'),
        lo("squeeze-blank", No, 's'),
        lo("show-tabs", No, 'T'),
        lo("show-nonprinting", No, 'v'),
    ];
    let mut o = CatOpts::default();
    let mut g = Getopt::new(args, "AbeEnstTuv", LONG);
    while let Some(r) = g.next() {
        match r {
            Err(e) => {
                usage_err(ctx.stderr, "cat", e);
                return 1;
            }
            Ok((c, _)) => match c {
                'A' => {
                    o.nonprint = true;
                    o.ends = true;
                    o.tabs = true;
                }
                'b' => o.nonblank = true,
                'e' => {
                    o.nonprint = true;
                    o.ends = true;
                }
                'E' => o.ends = true,
                'n' => o.number = true,
                's' => o.squeeze = true,
                't' => {
                    o.nonprint = true;
                    o.tabs = true;
                }
                'T' => o.tabs = true,
                'v' => o.nonprint = true,
                HELP => return help(ctx.stdout, CAT_USAGE),
                VERSION_OPT => return version(ctx.stdout, "cat"),
                _ => {}
            },
        }
    }
    let mut files = g.operands();
    if files.is_empty() {
        files.push("-".into());
    }
    let simple = !(o.number || o.nonblank || o.ends || o.squeeze || o.tabs || o.nonprint);
    let mut status = 0;
    let mut st = CatState { lineno: 0, at_bol: true, prev_blank: false };
    if simple {
        for f in &files {
            let mut src = match open_in(&mut *ctx.stdin, ctx.cwd, f) {
                Ok(s) => s,
                Err(e) => {
                    file_err(ctx.stderr, "cat", f, &e);
                    status = 1;
                    continue;
                }
            };
            let r = stream::pieces(&mut src, &mut |b| ctx.stdout.write_all(b).map_err(Error::Write)).map_err(|e| match e {
                Error::Read(e) => Fail::R(e),
                Error::Write(e) => Fail::W(e),
                Error::Data(_) => Fail::Int,
            });
            if let Err(fl) = r {
                if let Some(code) = handle_fail(ctx.stderr, "cat", f, fl) {
                    return code;
                }
                status = 1;
            }
        }
        let _ = ctx.stdout.flush();
        return status;
    }
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    for f in &files {
        let mut src = match open_in(&mut *ctx.stdin, ctx.cwd, f) {
            Ok(s) => s,
            Err(e) => {
                file_err(ctx.stderr, "cat", f, &e);
                status = 1;
                continue;
            }
        };
        // Interactive stdin: flush per line by using an unbuffered path.
        let r = cat_formatted(&mut src, &mut out, &o, &mut st);
        if let Err(fl) = r {
            if let Some(code) = handle_fail(ctx.stderr, "cat", f, fl) {
                return code;
            }
            status = 1;
        }
    }
    if let Err(e) = out.flush() {
        return write_failed(ctx.stderr, "cat", &e);
    }
    status
}

// ===========================================================================
// tac
// ===========================================================================

const TAC_USAGE: &str = "Usage: tac [OPTION]... [FILE]...
Write each FILE to standard output, last line first.

  -b, --before             attach the separator before instead of after
  -r, --regex              interpret the separator as a regular expression
  -s, --separator=STRING   use STRING as the separator instead of newline
";

/// Separator spans (start, end) in data.
fn tac_spans(data: &[u8], sep: &[u8], re: Option<&qregex::Regex>) -> Vec<(usize, usize)> {
    let mut v = Vec::new();
    if let Some(re) = re {
        let mut pos = 0;
        while pos <= data.len() {
            match re.find_at(data, pos) {
                Some((s, e)) => {
                    if e == s {
                        // Empty match: ignore and advance.
                        pos = s + 1;
                        continue;
                    }
                    v.push((s, e));
                    pos = e;
                }
                None => break,
            }
        }
    } else if sep.len() == 1 {
        let mut pos = 0;
        while let Some(i) = memchr(sep[0], &data[pos..]) {
            v.push((pos + i, pos + i + 1));
            pos += i + 1;
        }
    } else {
        let mut pos = 0;
        while let Some(i) = find_bytes(&data[pos..], sep) {
            v.push((pos + i, pos + i + sep.len()));
            pos += i + sep.len();
        }
    }
    v
}

fn tac_output(data: &[u8], spans: &[(usize, usize)], before: bool, out: &mut dyn Write) -> io::Result<()> {
    if !before {
        // Records end after each separator.
        let last_end = spans.last().map(|s| s.1).unwrap_or(0);
        if last_end < data.len() {
            out.write_all(&data[last_end..])?;
        }
        for i in (0..spans.len()).rev() {
            let start = if i == 0 { 0 } else { spans[i - 1].1 };
            out.write_all(&data[start..spans[i].1])?;
        }
    } else {
        // Records start at each separator.
        let mut end = data.len();
        for i in (0..spans.len()).rev() {
            out.write_all(&data[spans[i].0..end])?;
            end = spans[i].0;
        }
        if end > 0 {
            out.write_all(&data[..end])?;
        }
    }
    Ok(())
}

pub fn tac(args: &[String], ctx: &mut Ctx) -> i32 {
    const LONG: &[LongOpt] = &[lo("before", No, 'b'), lo("regex", No, 'r'), lo("separator", Req, 's')];
    let mut before = false;
    let mut regex = false;
    let mut sep = String::from("\n");
    let mut g = Getopt::new(args, "brs:", LONG);
    while let Some(r) = g.next() {
        match r {
            Err(e) => {
                usage_err(ctx.stderr, "tac", e);
                return 1;
            }
            Ok((c, v)) => match c {
                'b' => before = true,
                'r' => regex = true,
                's' => sep = v.unwrap_or_default(),
                HELP => return help(ctx.stdout, TAC_USAGE),
                VERSION_OPT => return version(ctx.stdout, "tac"),
                _ => {}
            },
        }
    }
    if sep.is_empty() {
        err(ctx.stderr, "tac", "separator cannot be empty");
        return 1;
    }
    let re = if regex {
        match qregex::Regex::new(&sep, qregex::Syntax::Basic) {
            Ok(r) => Some(r),
            Err(e) => {
                err(ctx.stderr, "tac", e);
                return 1;
            }
        }
    } else {
        None
    };
    let mut files = g.operands();
    if files.is_empty() {
        files.push("-".into());
    }
    let mut status = 0;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    for f in &files {
        let data = match read_in(&mut *ctx.stdin, ctx.cwd, f) {
            Ok(d) => d,
            Err(e) => {
                file_err(ctx.stderr, "tac", disp_name(f), &e);
                status = 1;
                continue;
            }
        };
        let spans = tac_spans(&data, sep.as_bytes(), re.as_ref());
        if let Err(e) = tac_output(&data, &spans, before, &mut out) {
            return write_failed(ctx.stderr, "tac", &e);
        }
    }
    if let Err(e) = out.flush() {
        return write_failed(ctx.stderr, "tac", &e);
    }
    status
}

// ===========================================================================
// head
// ===========================================================================

const HEAD_USAGE: &str = "Usage: head [OPTION]... [FILE]...
Print the first 10 lines of each FILE to standard output.

  -c, --bytes=[-]NUM       print the first NUM bytes; with leading '-',
                           all but the last NUM bytes
  -n, --lines=[-]NUM       print the first NUM lines; with leading '-',
                           all but the last NUM lines
  -q, --quiet, --silent    never print headers giving file names
  -v, --verbose            always print headers giving file names
  -z, --zero-terminated    line delimiter is NUL, not newline
";

#[derive(Clone, Copy, Debug, PartialEq)]
enum HeadMode {
    Lines(u64),
    Bytes(u64),
    ElideLines(u64),
    ElideBytes(u64),
}

/// Parse a count with optional sign and size suffix. Returns (sign, value).
fn parse_count(s: &str) -> Option<(char, u64)> {
    let (sign, rest) = match s.as_bytes().first() {
        Some(b'-') => ('-', &s[1..]),
        Some(b'+') => ('+', &s[1..]),
        _ => (' ', s),
    };
    if rest.is_empty() {
        return None;
    }
    let v = parse_size(rest).or_else(|| {
        // Huge values saturate like GNU (UINTMAX_MAX).
        if rest.bytes().all(|b| b.is_ascii_digit()) { Some(u64::MAX) } else { None }
    })?;
    Some((sign, v))
}

/// Rewrite legacy `-NUM[bkmcl][qvz]` (first argument) into modern options.
fn head_legacy(args: &[String]) -> Vec<String> {
    let mut v = args.to_vec();
    if let Some(a) = args.get(1) {
        let b = a.as_bytes();
        if b.len() > 1 && b[0] == b'-' && b[1].is_ascii_digit() {
            let de = 1 + b[1..].iter().take_while(|c| c.is_ascii_digit()).count();
            let digits = &a[1..de];
            let mut mult = 1u64;
            let mut bytes = false;
            let mut extra = Vec::new();
            let mut ok = true;
            for c in a[de..].chars() {
                match c {
                    'c' => bytes = true,
                    'l' => bytes = false,
                    'b' => {
                        mult = 512;
                        bytes = true
                    }
                    'k' => {
                        mult = 1024;
                        bytes = true
                    }
                    'm' => {
                        mult = 1 << 20;
                        bytes = true
                    }
                    'q' | 'v' | 'z' => extra.push(format!("-{c}")),
                    _ => ok = false,
                }
            }
            if ok {
                let n = digits.parse::<u64>().unwrap_or(u64::MAX).saturating_mul(mult);
                let mut nv = vec![args[0].clone(), if bytes { "-c".into() } else { "-n".into() }, n.to_string()];
                nv.extend(extra);
                nv.extend(args[2..].iter().cloned());
                v = nv;
            }
        }
    }
    v
}

/// Start offset of the last `n` records in `data`.
fn last_lines_start(data: &[u8], n: u64, delim: u8) -> usize {
    if n == 0 {
        return data.len();
    }
    let mut end = data.len();
    if end > 0 && data[end - 1] == delim {
        end -= 1;
    }
    let mut count = 0u64;
    while let Some(i) = memrchr(delim, &data[..end]) {
        count += 1;
        if count == n {
            return i + 1;
        }
        end = i;
    }
    0
}

/// Same, reading a regular file backwards in blocks.
fn file_last_lines_start(f: &mut File, size: u64, n: u64, delim: u8) -> io::Result<u64> {
    if n == 0 {
        return Ok(size);
    }
    let mut buf = vec![0u8; BUF];
    let mut pos = size;
    let mut count = 0u64;
    let mut first = true;
    while pos > 0 {
        let len = (BUF as u64).min(pos) as usize;
        pos -= len as u64;
        f.seek(SeekFrom::Start(pos))?;
        f.read_exact(&mut buf[..len])?;
        let mut end = len;
        if first {
            first = false;
            if end > 0 && buf[end - 1] == delim {
                end -= 1;
            }
        }
        while let Some(i) = memrchr(delim, &buf[..end]) {
            count += 1;
            if count == n {
                return Ok(pos + i as u64 + 1);
            }
            end = i;
        }
    }
    Ok(0)
}

fn head_one(src: &mut Input, mode: HeadMode, delim: u8, out: &mut dyn Write) -> FR<()> {
    let mut buf = vec![0u8; BUF];
    match mode {
        HeadMode::Bytes(n) => {
            copy_limit(src, out, n, &mut buf)?;
        }
        HeadMode::Lines(n) => {
            let mut left = n;
            while left > 0 {
                if qcore::interrupted() {
                    return Err(Fail::Int);
                }
                let k = rd(read_some(src, &mut buf))?;
                if k == 0 {
                    break;
                }
                let mut pos = 0;
                while left > 0 {
                    match memchr(delim, &buf[pos..k]) {
                        Some(i) => {
                            pos += i + 1;
                            left -= 1;
                        }
                        None => {
                            pos = k;
                            break;
                        }
                    }
                }
                wr(out.write_all(&buf[..pos]))?;
            }
        }
        HeadMode::ElideBytes(n) => {
            if let Some(size) = regular_file(src) {
                let keep = size.saturating_sub(n);
                copy_limit(src, out, keep, &mut buf)?;
            } else {
                let mut data = Vec::new();
                rd(src.read_to_end(&mut data))?;
                let keep = data.len().saturating_sub(n.min(usize::MAX as u64) as usize);
                wr(out.write_all(&data[..keep]))?;
            }
        }
        HeadMode::ElideLines(n) => {
            if let Some(size) = regular_file(src) {
                let start = match src {
                    Input::File(f) => {
                        let s = rd(file_last_lines_start(f, size, n, delim))?;
                        rd(f.seek(SeekFrom::Start(0)))?;
                        s
                    }
                    _ => 0,
                };
                copy_limit(src, out, start, &mut buf)?;
            } else {
                let mut data = Vec::new();
                rd(src.read_to_end(&mut data))?;
                let cut = last_lines_start(&data, n, delim);
                wr(out.write_all(&data[..cut]))?;
            }
        }
    }
    Ok(())
}

pub fn head(args: &[String], ctx: &mut Ctx) -> i32 {
    const LONG: &[LongOpt] = &[
        lo("bytes", Req, 'c'),
        lo("lines", Req, 'n'),
        lo("quiet", No, 'q'),
        lo("silent", No, 'q'),
        lo("verbose", No, 'v'),
        lo("zero-terminated", No, 'z'),
    ];
    let args = head_legacy(args);
    let mut mode = HeadMode::Lines(10);
    let mut quiet = false;
    let mut verbose = false;
    let mut delim = b'\n';
    let mut g = Getopt::new(&args, "c:n:qvz", LONG);
    while let Some(r) = g.next() {
        match r {
            Err(e) => {
                usage_err(ctx.stderr, "head", e);
                return 1;
            }
            Ok((c, v)) => match c {
                'c' | 'n' => {
                    let s = v.unwrap_or_default();
                    match parse_count(&s) {
                        Some((sign, n)) => {
                            mode = match (c, sign == '-') {
                                ('c', false) => HeadMode::Bytes(n),
                                ('c', true) => HeadMode::ElideBytes(n),
                                (_, false) => HeadMode::Lines(n),
                                (_, true) => HeadMode::ElideLines(n),
                            }
                        }
                        None => {
                            let what = if c == 'c' { "bytes" } else { "lines" };
                            err(ctx.stderr, "head", format!("invalid number of {what}: {}", squote(&s)));
                            return 1;
                        }
                    }
                }
                'q' => {
                    quiet = true;
                    verbose = false
                }
                'v' => {
                    verbose = true;
                    quiet = false
                }
                'z' => delim = 0,
                HELP => return help(ctx.stdout, HEAD_USAGE),
                VERSION_OPT => return version(ctx.stdout, "head"),
                _ => {}
            },
        }
    }
    let mut files = g.operands();
    if files.is_empty() {
        files.push("-".into());
    }
    let headers = verbose || (files.len() > 1 && !quiet);
    let mut status = 0;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    let mut first = true;
    for f in &files {
        let mut src = match open_in(&mut *ctx.stdin, ctx.cwd, f) {
            Ok(s) => s,
            Err(e) => {
                err(ctx.stderr, "head", format!("cannot open {} for reading: {}", squote(f), qcore::strerror(&e)));
                status = 1;
                continue;
            }
        };
        if headers {
            let r = write!(out, "{}==> {} <==\n", if first { "" } else { "\n" }, disp_name(f));
            if let Err(e) = r {
                return write_failed(ctx.stderr, "head", &e);
            }
        }
        first = false;
        if let Err(fl) = head_one(&mut src, mode, delim, &mut out) {
            if let Some(code) = handle_fail(ctx.stderr, "head", f, fl) {
                return code;
            }
            status = 1;
        }
    }
    if let Err(e) = out.flush() {
        return write_failed(ctx.stderr, "head", &e);
    }
    status
}

// ===========================================================================
// tail
// ===========================================================================

const TAIL_USAGE: &str = "Usage: tail [OPTION]... [FILE]...
Print the last 10 lines of each FILE to standard output.

  -c, --bytes=[+]NUM       output the last NUM bytes; or use -c +NUM to
                           output starting with byte NUM of each file
  -f, --follow[={name|descriptor}]
                           output appended data as the file grows
  -F                       same as --follow=name --retry
  -n, --lines=[+]NUM       output the last NUM lines, instead of the last 10;
                           or use -n +NUM to skip NUM-1 lines at the start
      --pid=PID            with -f, terminate after process ID, PID dies
  -q, --quiet, --silent    never output headers giving file names
      --retry              keep trying to open a file if it is inaccessible
  -s, --sleep-interval=N   with -f, sleep for approximately N seconds
                           (default 1.0) between iterations
  -v, --verbose            always output headers giving file names
  -z, --zero-terminated    line delimiter is NUL, not newline
";

#[derive(Clone, Copy, Debug, PartialEq)]
enum TailMode {
    LastLines(u64),
    FromLine(u64),
    LastBytes(u64),
    FromByte(u64),
}

/// Rewrite obsolete `-NUM[bcl][f]` / `+NUM[bcl][f]` first argument.
fn tail_legacy(args: &[String]) -> Vec<String> {
    let Some(a) = args.get(1) else { return args.to_vec() };
    let b = a.as_bytes();
    if b.len() < 2 || (b[0] != b'-' && b[0] != b'+') {
        return args.to_vec();
    }
    let de = 1 + b[1..].iter().take_while(|c| c.is_ascii_digit()).count();
    let digits = &a[1..de];
    let rest = &a[de..];
    let (unit, follow) = match rest {
        "" => ('l', false),
        "f" => ('l', true),
        "b" | "c" | "l" => (rest.as_bytes()[0] as char, false),
        "bf" | "cf" | "lf" => (rest.as_bytes()[0] as char, true),
        _ => return args.to_vec(),
    };
    if digits.is_empty() && (b[0] == b'-' || rest.is_empty()) {
        // `-f`, `-c` are ordinary options; bare `+` is a file name.
        return args.to_vec();
    }
    let mut n: u64 = if digits.is_empty() { 10 } else { digits.parse().unwrap_or(u64::MAX) };
    let opt = if unit == 'l' { "-n" } else { "-c" };
    if unit == 'b' {
        n = n.saturating_mul(512);
    }
    let mut v = vec![args[0].clone(), opt.to_string(), format!("{}{}", b[0] as char, n)];
    if follow {
        v.push("-f".into());
    }
    v.extend(args[2..].iter().cloned());
    v
}

fn tail_stream(src: &mut Input, mode: TailMode, delim: u8, out: &mut dyn Write) -> FR<()> {
    let mut buf = vec![0u8; BUF];
    match mode {
        TailMode::FromByte(n) => {
            let mut skip = n.saturating_sub(1);
            while skip > 0 {
                if qcore::interrupted() {
                    return Err(Fail::Int);
                }
                let want = (BUF as u64).min(skip) as usize;
                let k = rd(read_some(src, &mut buf[..want]))?;
                if k == 0 {
                    return Ok(());
                }
                skip -= k as u64;
            }
            copy_all(src, out, &mut buf)?;
        }
        TailMode::FromLine(n) => {
            let mut skip = n.saturating_sub(1);
            loop {
                if qcore::interrupted() {
                    return Err(Fail::Int);
                }
                let k = rd(read_some(src, &mut buf))?;
                if k == 0 {
                    return Ok(());
                }
                let mut pos = 0;
                while skip > 0 {
                    match memchr(delim, &buf[pos..k]) {
                        Some(i) => {
                            pos += i + 1;
                            skip -= 1;
                        }
                        None => {
                            pos = k;
                            break;
                        }
                    }
                }
                if skip == 0 {
                    wr(out.write_all(&buf[pos..k]))?;
                    break;
                }
            }
            copy_all(src, out, &mut buf)?;
        }
        TailMode::LastBytes(n) => {
            let mut data: Vec<u8> = Vec::new();
            let keep = n.min(usize::MAX as u64 / 2) as usize;
            loop {
                if qcore::interrupted() {
                    return Err(Fail::Int);
                }
                let k = rd(read_some(src, &mut buf))?;
                if k == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..k]);
                if data.len() > keep.saturating_mul(2).max(BUF * 4) {
                    let cut = data.len() - keep;
                    data.drain(..cut);
                }
            }
            let start = data.len().saturating_sub(keep);
            wr(out.write_all(&data[start..]))?;
        }
        TailMode::LastLines(n) => {
            // Keep a deque of chunks holding at least n+1 delimiters.
            let mut chunks: std::collections::VecDeque<(Vec<u8>, u64)> = std::collections::VecDeque::new();
            let mut total = 0u64;
            loop {
                if qcore::interrupted() {
                    return Err(Fail::Int);
                }
                let mut chunk = vec![0u8; BUF];
                let k = rd(read_some(src, &mut chunk))?;
                if k == 0 {
                    break;
                }
                chunk.truncate(k);
                let c = memcount(delim, &chunk) as u64;
                total += c;
                chunks.push_back((chunk, c));
                while let Some(front) = chunks.front() {
                    if chunks.len() > 1 && total - front.1 > n {
                        total -= front.1;
                        chunks.pop_front();
                    } else {
                        break;
                    }
                }
            }
            let mut data = Vec::with_capacity(chunks.iter().map(|c| c.0.len()).sum());
            for (c, _) in &chunks {
                data.extend_from_slice(c);
            }
            let s = last_lines_start(&data, n, delim);
            wr(out.write_all(&data[s..]))?;
        }
    }
    Ok(())
}

/// Print the initial tail; returns the file position reached (for -f).
fn tail_one(src: &mut Input, mode: TailMode, delim: u8, out: &mut dyn Write) -> FR<u64> {
    if let Some(size) = regular_file(src) {
        let mut buf = vec![0u8; BUF];
        if let Input::File(f) = src {
            let start = match mode {
                TailMode::LastLines(n) => rd(file_last_lines_start(f, size, n, delim))?,
                TailMode::LastBytes(n) => size.saturating_sub(n),
                TailMode::FromByte(n) => n.saturating_sub(1).min(size),
                TailMode::FromLine(_) => {
                    tail_stream(src, mode, delim, out)?;
                    if let Input::File(f) = src {
                        return rd(f.stream_position());
                    }
                    return Ok(size);
                }
            };
            rd(f.seek(SeekFrom::Start(start)))?;
            let n = copy_all(f, out, &mut buf)?;
            return Ok(start + n);
        }
    }
    tail_stream(src, mode, delim, out)?;
    Ok(0)
}

#[allow(clippy::upper_case_acronyms)]
type HANDLE = *mut std::ffi::c_void;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn WaitForSingleObject(h: HANDLE, ms: u32) -> u32;
}

/// True while process `pid` exists.
fn pid_alive(pid: u32) -> bool {
    // SAFETY: plain handle open/wait/close.
    unsafe {
        let h = crate::win::OpenProcess(crate::win::SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return crate::win::GetLastError() != 87;
        }
        let r = WaitForSingleObject(h, 0);
        crate::win::CloseHandle(h);
        r != 0
    }
}

/// One followed file.
pub(crate) struct Follower {
    pub name: String,
    pub path: PathBuf,
    pub file: Option<File>,
    pub pos: u64,
    pub id: Option<(u64, u64)>,
    pub gone: bool,
}

impl Follower {
    /// Check for new data; appends it to `data`. Diagnostics to `errw`.
    pub fn poll(&mut self, by_name: bool, data: &mut Vec<u8>, errw: &mut dyn Write) -> io::Result<()> {
        if by_name {
            match std::fs::metadata(&self.path) {
                Err(_) => {
                    if !self.gone {
                        let _ = writeln!(
                            errw,
                            "tail: {} has become inaccessible: No such file or directory",
                            squote(&self.name)
                        );
                        self.gone = true;
                        self.file = None;
                    }
                    return Ok(());
                }
                Ok(md) if md.is_file() => {
                    let id = crate::meta::file_id(&self.path, true);
                    if self.gone || self.file.is_none() {
                        if let Ok(f) = File::open(&self.path) {
                            if self.gone {
                                let _ = writeln!(errw, "tail: {} has appeared;  following new file", squote(&self.name));
                            }
                            self.file = Some(f);
                            self.pos = 0;
                            self.id = id;
                            self.gone = false;
                        } else {
                            return Ok(());
                        }
                    } else if id.is_some() && self.id.is_some() && id != self.id {
                        if let Ok(f) = File::open(&self.path) {
                            let _ = writeln!(errw, "tail: {} has been replaced;  following new file", squote(&self.name));
                            self.file = Some(f);
                            self.pos = 0;
                            self.id = id;
                        }
                    }
                }
                Ok(_) => return Ok(()),
            }
        }
        let Some(f) = self.file.as_mut() else { return Ok(()) };
        let size = f.metadata()?.len();
        if size < self.pos {
            let _ = writeln!(errw, "tail: {}: file truncated", self.name);
            self.pos = 0;
        }
        if size > self.pos {
            f.seek(SeekFrom::Start(self.pos))?;
            let want = size - self.pos;
            let before = data.len();
            f.take(want).read_to_end(data)?;
            self.pos += (data.len() - before) as u64;
        }
        Ok(())
    }
}

pub fn tail(args: &[String], ctx: &mut Ctx) -> i32 {
    const RETRY: char = '\u{E001}';
    const PID: char = '\u{E002}';
    const MAXU: char = '\u{E003}';
    const PRESUME: char = '\u{E004}';
    const LONG: &[LongOpt] = &[
        lo("bytes", Req, 'c'),
        lo("lines", Req, 'n'),
        lo("follow", Opt, 'f'),
        lo("quiet", No, 'q'),
        lo("silent", No, 'q'),
        lo("verbose", No, 'v'),
        lo("zero-terminated", No, 'z'),
        lo("sleep-interval", Req, 's'),
        lo("retry", No, RETRY),
        lo("pid", Req, PID),
        lo("max-unchanged-stats", Req, MAXU),
        lo("presume-input-pipe", No, PRESUME),
    ];
    let args = tail_legacy(args);
    let mut mode = TailMode::LastLines(10);
    let mut quiet = false;
    let mut verbose = false;
    let mut delim = b'\n';
    let mut follow = false;
    let mut by_name = false;
    let mut retry = false;
    let mut interval = std::time::Duration::from_secs(1);
    let mut pid: Option<u32> = None;
    let mut g = Getopt::new(&args, "c:n:fFqvzs:", LONG);
    while let Some(r) = g.next() {
        match r {
            Err(e) => {
                usage_err(ctx.stderr, "tail", e);
                return 1;
            }
            Ok((c, v)) => match c {
                'c' | 'n' => {
                    let s = v.unwrap_or_default();
                    match parse_count(&s) {
                        Some((sign, n)) => {
                            mode = match (c, sign == '+') {
                                ('c', false) => TailMode::LastBytes(n),
                                ('c', true) => TailMode::FromByte(n),
                                (_, false) => TailMode::LastLines(n),
                                (_, true) => TailMode::FromLine(n),
                            }
                        }
                        None => {
                            let what = if c == 'c' { "bytes" } else { "lines" };
                            err(ctx.stderr, "tail", format!("invalid number of {what}: {}", squote(&s)));
                            return 1;
                        }
                    }
                }
                'f' => {
                    follow = true;
                    match v.as_deref() {
                        None | Some("descriptor") => by_name = false,
                        Some("name") => by_name = true,
                        Some(o) => {
                            err(ctx.stderr, "tail", format!("invalid argument {} for '--follow'", squote(o)));
                            return 1;
                        }
                    }
                }
                'F' => {
                    follow = true;
                    by_name = true;
                    retry = true;
                }
                'q' => {
                    quiet = true;
                    verbose = false
                }
                'v' => {
                    verbose = true;
                    quiet = false
                }
                'z' => delim = 0,
                's' => {
                    let s = v.unwrap_or_default();
                    match s.parse::<f64>() {
                        Ok(x) if x >= 0.0 && x.is_finite() => interval = std::time::Duration::from_secs_f64(x),
                        _ => {
                            err(ctx.stderr, "tail", format!("invalid number of seconds: {}", squote(&s)));
                            return 1;
                        }
                    }
                }
                RETRY => retry = true,
                PID => {
                    let s = v.unwrap_or_default();
                    match s.parse::<u32>() {
                        Ok(p) => pid = Some(p),
                        Err(_) => {
                            err(ctx.stderr, "tail", format!("invalid PID: {}", squote(&s)));
                            return 1;
                        }
                    }
                }
                MAXU | PRESUME => {}
                HELP => return help(ctx.stdout, TAIL_USAGE),
                VERSION_OPT => return version(ctx.stdout, "tail"),
                _ => {}
            },
        }
    }
    let mut files = g.operands();
    if files.is_empty() {
        files.push("-".into());
    }
    let headers = verbose || (files.len() > 1 && !quiet);
    let mut status = 0;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    let mut first = true;
    let mut fols: Vec<Follower> = Vec::new();
    for f in &files {
        let is_std = f == "-" || matches!(qcore::special_dev(f), Some(qcore::Dev::Stdin));
        let mut src = match open_in(&mut *ctx.stdin, ctx.cwd, f) {
            Ok(s) => s,
            Err(e) => {
                err(ctx.stderr, "tail", format!("cannot open {} for reading: {}", squote(f), qcore::strerror(&e)));
                status = 1;
                if follow && retry && !is_std {
                    fols.push(Follower {
                        name: f.clone(),
                        path: qcore::resolve(ctx.cwd, f),
                        file: None,
                        pos: 0,
                        id: None,
                        gone: true,
                    });
                }
                continue;
            }
        };
        if headers {
            let r = write!(out, "{}==> {} <==\n", if first { "" } else { "\n" }, disp_name(f));
            if let Err(e) = r {
                return write_failed(ctx.stderr, "tail", &e);
            }
        }
        first = false;
        match tail_one(&mut src, mode, delim, &mut out) {
            Ok(pos) => {
                if follow && !is_std {
                    if let Input::File(file) = src {
                        let path = qcore::resolve(ctx.cwd, f);
                        let id = crate::meta::file_id(&path, true);
                        fols.push(Follower { name: f.clone(), path, file: Some(file), pos, id, gone: false });
                    }
                }
            }
            Err(fl) => {
                if let Some(code) = handle_fail(ctx.stderr, "tail", f, fl) {
                    return code;
                }
                status = 1;
            }
        }
    }
    if let Err(e) = out.flush() {
        return write_failed(ctx.stderr, "tail", &e);
    }
    if !follow || fols.is_empty() {
        if follow && fols.is_empty() && files.iter().any(|f| f != "-") && status != 0 {
            err(ctx.stderr, "tail", "no files remaining");
        }
        return status;
    }
    // Follow loop.
    let mut last_shown: usize = usize::MAX;
    if !fols.is_empty() {
        last_shown = fols.len() - 1;
    }
    let mut data = Vec::new();
    loop {
        if qcore::interrupted() {
            let _ = out.flush();
            return 130;
        }
        for (i, f) in fols.iter_mut().enumerate() {
            data.clear();
            if let Err(e) = f.poll(by_name, &mut data, &mut *ctx.stderr) {
                err(ctx.stderr, "tail", format!("{}: {}", f.name, qcore::strerror(&e)));
                f.file = None;
                if !by_name {
                    continue;
                }
            }
            if !data.is_empty() {
                let mut r = Ok(());
                if headers && last_shown != i {
                    r = write!(out, "\n==> {} <==\n", f.name);
                }
                if r.is_ok() {
                    r = out.write_all(&data);
                }
                if let Err(e) = r {
                    return write_failed(ctx.stderr, "tail", &e);
                }
                last_shown = i;
            }
        }
        if let Err(e) = out.flush() {
            return write_failed(ctx.stderr, "tail", &e);
        }
        if !by_name && fols.iter().all(|f| f.file.is_none()) {
            err(ctx.stderr, "tail", "no files remaining");
            return 1;
        }
        if let Some(p) = pid {
            if !pid_alive(p) {
                // One final poll already done above.
                return status;
            }
        }
        if !sleep_interruptible(interval) {
            return 130;
        }
    }
}

// ===========================================================================
// wc
// ===========================================================================

const WC_USAGE: &str = "Usage: wc [OPTION]... [FILE]...
  or:  wc [OPTION]... --files0-from=F
Print newline, word, and byte counts for each FILE, and a total line if
more than one FILE is specified.

  -c, --bytes            print the byte counts
  -m, --chars            print the character counts
  -l, --lines            print the newline counts
      --files0-from=F    read input from the files specified by
                           NUL-terminated names in file F
  -L, --max-line-length  print the maximum display width
  -w, --words            print the word counts
      --total=WHEN       when to print a line with total counts;
                           WHEN can be: auto, always, only, never
";

#[derive(Default, Clone, Copy, Debug, PartialEq)]
struct Counts {
    lines: u64,
    words: u64,
    chars: u64,
    bytes: u64,
    maxlen: u64,
}

#[derive(Clone, Copy)]
struct Want {
    lines: bool,
    words: bool,
    chars: bool,
    bytes: bool,
    maxlen: bool,
}

/// How many words start in `b`, after a word (`in_word`) or not. In blocks of 32
/// bytes, for which the compiler takes one instruction each.
fn word_starts(b: &[u8], in_word: &mut bool) -> u64 {
    let space = |c: u8| (c == b' ') | (c.wrapping_sub(b'\t') < 5);
    let (Some(&first), Some(&last)) = (b.first(), b.last()) else { return 0 };
    let mut n = u64::from(!space(first) & !*in_word);
    *in_word = !space(last);
    let (before, now) = (&b[..b.len() - 1], &b[1..]);
    let ((p, p_rest), (c, c_rest)) = (before.as_chunks::<32>(), now.as_chunks::<32>());
    // (255 blocks fit into the bytes of a sum.)
    for (p, c) in p.chunks(255).zip(c.chunks(255)) {
        let mut sum = [0u8; 32];
        for (p, c) in p.iter().zip(c) {
            for i in 0..32 {
                sum[i] += u8::from(space(p[i]) & !space(c[i]));
            }
        }
        n += sum.iter().map(|&s| u64::from(s)).sum::<u64>();
    }
    n + p_rest.iter().zip(c_rest).filter(|&(&p, &c)| space(p) & !space(c)).count() as u64
}

fn wc_count(src: &mut Input, w: Want) -> FR<Counts> {
    let mut c = Counts::default();
    if w.bytes && !w.lines && !w.words && !w.chars && !w.maxlen {
        if let Some(size) = regular_file(src) {
            c.bytes = size;
            return Ok(c);
        }
    }
    let mut buf = vec![0u8; 1 << 20];
    if !w.words && !w.chars && !w.maxlen {
        loop {
            if qcore::interrupted() {
                return Err(Fail::Int);
            }
            let n = rd(read_some(src, &mut buf))?;
            if n == 0 {
                return Ok(c);
            }
            c.bytes += n as u64;
            if w.lines {
                c.lines += memcount(b'\n', &buf[..n]) as u64;
            }
        }
    }
    let mut in_word = false;
    let mut linepos = 0u64;
    // A character split between reads (for -L's display width).
    let mut pend: Vec<u8> = Vec::with_capacity(4);
    loop {
        if qcore::interrupted() {
            return Err(Fail::Int);
        }
        let n = rd(read_some(src, &mut buf))?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        c.bytes += n as u64;
        c.lines += memcount(b'\n', chunk) as u64;
        if w.words {
            c.words += word_starts(chunk, &mut in_word);
        }
        if w.chars {
            c.chars += chunk.iter().filter(|&&b| (b & 0xC0) != 0x80).count() as u64;
        }
        if w.maxlen {
            for &b in chunk {
                if !pend.is_empty() {
                    if b & 0xC0 == 0x80 {
                        pend.push(b);
                        let need = match pend[0] {
                            0xE0..=0xEF => 3,
                            0xF0..=0xF7 => 4,
                            _ => 2,
                        };
                        if pend.len() < need {
                            continue;
                        }
                        let cw = std::str::from_utf8(&pend).ok().and_then(|s| s.chars().next()).map_or(1, qcore::width::char_width);
                        linepos += cw as u64;
                        pend.clear();
                        continue;
                    }
                    // Truncated sequence: one column, as an invalid byte.
                    linepos += 1;
                    pend.clear();
                }
                match b {
                    b'\n' | b'\r' | b'\x0c' => {
                        c.maxlen = c.maxlen.max(linepos);
                        linepos = 0;
                    }
                    b'\t' => linepos = (linepos / 8 + 1) * 8,
                    0x20..=0x7e => linepos += 1,
                    0xC2..=0xF4 => pend.push(b),
                    _ => {}
                }
            }
        }
    }
    if !pend.is_empty() {
        linepos += 1;
    }
    c.maxlen = c.maxlen.max(linepos);
    Ok(c)
}

fn wc_line(out: &mut dyn Write, c: &Counts, w: Want, width: usize, name: Option<&str>) -> io::Result<()> {
    let mut s = String::with_capacity(64);
    let mut first = true;
    let mut push = |v: u64, s: &mut String| {
        if !first {
            s.push(' ');
        }
        first = false;
        s.push_str(&format!("{v:>width$}"));
    };
    if w.lines {
        push(c.lines, &mut s);
    }
    if w.words {
        push(c.words, &mut s);
    }
    if w.chars {
        push(c.chars, &mut s);
    }
    if w.bytes {
        push(c.bytes, &mut s);
    }
    if w.maxlen {
        push(c.maxlen, &mut s);
    }
    if let Some(n) = name {
        s.push(' ');
        s.push_str(n);
    }
    s.push('\n');
    out.write_all(s.as_bytes())
}

pub fn wc(args: &[String], ctx: &mut Ctx) -> i32 {
    const FILES0: char = '\u{E001}';
    const TOTAL: char = '\u{E002}';
    const LONG: &[LongOpt] = &[
        lo("bytes", No, 'c'),
        lo("chars", No, 'm'),
        lo("lines", No, 'l'),
        lo("words", No, 'w'),
        lo("max-line-length", No, 'L'),
        lo("files0-from", Req, FILES0),
        lo("total", Req, TOTAL),
    ];
    let mut w = Want { lines: false, words: false, chars: false, bytes: false, maxlen: false };
    let mut files0: Option<String> = None;
    let mut total_mode = "auto".to_string();
    let mut g = Getopt::new(args, "cmlwL", LONG);
    while let Some(r) = g.next() {
        match r {
            Err(e) => {
                usage_err(ctx.stderr, "wc", e);
                return 1;
            }
            Ok((c, v)) => match c {
                'c' => w.bytes = true,
                'm' => w.chars = true,
                'l' => w.lines = true,
                'w' => w.words = true,
                'L' => w.maxlen = true,
                FILES0 => files0 = v,
                TOTAL => {
                    let s = v.unwrap_or_default();
                    let full = ["auto", "always", "only", "never"].iter().find(|x| x.starts_with(s.as_str()) && !s.is_empty());
                    match full {
                        Some(x) => total_mode = x.to_string(),
                        None => {
                            err(ctx.stderr, "wc", format!("invalid argument {} for '--total'", squote(&s)));
                            return 1;
                        }
                    }
                }
                HELP => return help(ctx.stdout, WC_USAGE),
                VERSION_OPT => return version(ctx.stdout, "wc"),
                _ => {}
            },
        }
    }
    if !(w.lines || w.words || w.chars || w.bytes || w.maxlen) {
        w.lines = true;
        w.words = true;
        w.bytes = true;
    }
    let mut status = 0;
    let operands = g.operands();
    let mut files: Vec<String> = Vec::new();
    let mut explicit = !operands.is_empty();
    if let Some(f0) = &files0 {
        if !operands.is_empty() {
            err(ctx.stderr, "wc", format!("extra operand {}", squote(&operands[0])));
            let _ = writeln!(ctx.stderr, "file operands cannot be combined with --files0-from");
            let _ = writeln!(ctx.stderr, "Try 'wc --help' for more information.");
            return 1;
        }
        match read_in(&mut *ctx.stdin, ctx.cwd, f0) {
            Ok(d) => {
                for n in d.split(|&b| b == 0) {
                    if !n.is_empty() {
                        files.push(String::from_utf8_lossy(n).into_owned());
                    }
                }
            }
            Err(e) => {
                err(ctx.stderr, "wc", format!("cannot open {} for reading: {}", squote(f0), qcore::strerror(&e)));
                return 1;
            }
        }
        explicit = true;
    } else {
        files = operands;
    }
    if files.is_empty() && files0.is_none() {
        files.push("-".into());
    }
    let nwant = [w.lines, w.words, w.chars, w.bytes, w.maxlen].iter().filter(|&&x| x).count();
    // Column width (GNU compute_number_width).
    let width = if files.is_empty() || (files.len() == 1 && nwant == 1) {
        1
    } else {
        let mut min_w = 1;
        let mut total: u64 = 0;
        for f in &files {
            if f == "-" || qcore::special_dev(f).is_some() {
                min_w = 7;
                continue;
            }
            match std::fs::metadata(qcore::resolve(ctx.cwd, f)) {
                Ok(m) if m.is_file() => total = total.saturating_add(m.len()),
                Ok(_) => min_w = 7,
                Err(_) => {}
            }
        }
        let mut wd = 1;
        while total >= 10 {
            total /= 10;
            wd += 1;
        }
        wd.max(min_w)
    };
    let print_total = match total_mode.as_str() {
        "always" | "only" => true,
        "never" => false,
        _ => files.len() > 1,
    };
    let only = total_mode == "only";
    let mut tot = Counts::default();
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    for f in &files {
        let name = if explicit { Some(f.as_str()) } else { None };
        let mut src = match open_in(&mut *ctx.stdin, ctx.cwd, f) {
            Ok(s) => s,
            Err(e) => {
                file_err(ctx.stderr, "wc", f, &e);
                status = 1;
                if e.kind() == io::ErrorKind::IsADirectory && !only {
                    if let Err(e) = wc_line(&mut out, &Counts::default(), w, width, name) {
                        return write_failed(ctx.stderr, "wc", &e);
                    }
                }
                continue;
            }
        };
        match wc_count(&mut src, w) {
            Ok(c) => {
                tot.lines += c.lines;
                tot.words += c.words;
                tot.chars += c.chars;
                tot.bytes += c.bytes;
                tot.maxlen = tot.maxlen.max(c.maxlen);
                if !only {
                    if let Err(e) = wc_line(&mut out, &c, w, width, name) {
                        return write_failed(ctx.stderr, "wc", &e);
                    }
                }
            }
            Err(fl) => {
                if let Some(code) = handle_fail(ctx.stderr, "wc", f, fl) {
                    return code;
                }
                status = 1;
            }
        }
    }
    if print_total {
        let r = if only { wc_line(&mut out, &tot, w, 1, None) } else { wc_line(&mut out, &tot, w, width, Some("total")) };
        if let Err(e) = r {
            return write_failed(ctx.stderr, "wc", &e);
        }
    }
    if let Err(e) = out.flush() {
        return write_failed(ctx.stderr, "wc", &e);
    }
    status
}

// ===========================================================================
// tee
// ===========================================================================

const TEE_USAGE: &str = "Usage: tee [OPTION]... [FILE]...
Copy standard input to each FILE, and also to standard output.

  -a, --append              append to the given FILEs, do not overwrite
  -i, --ignore-interrupts   ignore interrupt signals
  -p                        diagnose errors writing to non pipes
      --output-error[=MODE]   set behavior on write error.  See MODE below
";

pub fn tee(args: &[String], ctx: &mut Ctx) -> i32 {
    const OUTERR: char = '\u{E001}';
    const LONG: &[LongOpt] =
        &[lo("append", No, 'a'), lo("ignore-interrupts", No, 'i'), lo("output-error", Opt, OUTERR)];
    let mut append = false;
    let mut ignore_int = false;
    // Modes: 0 = default (die on EPIPE silently), 1 warn, 2 warn-nopipe, 3 exit, 4 exit-nopipe
    let mut mode = 0u8;
    let mut g = Getopt::new(args, "aip", LONG);
    while let Some(r) = g.next() {
        match r {
            Err(e) => {
                usage_err(ctx.stderr, "tee", e);
                return 1;
            }
            Ok((c, v)) => match c {
                'a' => append = true,
                'i' => ignore_int = true,
                'p' => mode = 2,
                OUTERR => {
                    mode = match v.as_deref() {
                        None | Some("warn-nopipe") => 2,
                        Some("warn") => 1,
                        Some("exit") => 3,
                        Some("exit-nopipe") => 4,
                        Some(o) => {
                            err(ctx.stderr, "tee", format!("invalid argument {} for '--output-error'", squote(o)));
                            return 1;
                        }
                    }
                }
                HELP => return help(ctx.stdout, TEE_USAGE),
                VERSION_OPT => return version(ctx.stdout, "tee"),
                _ => {}
            },
        }
    }
    let files = g.operands();
    let mut status = 0;
    // Destinations: None = closed (after error), Some(Output)
    enum Dst {
        Stdout,
        Stderr,
        Null,
        File(File),
        Clipboard(qcore::clipboard::Writer),
    }
    let mut dsts: Vec<(String, Option<Dst>)> = vec![("standard output".into(), Some(Dst::Stdout))];
    for f in &files {
        let d = match special_output(f) {
            Some(qcore::Dev::Stdout) => Some(Dst::Stdout),
            Some(qcore::Dev::Stderr) => Some(Dst::Stderr),
            Some(qcore::Dev::Null) => Some(Dst::Null),
            Some(qcore::Dev::Clipboard) => match qcore::clipboard::Writer::new(append) {
                Ok(w) => Some(Dst::Clipboard(w)),
                Err(e) => {
                    file_err(ctx.stderr, "tee", f, &e);
                    status = 1;
                    None
                }
            },
            _ => match create_output(ctx.cwd, f, append) {
                Ok(fh) => Some(Dst::File(fh)),
                Err(e) => {
                    file_err(ctx.stderr, "tee", f, &e);
                    status = 1;
                    None
                }
            },
        };
        if d.is_some() {
            dsts.push((f.clone(), d));
        }
    }
    let mut buf = vec![0u8; BUF];
    loop {
        if qcore::interrupted() && !ignore_int {
            return 130;
        }
        let n = match read_some(&mut *ctx.stdin, &mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                err(ctx.stderr, "tee", format!("read error: {}", qcore::strerror(&e)));
                return 1;
            }
        };
        let mut open = 0;
        for (name, d) in dsts.iter_mut() {
            let Some(dst) = d else { continue };
            let r = match dst {
                Dst::Stdout => ctx.stdout.write_all(&buf[..n]).and_then(|_| ctx.stdout.flush()),
                Dst::Stderr => ctx.stderr.write_all(&buf[..n]),
                Dst::Null => Ok(()),
                Dst::File(f) => f.write_all(&buf[..n]),
                Dst::Clipboard(w) => w.write_all(&buf[..n]),
            };
            if let Err(e) = r {
                let pipe = qcore::is_broken_pipe(&e);
                match mode {
                    0 => {
                        if pipe {
                            return EPIPE_STATUS;
                        }
                        file_err(ctx.stderr, "tee", name, &e);
                    }
                    2 | 4 if pipe => {}
                    _ => file_err(ctx.stderr, "tee", name, &e),
                }
                if mode == 3 || (mode == 4 && !pipe) {
                    return 1;
                }
                if !(pipe && (mode == 2 || mode == 4)) {
                    status = 1;
                }
                *d = None;
                continue;
            }
            open += 1;
        }
        if open == 0 {
            break;
        }
    }
    for (_, d) in dsts.iter_mut() {
        if let Some(Dst::File(f)) = d {
            if let Err(e) = f.flush() {
                err(ctx.stderr, "tee", qcore::strerror(&e));
                status = 1;
            }
        }
    }
    let _ = ctx.stdout.flush();
    status
}

// ===========================================================================
// Line-filter helper
// ===========================================================================

/// Run `f` on every line of every input (stdin if none). `f` gets the line
/// (including its newline, if any).
fn for_each_line<F>(prog: &str, files: &[String], ctx: &mut Ctx, mut f: F) -> i32
where
    F: FnMut(&[u8], &mut dyn Write) -> io::Result<()>,
{
    let mut files = files.to_vec();
    if files.is_empty() {
        files.push("-".into());
    }
    let mut status = 0;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    for name in &files {
        let src = match open_in(&mut *ctx.stdin, ctx.cwd, name) {
            Ok(s) => s,
            Err(e) => {
                file_err(ctx.stderr, prog, name, &e);
                status = 1;
                continue;
            }
        };
        let mut lr = LineReader::new(src);
        loop {
            if qcore::interrupted() {
                let _ = out.flush();
                return 130;
            }
            match lr.next_line() {
                Ok(Some(line)) => {
                    if let Err(e) = f(line, &mut out) {
                        return write_failed(ctx.stderr, prog, &e);
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    file_err(ctx.stderr, prog, name, &e);
                    status = 1;
                    break;
                }
            }
        }
    }
    if let Err(e) = out.flush() {
        return write_failed(ctx.stderr, prog, &e);
    }
    status
}

/// Simple option loop for filters whose only options are --help/--version
/// plus the given spec; returns Err(exit) on help/version/error.
macro_rules! std_opts {
    ($g:ident, $ctx:ident, $prog:expr, $usage:expr, |$c:ident, $v:ident| $body:block) => {
        while let Some(r) = $g.next() {
            match r {
                Err(e) => {
                    usage_err($ctx.stderr, $prog, e);
                    return 1;
                }
                Ok(($c, $v)) => match $c {
                    HELP => return help($ctx.stdout, $usage),
                    VERSION_OPT => return version($ctx.stdout, $prog),
                    _ => $body,
                },
            }
        }
    };
}

// ===========================================================================
// rev
// ===========================================================================

pub fn rev(args: &[String], ctx: &mut Ctx) -> i32 {
    const USAGE: &str = "Usage: rev [FILE]...\nReverse lines characterwise.\n";
    let mut g = Getopt::new(args, "", &[]);
    std_opts!(g, ctx, "rev", USAGE, |_c, _v| {});
    let files = g.operands();
    let mut tmp: Vec<u8> = Vec::new();
    for_each_line("rev", &files, ctx, |line, out| {
        let has_nl = line.last() == Some(&b'\n');
        let body = if has_nl { &line[..line.len() - 1] } else { line };
        tmp.clear();
        match std::str::from_utf8(body) {
            Ok(s) if !s.is_ascii() => {
                let mut b = [0u8; 4];
                for ch in s.chars().rev() {
                    tmp.extend_from_slice(ch.encode_utf8(&mut b).as_bytes());
                }
            }
            _ => {
                tmp.extend(body.iter().rev());
            }
        }
        if has_nl {
            tmp.push(b'\n');
        }
        out.write_all(&tmp)
    })
}

// ===========================================================================
// fold
// ===========================================================================

const FOLD_USAGE: &str = "Usage: fold [OPTION]... [FILE]...
Wrap input lines in each FILE, writing to standard output.

  -b, --bytes         count bytes rather than columns
  -s, --spaces        break at spaces
  -w, --width=WIDTH   use WIDTH columns instead of 80
";

/// Rewrite legacy `-NUM` into `-w NUM`.
fn legacy_num_to(args: &[String], opt: &str) -> Vec<String> {
    let mut v = Vec::with_capacity(args.len() + 1);
    let mut done = false;
    for (i, a) in args.iter().enumerate() {
        if i > 0 && !done {
            if a == "--" {
                done = true;
            } else if a.len() > 1 && a.starts_with('-') && a[1..].bytes().all(|b| b.is_ascii_digit()) {
                v.push(opt.to_string());
                v.push(a[1..].to_string());
                continue;
            }
        }
        v.push(a.clone());
    }
    v
}

/// Length of the character starting `b` (an invalid byte counts as one).
fn utf8_unit(b: &[u8]) -> usize {
    let n = match b[0] {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return 1,
    };
    if b.len() >= n && std::str::from_utf8(&b[..n]).is_ok() { n } else { 1 }
}

/// Column after the character `u` (POSIX: fold counts display columns;
/// with -b, bytes).
fn fold_adjust(col: usize, u: &[u8], bytes: bool) -> usize {
    if bytes {
        return col + u.len();
    }
    match u[0] {
        b'\x08' => col.saturating_sub(1),
        b'\r' => 0,
        b'\t' => col + 8 - col % 8,
        _ if u.len() == 1 => col + 1,
        _ => col + std::str::from_utf8(u).ok().and_then(|s| s.chars().next()).map_or(1, qcore::width::char_width),
    }
}

fn fold_line(body: &[u8], width: usize, bytes: bool, spaces: bool, out: &mut dyn Write, buf: &mut Vec<u8>) -> io::Result<()> {
    buf.clear();
    let mut col = 0usize;
    let mut i = 0;
    let unit = |b: &[u8]| if bytes { 1 } else { utf8_unit(b) };
    while i < body.len() {
        let u = &body[i..i + unit(&body[i..])];
        let ncol = fold_adjust(col, u, bytes);
        if ncol > width {
            if spaces {
                if let Some(p) = buf.iter().rposition(|&b| b == b' ' || b == b'\t') {
                    out.write_all(&buf[..=p])?;
                    out.write_all(b"\n")?;
                    buf.drain(..=p);
                    col = 0;
                    let mut j = 0;
                    while j < buf.len() {
                        let n = unit(&buf[j..]);
                        col = fold_adjust(col, &buf[j..j + n], bytes);
                        j += n;
                    }
                    continue;
                }
            }
            if buf.is_empty() {
                buf.extend_from_slice(u);
                col = ncol;
                i += u.len();
                continue;
            }
            out.write_all(buf)?;
            out.write_all(b"\n")?;
            buf.clear();
            col = 0;
            continue;
        }
        buf.extend_from_slice(u);
        col = ncol;
        i += u.len();
    }
    out.write_all(buf)
}

pub fn fold(args: &[String], ctx: &mut Ctx) -> i32 {
    const LONG: &[LongOpt] = &[lo("bytes", No, 'b'), lo("spaces", No, 's'), lo("width", Req, 'w')];
    let args = legacy_num_to(args, "-w");
    let mut bytes = false;
    let mut spaces = false;
    let mut width = 80usize;
    let mut g = Getopt::new(&args, "bsw:", LONG);
    while let Some(r) = g.next() {
        match r {
            Err(e) => {
                usage_err(ctx.stderr, "fold", e);
                return 1;
            }
            Ok((c, v)) => match c {
                'b' => bytes = true,
                's' => spaces = true,
                'w' => {
                    let s = v.unwrap_or_default();
                    match s.parse::<usize>() {
                        Ok(n) if n > 0 => width = n,
                        _ => {
                            err(ctx.stderr, "fold", format!("invalid number of columns: {}", squote(&s)));
                            return 1;
                        }
                    }
                }
                HELP => return help(ctx.stdout, FOLD_USAGE),
                VERSION_OPT => return version(ctx.stdout, "fold"),
                _ => {}
            },
        }
    }
    let files = g.operands();
    let mut buf = Vec::new();
    for_each_line("fold", &files, ctx, |line, out| {
        let has_nl = line.last() == Some(&b'\n');
        let body = if has_nl { &line[..line.len() - 1] } else { line };
        fold_line(body, width, bytes, spaces, out, &mut buf)?;
        if has_nl {
            out.write_all(b"\n")?;
        }
        Ok(())
    })
}

// ===========================================================================
// expand / unexpand
// ===========================================================================

/// Tab stops: either every N columns, or an explicit list (then
/// `repeat` extends the last interval if set via `/N`).
#[derive(Clone, Debug)]
struct Tabs {
    list: Vec<usize>,
    every: usize,
    /// `+N` / `/N` suffix: after the list, stops every N.
    tail_every: usize,
}

impl Tabs {
    fn parse(specs: &[String]) -> Result<Tabs, String> {
        let mut list = Vec::new();
        let mut tail_every = 0;
        for spec in specs {
            for part in spec.split([',', ' ']).filter(|s| !s.is_empty()) {
                if let Some(r) = part.strip_prefix('/').or_else(|| part.strip_prefix('+')) {
                    let n: usize = r.parse().map_err(|_| format!("tab size contains invalid character(s): {}", squote(part)))?;
                    if n == 0 {
                        return Err("tab size cannot be 0".into());
                    }
                    tail_every = n;
                    continue;
                }
                let n: usize = part.parse().map_err(|_| format!("tab size contains invalid character(s): {}", squote(part)))?;
                if n == 0 {
                    return Err("tab size cannot be 0".into());
                }
                if let Some(&l) = list.last() {
                    if n <= l {
                        return Err("tab sizes must be ascending".into());
                    }
                }
                list.push(n);
            }
        }
        if list.is_empty() {
            return Ok(Tabs { list, every: if tail_every > 0 { tail_every } else { 8 }, tail_every: 0 });
        }
        if list.len() == 1 && tail_every == 0 {
            return Ok(Tabs { every: list[0], list: Vec::new(), tail_every: 0 });
        }
        Ok(Tabs { list, every: 0, tail_every })
    }

    /// Next tab stop strictly after `col`, or None (no more stops).
    fn next(&self, col: usize) -> Option<usize> {
        if self.list.is_empty() {
            return Some(col + self.every - col % self.every);
        }
        if let Some(&s) = self.list.iter().find(|&&s| s > col) {
            return Some(s);
        }
        if self.tail_every > 0 {
            let last = *self.list.last().unwrap_or(&0);
            let k = (col - last) / self.tail_every + 1;
            return Some(last + k * self.tail_every);
        }
        None
    }
}

/// Collect `-t` values and legacy `-N[,N]` options.
fn tab_args(args: &[String]) -> Vec<String> {
    let mut v = Vec::with_capacity(args.len());
    let mut done = false;
    for (i, a) in args.iter().enumerate() {
        if i > 0 && !done {
            if a == "--" {
                done = true;
            } else if a.len() > 1 && a.starts_with('-') && a.as_bytes()[1].is_ascii_digit() && a[1..].bytes().all(|b| b.is_ascii_digit() || b == b',') {
                v.push("-t".to_string());
                v.push(a[1..].to_string());
                continue;
            }
        }
        v.push(a.clone());
    }
    v
}

const EXPAND_USAGE: &str = "Usage: expand [OPTION]... [FILE]...
Convert tabs in each FILE to spaces, writing to standard output.

  -i, --initial    do not convert tabs after non blanks
  -t, --tabs=N     have tabs N characters apart, not 8
  -t, --tabs=LIST  use comma separated list of tab positions
";

pub fn expand(args: &[String], ctx: &mut Ctx) -> i32 {
    const LONG: &[LongOpt] = &[lo("initial", No, 'i'), lo("tabs", Req, 't')];
    let args = tab_args(args);
    let mut initial = false;
    let mut specs = Vec::new();
    let mut g = Getopt::new(&args, "it:", LONG);
    std_opts!(g, ctx, "expand", EXPAND_USAGE, |c, v| {
        match c {
            'i' => initial = true,
            't' => specs.push(v.unwrap_or_default()),
            _ => {}
        }
    });
    let tabs = match Tabs::parse(&specs) {
        Ok(t) => t,
        Err(e) => {
            err(ctx.stderr, "expand", e);
            return 1;
        }
    };
    let files = g.operands();
    let mut tmp = Vec::new();
    for_each_line("expand", &files, ctx, |line, out| {
        if memchr(b'\t', line).is_none() {
            return out.write_all(line);
        }
        tmp.clear();
        let mut col = 0usize;
        let mut leading = true;
        for &c in line {
            match c {
                b'\t' if !(initial && !leading) => {
                    let stop = tabs.next(col).unwrap_or(col + 1);
                    tmp.extend(std::iter::repeat_n(b' ', stop - col));
                    col = stop;
                }
                b'\x08' => {
                    tmp.push(c);
                    col = col.saturating_sub(1);
                }
                b'\n' => tmp.push(c),
                _ => {
                    if c != b' ' && c != b'\t' {
                        leading = false;
                    }
                    tmp.push(c);
                    if c & 0xC0 != 0x80 {
                        col += 1;
                    }
                }
            }
        }
        out.write_all(&tmp)
    })
}

const UNEXPAND_USAGE: &str = "Usage: unexpand [OPTION]... [FILE]...
Convert blanks in each FILE to tabs, writing to standard output.

  -a, --all        convert all blanks, instead of just initial blanks
      --first-only  convert only leading sequences of blanks (overrides -a)
  -t, --tabs=N     have tabs N characters apart instead of 8 (enables -a)
  -t, --tabs=LIST  use comma separated list of tab positions (enables -a)
";

/// One line, as GNU unexpand does it: a run of blanks that reaches a tab
/// stop becomes a tab. A single space just before a stop is held back: it
/// becomes a tab only if more blanks follow it, otherwise it stays a space.
fn unexpand_line(line: &[u8], tabs: &Tabs, all: bool, tmp: &mut Vec<u8>) {
    tmp.clear();
    let mut col = 0usize;
    let mut convert = true;
    let mut pending: Vec<u8> = Vec::new();
    let mut one_blank = false;
    // The start of a line counts as following a blank (as in GNU).
    let mut prev_blank = true;
    for &b in line {
        let mut c = b;
        let blank = c == b' ' || c == b'\t';
        if blank && convert {
            match tabs.next(col) {
                // Past the last stop: the rest of the line stays as it is.
                None => convert = false,
                Some(next) => {
                    if c == b'\t' {
                        col = next;
                        if let Some(p) = pending.first_mut() {
                            *p = b'\t';
                        }
                    } else {
                        col += 1;
                        if !(prev_blank && col == next) {
                            if col == next {
                                one_blank = true;
                            }
                            pending.push(c);
                            prev_blank = true;
                            continue;
                        }
                        // The run reaches a stop: one tab replaces it.
                        c = b'\t';
                        if let Some(p) = pending.first_mut() {
                            *p = b'\t';
                        }
                    }
                    // Keep a held-back single blank: it was before the
                    // previous stop, and is a tab now.
                    pending.truncate(one_blank as usize);
                }
            }
        } else if c == b'\x08' {
            col = col.saturating_sub(1);
        } else if c != b'\n' && c & 0xC0 != 0x80 {
            col += 1;
        }
        if !pending.is_empty() {
            if pending.len() > 1 && one_blank {
                pending[0] = b'\t';
            }
            tmp.extend_from_slice(&pending);
            pending.clear();
            one_blank = false;
        }
        prev_blank = blank;
        if !blank && !all {
            convert = false;
        }
        tmp.push(c);
    }
    if !pending.is_empty() {
        if pending.len() > 1 && one_blank {
            pending[0] = b'\t';
        }
        tmp.extend_from_slice(&pending);
    }
}

pub fn unexpand(args: &[String], ctx: &mut Ctx) -> i32 {
    const FIRST: char = '\u{E001}';
    const LONG: &[LongOpt] = &[lo("all", No, 'a'), lo("first-only", No, FIRST), lo("tabs", Req, 't')];
    let args = tab_args(args);
    let mut all = false;
    let mut first_only = false;
    let mut specs = Vec::new();
    let mut g = Getopt::new(&args, "at:", LONG);
    std_opts!(g, ctx, "unexpand", UNEXPAND_USAGE, |c, v| {
        match c {
            'a' => all = true,
            FIRST => first_only = true,
            't' => {
                specs.push(v.unwrap_or_default());
                all = true;
            }
            _ => {}
        }
    });
    if first_only {
        all = false;
    }
    let tabs = match Tabs::parse(&specs) {
        Ok(t) => t,
        Err(e) => {
            err(ctx.stderr, "unexpand", e);
            return 1;
        }
    };
    let files = g.operands();
    let mut tmp = Vec::new();
    for_each_line("unexpand", &files, ctx, |line, out| {
        unexpand_line(line, &tabs, all, &mut tmp);
        out.write_all(&tmp)
    })
}

// ===========================================================================
// nl
// ===========================================================================

const NL_USAGE: &str = "Usage: nl [OPTION]... [FILE]...
Write each FILE to standard output, with line numbers added.

  -b, --body-numbering=STYLE      use STYLE for numbering body lines
  -d, --section-delimiter=CC      use CC for logical page delimiters
  -f, --footer-numbering=STYLE    use STYLE for numbering footer lines
  -h, --header-numbering=STYLE    use STYLE for numbering header lines
  -i, --line-increment=NUMBER     line number increment at each line
  -l, --join-blank-lines=NUMBER   group of NUMBER empty lines counted as one
  -n, --number-format=FORMAT      insert line numbers according to FORMAT
  -p, --no-renumber               do not reset line numbers for each section
  -s, --number-separator=STRING   add STRING after (possible) line number
  -v, --starting-line-number=NUMBER  first line number for each section
  -w, --number-width=NUMBER       use NUMBER columns for line numbers

STYLE is one of: a (all lines), t (nonempty lines), n (no lines),
pBRE (lines matching BRE).  FORMAT is one of: ln, rn, rz.
";

enum NlStyle {
    All,
    NonEmpty,
    None,
    Re(qregex::Regex),
}

fn nl_style(s: &str) -> Result<NlStyle, String> {
    match s {
        "a" => Ok(NlStyle::All),
        "t" => Ok(NlStyle::NonEmpty),
        "n" => Ok(NlStyle::None),
        _ => {
            if let Some(re) = s.strip_prefix('p') {
                qregex::Regex::new(re, qregex::Syntax::Basic).map(NlStyle::Re).map_err(|e| e.to_string())
            } else {
                Err(format!("invalid numbering style: {}", squote(s)))
            }
        }
    }
}

pub fn nl(args: &[String], ctx: &mut Ctx) -> i32 {
    const LONG: &[LongOpt] = &[
        lo("body-numbering", Req, 'b'),
        lo("section-delimiter", Req, 'd'),
        lo("footer-numbering", Req, 'f'),
        lo("header-numbering", Req, 'h'),
        lo("line-increment", Req, 'i'),
        lo("join-blank-lines", Req, 'l'),
        lo("number-format", Req, 'n'),
        lo("no-renumber", No, 'p'),
        lo("number-separator", Req, 's'),
        lo("starting-line-number", Req, 'v'),
        lo("number-width", Req, 'w'),
    ];
    let mut styles = [NlStyle::None, NlStyle::NonEmpty, NlStyle::None]; // header, body, footer
    let mut delim: Vec<u8> = b"\\:".to_vec();
    let mut incr: i64 = 1;
    let mut join: u64 = 1;
    let mut fmt = "rn".to_string();
    let mut renumber = true;
    let mut sep: Vec<u8> = b"\t".to_vec();
    let mut start: i64 = 1;
    let mut width: usize = 6;
    let mut g = Getopt::new(args, "b:d:f:h:i:l:n:ps:v:w:", LONG);
    while let Some(r) = g.next() {
        let (c, v) = match r {
            Err(e) => {
                usage_err(ctx.stderr, "nl", e);
                return 1;
            }
            Ok(x) => x,
        };
        let v = v.unwrap_or_default();
        let bad = |ctx: &mut Ctx, what: &str| {
            err(ctx.stderr, "nl", format!("invalid {what}: {}", squote(&v)));
            1
        };
        match c {
            'b' | 'f' | 'h' => match nl_style(&v) {
                Ok(s) => styles[match c {
                    'h' => 0,
                    'b' => 1,
                    _ => 2,
                }] = s,
                Err(e) => {
                    err(ctx.stderr, "nl", e);
                    return 1;
                }
            },
            'd' => {
                let b = v.as_bytes();
                delim = match b.len() {
                    0 => Vec::new(),
                    1 => vec![b[0], b':'],
                    _ => b.to_vec(),
                };
            }
            'i' => match v.parse() {
                Ok(n) => incr = n,
                Err(_) => return bad(ctx, "line number increment"),
            },
            'l' => match v.parse::<u64>() {
                Ok(n) if n > 0 => join = n,
                _ => return bad(ctx, "line number of blank lines"),
            },
            'n' => match v.as_str() {
                "ln" | "rn" | "rz" => fmt = v.clone(),
                _ => return bad(ctx, "line numbering format"),
            },
            'p' => renumber = false,
            's' => sep = v.as_bytes().to_vec(),
            'v' => match v.parse() {
                Ok(n) => start = n,
                Err(_) => return bad(ctx, "starting line number"),
            },
            'w' => match v.parse::<usize>() {
                Ok(n) if n > 0 => width = n,
                _ => return bad(ctx, "line number field width"),
            },
            HELP => return help(ctx.stdout, NL_USAGE),
            VERSION_OPT => return version(ctx.stdout, "nl"),
            _ => {}
        }
    }
    let files = g.operands();
    let d3: Vec<u8> = delim.repeat(3);
    let d2: Vec<u8> = delim.repeat(2);
    let d1: Vec<u8> = delim.clone();
    let mut section = 1usize; // body
    let mut lineno = start;
    let mut blank_run = 0u64;
    let blank_prefix: Vec<u8> = vec![b' '; width + sep.len()];
    for_each_line("nl", &files, ctx, |line, out| {
        let has_nl = line.last() == Some(&b'\n');
        let body = if has_nl { &line[..line.len() - 1] } else { line };
        if !delim.is_empty() {
            let new_sec = if body == d3.as_slice() {
                Some(0)
            } else if body == d2.as_slice() {
                Some(1)
            } else if body == d1.as_slice() {
                Some(2)
            } else {
                None
            };
            if let Some(s) = new_sec {
                section = s;
                if s == 0 && renumber {
                    lineno = start;
                }
                blank_run = 0;
                return out.write_all(b"\n");
            }
        }
        let number = match &styles[section] {
            NlStyle::All => {
                if body.is_empty() {
                    blank_run += 1;
                    if blank_run >= join {
                        blank_run = 0;
                        true
                    } else {
                        false
                    }
                } else {
                    blank_run = 0;
                    true
                }
            }
            NlStyle::NonEmpty => !body.is_empty(),
            NlStyle::None => false,
            NlStyle::Re(re) => re.is_match(body),
        };
        if number {
            let s = match fmt.as_str() {
                "ln" => format!("{lineno:<width$}"),
                "rz" => {
                    if lineno < 0 {
                        format!("-{:0>w$}", -lineno, w = width.saturating_sub(1))
                    } else {
                        format!("{lineno:0>width$}")
                    }
                }
                _ => format!("{lineno:>width$}"),
            };
            out.write_all(s.as_bytes())?;
            out.write_all(&sep)?;
            lineno = lineno.wrapping_add(incr);
        } else {
            out.write_all(&blank_prefix)?;
        }
        out.write_all(line)?;
        if !has_nl {
            out.write_all(b"\n")?;
        }
        Ok(())
    })
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{TempDir, run, run_in};

    fn regex_ok() -> bool {
        std::panic::catch_unwind(|| qregex::Regex::new("a", qregex::Syntax::Basic).map(|r| r.is_match(b"a")))
            .map(|r| matches!(r, Ok(true)))
            .unwrap_or(false)
    }

    /// Words, counted in blocks and one byte after the other.
    #[test]
    fn words_in_blocks() {
        let mut x = 7u64;
        let text: Vec<u8> = (0..20_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                b"ab \n\t\x0b\x0c\r\xc4\x8d\x08\x0e\x1f\0"[x as usize % 14]
            })
            .collect();
        for piece in [1, 2, 31, 32, 33, 34, 64, 255, 8161, 8162, 20_000] {
            let (mut quick, mut slow) = ((0, false), (0, false));
            for b in text.chunks(piece) {
                quick.0 += word_starts(b, &mut quick.1);
                for c in b {
                    let space = matches!(c, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r');
                    slow = (slow.0 + u64::from(!space && !slow.1), !space);
                }
                assert_eq!(quick, slow, "{piece}");
            }
        }
        assert_eq!(word_starts(b"", &mut true), 0);
    }

    #[test]
    fn cat_basic() {
        assert_eq!(run(cat, &["cat"], b"abc\n").1, "abc\n");
        assert_eq!(run(cat, &["cat", "-n"], b"a\nb\n").1, "     1\ta\n     2\tb\n");
        assert_eq!(run(cat, &["cat", "-b"], b"a\n\nb\n").1, "     1\ta\n\n     2\tb\n");
        assert_eq!(run(cat, &["cat", "-s"], b"a\n\n\n\nb\n").1, "a\n\nb\n");
        assert_eq!(run(cat, &["cat", "-A"], b"a\tb\x01\x7f\xff\r\n").1, "a^Ib^A^?M-^?^M$\n");
        assert_eq!(run(cat, &["cat", "-E"], b"x\ny").1, "x$\ny");
        assert_eq!(run(cat, &["cat", "-T"], b"\t\n").1, "^I\n");
        assert_eq!(run(cat, &["cat", "-v"], b"\xe9\t").1, "M-i\t");
        let t = TempDir::new("cat");
        t.write("a", b"1\n2");
        t.write("b", b"3\n");
        std::fs::create_dir(t.join("d")).unwrap();
        let r = run_in(cat, &["cat", "-n", "a", "b"], b"", t.path());
        assert_eq!(r.out(), "     1\t1\n     2\t23\n");
        let r = run_in(cat, &["cat", "a", "nope", "d", "-", "b"], b"S", t.path());
        assert_eq!(r.out(), "1\n2S3\n");
        assert_eq!(r.code, 1);
        assert!(r.err.contains("cat: nope: No such file or directory"));
        assert!(r.err.contains("cat: d: Is a directory"));
        let (c, _, e) = run(cat, &["cat", "-Z"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("invalid option -- 'Z'"));
    }

    #[test]
    fn cat_dev_zero_limited() {
        // head -c over /dev/zero must terminate.
        let t = TempDir::new("headzero");
        let r = run_in(head, &["head", "-c", "10", "/dev/zero"], b"", t.path());
        assert_eq!(r.out, vec![0u8; 10]);
    }

    #[test]
    fn tac_basic() {
        assert_eq!(run(tac, &["tac"], b"a\nb\nc\n").1, "c\nb\na\n");
        assert_eq!(run(tac, &["tac"], b"a\nb").1, "ba\n");
        assert_eq!(run(tac, &["tac", "-b"], b"a\nb\n").1, "\n\nba");
        assert_eq!(run(tac, &["tac", "-s", ","], b"1,2,3,").1, "3,2,1,");
        assert_eq!(run(tac, &["tac", "-s", "XY"], b"aXYbXY").1, "bXYaXY");
        if regex_ok() {
            assert_eq!(run(tac, &["tac", "-r", "-s", "[0-9]"], b"a1b2").1, "b2a1");
        }
    }

    #[test]
    fn head_basic() {
        let input = b"1\n2\n3\n4\n5\n";
        assert_eq!(run(head, &["head", "-n", "2"], input).1, "1\n2\n");
        assert_eq!(run(head, &["head", "-2"], input).1, "1\n2\n");
        assert_eq!(run(head, &["head", "-n", "-2"], input).1, "1\n2\n3\n");
        assert_eq!(run(head, &["head", "-c", "3"], input).1, "1\n2");
        assert_eq!(run(head, &["head", "-c", "-3"], input).1, "1\n2\n3\n4");
        assert_eq!(run(head, &["head", "-3c"], input).1, "1\n2");
        assert_eq!(run(head, &["head"], b"x").1, "x");
        assert_eq!(run(head, &["head", "-n", "0"], input).1, "");
        let (c, _, e) = run(head, &["head", "-n", "abc"], input);
        assert_eq!(c, 1);
        assert!(e.contains("invalid number of lines: 'abc'"));
        assert_eq!(run(head, &["head", "-z", "-n", "1"], b"a\0b\0").1, "a\0");
        let t = TempDir::new("head");
        t.write("a", b"a1\na2\na3\n");
        t.write("b", b"b1\n");
        let r = run_in(head, &["head", "-n", "1", "a", "b"], b"", t.path());
        assert_eq!(r.out(), "==> a <==\na1\n\n==> b <==\nb1\n");
        let r = run_in(head, &["head", "-q", "-n", "1", "a", "b"], b"", t.path());
        assert_eq!(r.out(), "a1\nb1\n");
        let r = run_in(head, &["head", "-v", "-n", "-1", "a"], b"", t.path());
        assert_eq!(r.out(), "==> a <==\na1\na2\n");
        let r = run_in(head, &["head", "-c", "-4", "a"], b"", t.path());
        assert_eq!(r.out(), "a1\na2");
        let r = run_in(head, &["head", "missing"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("cannot open 'missing' for reading: No such file or directory"));
    }

    #[test]
    fn tail_basic() {
        let input = b"1\n2\n3\n4\n5\n";
        assert_eq!(run(tail, &["tail", "-n", "2"], input).1, "4\n5\n");
        assert_eq!(run(tail, &["tail", "-2"], input).1, "4\n5\n");
        assert_eq!(run(tail, &["tail", "-n", "+4"], input).1, "4\n5\n");
        assert_eq!(run(tail, &["tail", "+4"], input).1, "4\n5\n");
        assert_eq!(run(tail, &["tail", "-c", "4"], input).1, "4\n5\n");
        assert_eq!(run(tail, &["tail", "-c", "+9"], input).1, "5\n");
        assert_eq!(run(tail, &["tail", "-n", "1"], b"a\nb").1, "b");
        assert_eq!(run(tail, &["tail", "-n", "0"], input).1, "");
        assert_eq!(run(tail, &["tail", "-n", "+0"], input).1, "1\n2\n3\n4\n5\n");
        assert_eq!(run(tail, &["tail", "-n", "99"], input).1, "1\n2\n3\n4\n5\n");
        assert_eq!(run(tail, &["tail", "-3c"], input).1, "\n5\n");
        // Big stream: chunk deque path.
        let mut big = Vec::new();
        for i in 0..100_000 {
            big.extend_from_slice(format!("line {i}\n").as_bytes());
        }
        assert_eq!(run(tail, &["tail", "-n", "2"], &big).1, "line 99998\nline 99999\n");
        assert_eq!(run(tail, &["tail", "-c", "11"], &big).1, "line 99999\n");
        // Files via the seek path.
        let t = TempDir::new("tail");
        t.write("big", &big);
        t.write("s", b"x\ny\n");
        let r = run_in(tail, &["tail", "-n", "3", "big", "s"], b"", t.path());
        assert_eq!(r.out(), "==> big <==\nline 99997\nline 99998\nline 99999\n\n==> s <==\nx\ny\n");
        let r = run_in(tail, &["tail", "-c", "6", "big"], b"", t.path());
        assert_eq!(r.out(), "99999\n");
        let r = run_in(tail, &["tail", "-n", "+99999", "big"], b"", t.path());
        assert_eq!(r.out(), "line 99998\nline 99999\n");
        let r = run_in(tail, &["tail", "-n", "70000", "big"], b"", t.path());
        assert_eq!(r.out, big[last_lines_start(&big, 70000, b'\n')..].to_vec());
        assert!(r.out.starts_with(b"line 30000\n"));
    }

    #[test]
    fn tail_follow_step() {
        let t = TempDir::new("tailf");
        let p = t.write("log", b"a\n");
        let f = File::open(&p).unwrap();
        let mut fol = Follower { name: "log".into(), path: p.clone(), file: Some(f), pos: 2, id: crate::meta::file_id(&p, true), gone: false };
        let mut data = Vec::new();
        let mut errs: Vec<u8> = Vec::new();
        fol.poll(false, &mut data, &mut errs).unwrap();
        assert!(data.is_empty());
        {
            let mut w = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
            w.write_all(b"b\nc\n").unwrap();
        }
        fol.poll(false, &mut data, &mut errs).unwrap();
        assert_eq!(data, b"b\nc\n");
        // Truncation.
        std::fs::write(&p, b"z\n").unwrap();
        data.clear();
        fol.poll(true, &mut data, &mut errs).unwrap();
        let es = String::from_utf8_lossy(&errs).to_string();
        assert!(es.contains("file truncated") || es.contains("replaced"), "{es}");
        assert_eq!(data, b"z\n");
        // Disappear / reappear by name.
        drop(fol.file.take());
        fol.file = Some(File::open(&p).unwrap());
        std::fs::remove_file(&p).unwrap();
        errs.clear();
        data.clear();
        fol.poll(true, &mut data, &mut errs).unwrap();
        assert!(String::from_utf8_lossy(&errs).contains("has become inaccessible"));
        std::fs::write(&p, b"new\n").unwrap();
        fol.poll(true, &mut data, &mut errs).unwrap();
        assert!(String::from_utf8_lossy(&errs).contains("has appeared"));
        assert_eq!(data, b"new\n");
    }

    #[test]
    fn tail_follow_pid_exit() {
        // --pid of a non-existent process: follow ends after one poll.
        let t = TempDir::new("tailpid");
        t.write("f", b"1\n2\n");
        let r = run_in(tail, &["tail", "-f", "--pid=4000000000", "-s", "0.01", "-n", "1", "f"], b"", t.path());
        assert_eq!(r.out(), "2\n");
        assert_eq!(r.code, 0);
    }

    #[test]
    fn wc_basic() {
        assert_eq!(run(wc, &["wc"], b"hello world\nfoo\n").1, "      2       3      16\n");
        assert_eq!(run(wc, &["wc", "-l"], b"a\nb\n").1, "2\n");
        assert_eq!(run(wc, &["wc", "-w"], b" a  b\tc\n").1, "3\n");
        assert_eq!(run(wc, &["wc", "-m"], "h\u{e9}\n".as_bytes()).1, "3\n");
        assert_eq!(run(wc, &["wc", "-c"], "h\u{e9}\n".as_bytes()).1, "4\n");
        assert_eq!(run(wc, &["wc", "-L"], b"ab\n\tx\nabcdef").1, "9\n");
        assert_eq!(run(wc, &["wc", "-lc"], b"a\n").1, "      1       2\n");
        let t = TempDir::new("wc");
        t.write("a", b"one two\nthree\n");
        t.write("b", b"x\n");
        let r = run_in(wc, &["wc", "a", "b"], b"", t.path());
        assert_eq!(r.out(), " 2  3 14 a\n 1  1  2 b\n 3  4 16 total\n");
        let r = run_in(wc, &["wc", "-l", "a"], b"", t.path());
        assert_eq!(r.out(), "2 a\n");
        let r = run_in(wc, &["wc", "a"], b"", t.path());
        assert_eq!(r.out(), " 2  3 14 a\n");
        let r = run_in(wc, &["wc", "-c", "a", "-"], b"xyz", t.path());
        assert_eq!(r.out(), "     14 a\n      3 -\n     17 total\n");
        let r = run_in(wc, &["wc", "--total=only", "-l", "a", "b"], b"", t.path());
        assert_eq!(r.out(), "3\n");
        let r = run_in(wc, &["wc", "--total=never", "-l", "a", "b"], b"", t.path());
        assert_eq!(r.out(), " 2 a\n 1 b\n");
        let r = run_in(wc, &["wc", "-l", "a", "nope"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("wc: nope: No such file or directory"));
        t.write("list", b"a\0b\0");
        let r = run_in(wc, &["wc", "-l", "--files0-from=list"], b"", t.path());
        assert_eq!(r.out(), " 2 a\n 1 b\n 3 total\n");
    }

    #[test]
    fn tee_basic() {
        let t = TempDir::new("tee");
        let r = run_in(tee, &["tee", "o1", "o2"], b"data\n", t.path());
        assert_eq!(r.out(), "data\n");
        assert_eq!(t.read("o1"), b"data\n");
        assert_eq!(t.read("o2"), b"data\n");
        let r = run_in(tee, &["tee", "-a", "o1"], b"more\n", t.path());
        assert_eq!(r.code, 0);
        assert_eq!(t.read("o1"), b"data\nmore\n");
        let r = run_in(tee, &["tee", "nodir/x", "/dev/null"], b"q", t.path());
        assert_eq!(r.code, 1);
        assert_eq!(r.out(), "q");
        assert!(r.err.contains("tee: nodir/x:"));
    }

    #[test]
    fn rev_fold_expand() {
        assert_eq!(run(rev, &["rev"], "abc\nh\u{e9}llo\n".as_bytes()).1, "cba\noll\u{e9}h\n");
        assert_eq!(run(rev, &["rev"], b"ab").1, "ba");
        assert_eq!(run(fold, &["fold", "-w", "3"], b"abcdefgh\n").1, "abc\ndef\ngh\n");
        assert_eq!(run(fold, &["fold", "-3"], b"abcdefgh\n").1, "abc\ndef\ngh\n");
        assert_eq!(run(fold, &["fold", "-s", "-w", "6"], b"hello world foo\n").1, "hello \nworld \nfoo\n");
        assert_eq!(run(fold, &["fold", "-w", "4"], b"\tab\n").1, "\t\nab\n");
        assert_eq!(run(fold, &["fold", "-b", "-w", "4"], b"\tabcd\n").1, "\tabc\nd\n");
        assert_eq!(run(expand, &["expand"], b"a\tb\n").1, "a       b\n");
        assert_eq!(run(expand, &["expand", "-t", "4"], b"a\tb\tc\n").1, "a   b   c\n");
        assert_eq!(run(expand, &["expand", "-4"], b"\tx\n").1, "    x\n");
        assert_eq!(run(expand, &["expand", "-t", "2,5"], b"\ta\tb\tc\n").1, "  a  b c\n");
        assert_eq!(run(expand, &["expand", "-i", "-t", "2"], b"\ta\tb\n").1, "  a\tb\n");
        assert_eq!(run(unexpand, &["unexpand"], b"        x       y\n").1, "\tx       y\n");
        assert_eq!(run(unexpand, &["unexpand", "-a"], b"        x       y\n").1, "\tx\ty\n");
        assert_eq!(run(unexpand, &["unexpand", "-t", "4"], b"    a   b\n").1, "\ta\tb\n");
        assert_eq!(run(unexpand, &["unexpand", "-a"], b"abcdefg h\n").1, "abcdefg h\n");
        // One space before a stop: a tab only when more blanks follow.
        assert_eq!(run(unexpand, &["unexpand", "-a"], b"abcdefg   h\n").1, "abcdefg\t  h\n");
        assert_eq!(run(unexpand, &["unexpand", "-t", "1"], b" a b\n").1, "\ta b\n");
        assert_eq!(run(unexpand, &["unexpand"], b"   x\n").1, "   x\n");
    }

    #[test]
    fn nl_basic() {
        assert_eq!(run(nl, &["nl"], b"a\n\nb\n").1, "     1\ta\n       \n     2\tb\n");
        assert_eq!(run(nl, &["nl", "-ba"], b"a\n\nb\n").1, "     1\ta\n     2\t\n     3\tb\n");
        assert_eq!(run(nl, &["nl", "-nln", "-w2", "-s:"], b"a\nb\n").1, "1 :a\n2 :b\n");
        assert_eq!(run(nl, &["nl", "-nrz", "-w3"], b"a\n").1, "001\ta\n");
        assert_eq!(run(nl, &["nl", "-v5", "-i2"], b"a\nb\n").1, "     5\ta\n     7\tb\n");
        let r = run(nl, &["nl"], b"a\n\\:\\:\\:\nh\n\\:\\:\nb\n");
        assert_eq!(r.1, "     1\ta\n\n       h\n\n     1\tb\n");
        assert_eq!(run(nl, &["nl", "-ba", "-l2"], b"\n\n\n\n").1, "       \n     1\t\n       \n     2\t\n");
        if regex_ok() {
            assert_eq!(run(nl, &["nl", "-bp^x"], b"xa\nb\nxc\n").1, "     1\txa\n       b\n     2\txc\n");
        }
    }
}
