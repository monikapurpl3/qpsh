//! Shared helpers for all applets: GNU-style option parsing, input/output
//! plumbing (special devices, buffered output, fast line reading), number
//! parsing, error formatting and a test harness.

use std::fmt::Display;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub use qcore::Ctx;

/// Applet entry point signature.
pub type Applet = fn(&[String], &mut Ctx) -> i32;

/// Size of I/O buffers.
pub const BUF: usize = 64 * 1024;

/// Exit status used when stdout's reader went away (like SIGPIPE in bash).
pub const EPIPE_STATUS: i32 = 141;

/// Version string printed by `--version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// ---------------------------------------------------------------------------
// Errors / messages
// ---------------------------------------------------------------------------

/// Print `prog: msg` to the given stream.
pub fn err(stderr: &mut dyn Write, prog: &str, msg: impl Display) {
    let _ = writeln!(stderr, "{prog}: {msg}");
}

/// Print `prog: msg` followed by the standard "Try --help" line.
pub fn usage_err(stderr: &mut dyn Write, prog: &str, msg: impl Display) {
    let _ = writeln!(stderr, "{prog}: {msg}");
    let _ = writeln!(stderr, "Try '{prog} --help' for more information.");
}

/// `prog: 'file': strerror` style message (GNU quotes names containing
/// special characters; we keep it simple and quote only when needed).
pub fn file_err(stderr: &mut dyn Write, prog: &str, name: &str, e: &io::Error) {
    let _ = writeln!(stderr, "{prog}: {}: {}", quote(name), qcore::strerror(e));
}

/// GNU-style quoting for file names in messages: plain if it contains only
/// "safe" characters, otherwise wrapped in single quotes.
pub fn quote(name: &str) -> String {
    let safe = !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./:+,@%^=~\\".contains(&b) || b >= 0x80);
    if safe {
        name.to_string()
    } else if !name.contains('\'') {
        format!("'{name}'")
    } else {
        format!("\"{name}\"")
    }
}

/// Always single-quote (GNU `quote()` used in "cannot stat 'x'" messages).
pub fn squote(name: &str) -> String {
    if name.contains('\'') { format!("\"{name}\"") } else { format!("'{name}'") }
}

/// Report a failed write to stdout; returns the exit status to use.
/// Broken pipes are silent and yield [`EPIPE_STATUS`].
pub fn write_failed(stderr: &mut dyn Write, prog: &str, e: &io::Error) -> i32 {
    if qcore::is_broken_pipe(e) {
        EPIPE_STATUS
    } else {
        let _ = writeln!(stderr, "{prog}: write error: {}", qcore::strerror(e));
        1
    }
}

/// Print help text (stdout) and return 0.
pub fn help(out: &mut dyn Write, text: &str) -> i32 {
    let _ = out.write_all(text.as_bytes());
    if !text.ends_with('\n') {
        let _ = out.write_all(b"\n");
    }
    let _ = out.flush();
    0
}

/// Print version text (stdout) and return 0.
pub fn version(out: &mut dyn Write, prog: &str) -> i32 {
    let _ = writeln!(out, "{prog} (qpsh coreutils) {VERSION}");
    let _ = out.flush();
    0
}

// ---------------------------------------------------------------------------
// GNU getopt_long work-alike
// ---------------------------------------------------------------------------

/// Option id returned for `--help`.
pub const HELP: char = '\u{F8F0}';
/// Option id returned for `--version`.
pub const VERSION_OPT: char = '\u{F8F1}';

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HasArg {
    No,
    Req,
    Opt,
}

#[derive(Clone, Copy, Debug)]
pub struct LongOpt {
    pub name: &'static str,
    pub has_arg: HasArg,
    pub id: char,
}

/// Shorthand constructor for [`LongOpt`].
pub const fn lo(name: &'static str, has_arg: HasArg, id: char) -> LongOpt {
    LongOpt { name, has_arg, id }
}

const BUILTIN_LONG: [LongOpt; 2] = [lo("help", HasArg::No, HELP), lo("version", HasArg::No, VERSION_OPT)];

/// GNU-style option parser.
///
/// Short spec: `"ab:c::"` — `:` required argument, `::` optional (attached
/// only). A leading `+` disables argument permutation (options end at the
/// first operand, like POSIXLY_CORRECT). `--help` / `--version` are always
/// recognised (ids [`HELP`] / [`VERSION_OPT`]) unless `long` defines them.
/// Long options may be abbreviated to any unambiguous prefix.
pub struct Getopt<'a> {
    args: &'a [String],
    short: &'a str,
    long: &'a [LongOpt],
    i: usize,
    sub: usize,
    permute: bool,
    operands: Vec<String>,
    /// Treat a lone `-NUM` style negative number as an operand.
    pub numbers_are_operands: bool,
}

pub type OptResult = Result<(char, Option<String>), String>;

impl<'a> Getopt<'a> {
    pub fn new(args: &'a [String], short: &'a str, long: &'a [LongOpt]) -> Self {
        let (short, permute) = match short.strip_prefix('+') {
            Some(s) => (s, false),
            None => (short, true),
        };
        Getopt { args, short, long, i: 1, sub: 0, permute, operands: Vec::new(), numbers_are_operands: false }
    }

    fn short_spec(&self, c: char) -> Option<HasArg> {
        if c == ':' || c == '+' {
            return None;
        }
        let s = self.short;
        let pos = s.find(c)?;
        let after = &s[pos + c.len_utf8()..];
        Some(if after.starts_with("::") {
            HasArg::Opt
        } else if after.starts_with(':') {
            HasArg::Req
        } else {
            HasArg::No
        })
    }

    fn find_long(&self, name: &str) -> Result<LongOpt, String> {
        let all = || self.long.iter().chain(BUILTIN_LONG.iter());
        if let Some(o) = all().find(|o| o.name == name) {
            return Ok(*o);
        }
        let cands: Vec<&LongOpt> = all().filter(|o| o.name.starts_with(name)).collect();
        match cands.len() {
            0 => Err(format!("unrecognized option '--{name}'")),
            1 => Ok(*cands[0]),
            _ => {
                if cands.iter().all(|o| o.id == cands[0].id && o.has_arg == cands[0].has_arg) {
                    return Ok(*cands[0]);
                }
                let mut m = format!("option '--{name}' is ambiguous; possibilities:");
                for c in &cands {
                    m.push_str(&format!(" '--{}'", c.name));
                }
                Err(m)
            }
        }
    }

    /// Index of the next unprocessed argument.
    pub fn index(&self) -> usize {
        self.i
    }

    pub fn next(&mut self) -> Option<OptResult> {
        loop {
            if self.sub > 0 {
                let a = &self.args[self.i];
                let c = match a[self.sub..].chars().next() {
                    Some(c) => c,
                    None => {
                        self.i += 1;
                        self.sub = 0;
                        continue;
                    }
                };
                self.sub += c.len_utf8();
                let at_end = self.sub >= a.len();
                let advance = |me: &mut Self| {
                    me.i += 1;
                    me.sub = 0;
                };
                match self.short_spec(c) {
                    None => {
                        if at_end {
                            advance(self);
                        }
                        return Some(Err(format!("invalid option -- '{c}'")));
                    }
                    Some(HasArg::No) => {
                        if at_end {
                            advance(self);
                        }
                        return Some(Ok((c, None)));
                    }
                    Some(HasArg::Req) => {
                        if !at_end {
                            let v = a[self.sub..].to_string();
                            advance(self);
                            return Some(Ok((c, Some(v))));
                        }
                        advance(self);
                        if self.i < self.args.len() {
                            let v = self.args[self.i].clone();
                            self.i += 1;
                            return Some(Ok((c, Some(v))));
                        }
                        return Some(Err(format!("option requires an argument -- '{c}'")));
                    }
                    Some(HasArg::Opt) => {
                        let v = if at_end { None } else { Some(a[self.sub..].to_string()) };
                        advance(self);
                        return Some(Ok((c, v)));
                    }
                }
            }
            if self.i >= self.args.len() {
                return None;
            }
            let a = &self.args[self.i];
            if a == "--" {
                self.i += 1;
                self.operands.extend(self.args[self.i..].iter().cloned());
                self.i = self.args.len();
                return None;
            }
            if let Some(body) = a.strip_prefix("--") {
                let (name, val) = match body.find('=') {
                    Some(p) => (&body[..p], Some(body[p + 1..].to_string())),
                    None => (body, None),
                };
                self.i += 1;
                let o = match self.find_long(name) {
                    Ok(o) => o,
                    Err(e) => return Some(Err(e)),
                };
                return Some(match o.has_arg {
                    HasArg::No => {
                        if val.is_some() {
                            Err(format!("option '--{}' doesn't allow an argument", o.name))
                        } else {
                            Ok((o.id, None))
                        }
                    }
                    HasArg::Opt => Ok((o.id, val)),
                    HasArg::Req => {
                        if val.is_some() {
                            Ok((o.id, val))
                        } else if self.i < self.args.len() {
                            let v = self.args[self.i].clone();
                            self.i += 1;
                            Ok((o.id, Some(v)))
                        } else {
                            Err(format!("option '--{}' requires an argument", o.name))
                        }
                    }
                });
            }
            let is_num = self.numbers_are_operands
                && a.len() > 1
                && a[1..].bytes().all(|b| b.is_ascii_digit() || b == b'.')
                && a.as_bytes()[1].is_ascii_digit();
            if a.starts_with('-') && a.len() > 1 && !is_num {
                self.sub = 1;
                continue;
            }
            // operand
            if self.permute {
                self.operands.push(a.clone());
                self.i += 1;
                continue;
            }
            self.operands.extend(self.args[self.i..].iter().cloned());
            self.i = self.args.len();
            return None;
        }
    }

    /// Operands collected so far (call after `next()` returned None).
    pub fn operands(self) -> Vec<String> {
        self.operands
    }
}

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

/// An input source: a file, the applet's stdin, or a synthetic device.
pub enum Input<'b> {
    Stdin(&'b mut dyn Read),
    File(File),
    Null,
    Zero,
    Random(u64),
}

impl Read for Input<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Input::Stdin(r) => r.read(buf),
            Input::File(f) => f.read(buf),
            Input::Null => Ok(0),
            Input::Zero => {
                buf.fill(0);
                Ok(buf.len())
            }
            Input::Random(s) => {
                for chunk in buf.chunks_mut(8) {
                    let v = splitmix(s).to_le_bytes();
                    chunk.copy_from_slice(&v[..chunk.len()]);
                }
                Ok(buf.len())
            }
        }
    }
}

impl Input<'_> {
    pub fn is_stdin(&self) -> bool {
        matches!(self, Input::Stdin(_))
    }
    /// Size hint (files only).
    pub fn len_hint(&self) -> Option<u64> {
        match self {
            Input::File(f) => f.metadata().ok().map(|m| m.len()),
            Input::Null => Some(0),
            _ => None,
        }
    }
}

/// SplitMix64 step (fast non-cryptographic PRNG).
pub fn splitmix(s: &mut u64) -> u64 {
    *s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *s;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A random seed from time, thread id and stack address.
pub fn random_seed() -> u64 {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let local = 0u8;
    let addr = &local as *const u8 as u64;
    let mut s = t ^ addr.rotate_left(32) ^ (std::process::id() as u64).rotate_left(17);
    splitmix(&mut s)
}

fn is_dir_err() -> io::Error {
    io::Error::new(io::ErrorKind::IsADirectory, "Is a directory")
}

/// Open an input operand. `-`, `/dev/stdin`, `/dev/fd/0` read the applet's
/// stdin; `/dev/null`, `/dev/zero`, `/dev/urandom` are synthetic; anything
/// else is resolved against `cwd`. Directories yield `Is a directory`.
pub fn open_input<'b>(stdin: &'b mut dyn Read, cwd: &Path, name: &str) -> io::Result<Input<'b>> {
    if name == "-" {
        return Ok(Input::Stdin(stdin));
    }
    if let Some(d) = qcore::special_dev(name) {
        use qcore::Dev;
        match d {
            Dev::Stdin | Dev::Fd(0) => return Ok(Input::Stdin(stdin)),
            Dev::Null => return Ok(Input::Null),
            Dev::Zero => return Ok(Input::Zero),
            Dev::Random => return Ok(Input::Random(random_seed())),
            _ => {}
        }
    }
    let p = qcore::resolve(cwd, name);
    let f = File::open(&p)?;
    if let Ok(m) = f.metadata() {
        if m.is_dir() {
            return Err(is_dir_err());
        }
    }
    Ok(Input::File(f))
}

/// Read an entire input operand into memory (fast path for files).
pub fn read_input(stdin: &mut dyn Read, cwd: &Path, name: &str) -> io::Result<Vec<u8>> {
    let mut src = open_input(stdin, cwd, name)?;
    match &mut src {
        Input::Zero | Input::Random(_) => Err(io::Error::new(io::ErrorKind::OutOfMemory, "memory exhausted")),
        _ => {
            let mut v = Vec::with_capacity(src.len_hint().map(|n| n as usize + 1).unwrap_or(BUF));
            src.read_to_end(&mut v)?;
            Ok(v)
        }
    }
}

/// An output destination opened by name (`-`/`/dev/stdout` → caller's
/// stdout, `/dev/stderr`, `/dev/null`, or a file).
pub enum Output<'b> {
    Stdout(&'b mut dyn Write),
    Stderr(&'b mut dyn Write),
    Null,
    File(File),
}

impl Write for Output<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Output::Stdout(w) | Output::Stderr(w) => w.write(buf),
            Output::Null => Ok(buf.len()),
            Output::File(f) => f.write(buf),
        }
    }
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        match self {
            Output::Stdout(w) | Output::Stderr(w) => w.write_all(buf),
            Output::Null => Ok(()),
            Output::File(f) => f.write_all(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Output::Stdout(w) | Output::Stderr(w) => w.flush(),
            Output::Null => Ok(()),
            Output::File(f) => f.flush(),
        }
    }
}

/// Classify a name as a special output device (returns None for real files).
pub fn special_output(name: &str) -> Option<qcore::Dev> {
    if name == "-" {
        return Some(qcore::Dev::Stdout);
    }
    match qcore::special_dev(name) {
        Some(d @ (qcore::Dev::Stdout | qcore::Dev::Stderr | qcore::Dev::Null | qcore::Dev::Tty)) => Some(d),
        Some(qcore::Dev::Fd(1)) => Some(qcore::Dev::Stdout),
        Some(qcore::Dev::Fd(2)) => Some(qcore::Dev::Stderr),
        _ => None,
    }
}

/// Create/truncate (or append to) a named output file.
pub fn create_output(cwd: &Path, name: &str, append: bool) -> io::Result<File> {
    let p = qcore::resolve(cwd, name);
    let mut o = std::fs::OpenOptions::new();
    if append {
        o.append(true).create(true);
    } else {
        o.write(true).create(true).truncate(true);
    }
    o.open(p)
}

// ---------------------------------------------------------------------------
// Fast byte search
// ---------------------------------------------------------------------------

/// Position of the first `needle` byte in `hay`.
#[inline]
pub fn memchr(needle: u8, hay: &[u8]) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 is baseline on x86_64; all loads are unaligned and
        // stay within `hay`.
        unsafe {
            use std::arch::x86_64::*;
            let n = hay.len();
            let p = hay.as_ptr();
            let mut i = 0usize;
            if n >= 16 {
                let v = _mm_set1_epi8(needle as i8);
                while i + 64 <= n {
                    let a = _mm_cmpeq_epi8(_mm_loadu_si128(p.add(i) as *const __m128i), v);
                    let b = _mm_cmpeq_epi8(_mm_loadu_si128(p.add(i + 16) as *const __m128i), v);
                    let c = _mm_cmpeq_epi8(_mm_loadu_si128(p.add(i + 32) as *const __m128i), v);
                    let d = _mm_cmpeq_epi8(_mm_loadu_si128(p.add(i + 48) as *const __m128i), v);
                    let any = _mm_or_si128(_mm_or_si128(a, b), _mm_or_si128(c, d));
                    if _mm_movemask_epi8(any) != 0 {
                        for (k, x) in [a, b, c, d].into_iter().enumerate() {
                            let m = _mm_movemask_epi8(x) as u32;
                            if m != 0 {
                                return Some(i + k * 16 + m.trailing_zeros() as usize);
                            }
                        }
                    }
                    i += 64;
                }
                while i + 16 <= n {
                    let m = _mm_movemask_epi8(_mm_cmpeq_epi8(_mm_loadu_si128(p.add(i) as *const __m128i), v)) as u32;
                    if m != 0 {
                        return Some(i + m.trailing_zeros() as usize);
                    }
                    i += 16;
                }
            }
            while i < n {
                if *p.add(i) == needle {
                    return Some(i);
                }
                i += 1;
            }
            None
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        hay.iter().position(|&b| b == needle)
    }
}

/// Position of the last `needle` byte in `hay`.
#[inline]
pub fn memrchr(needle: u8, hay: &[u8]) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: see memchr.
        unsafe {
            use std::arch::x86_64::*;
            let p = hay.as_ptr();
            let mut end = hay.len();
            if end >= 16 {
                let v = _mm_set1_epi8(needle as i8);
                while end >= 16 {
                    let m = _mm_movemask_epi8(_mm_cmpeq_epi8(_mm_loadu_si128(p.add(end - 16) as *const __m128i), v)) as u32;
                    if m != 0 {
                        return Some(end - 16 + (31 - m.leading_zeros()) as usize);
                    }
                    end -= 16;
                }
            }
            while end > 0 {
                end -= 1;
                if *p.add(end) == needle {
                    return Some(end);
                }
            }
            None
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        hay.iter().rposition(|&b| b == needle)
    }
}

/// Count occurrences of `needle` in `hay`.
#[inline]
pub fn memcount(needle: u8, hay: &[u8]) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 baseline (AVX2 path only when compiled in); loads
        // stay in bounds.
        unsafe {
            use std::arch::x86_64::*;
            let n = hay.len();
            let p = hay.as_ptr();
            let mut i = 0usize;
            let mut count = 0usize;
            #[cfg(target_feature = "avx2")]
            {
                let v = _mm256_set1_epi8(needle as i8);
                while i + 128 <= n {
                    let a = _mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_loadu_si256(p.add(i) as *const __m256i), v)) as u32;
                    let b = _mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_loadu_si256(p.add(i + 32) as *const __m256i), v)) as u32;
                    let c = _mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_loadu_si256(p.add(i + 64) as *const __m256i), v)) as u32;
                    let d = _mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_loadu_si256(p.add(i + 96) as *const __m256i), v)) as u32;
                    count += (a.count_ones() + b.count_ones() + c.count_ones() + d.count_ones()) as usize;
                    i += 128;
                }
            }
            let v = _mm_set1_epi8(needle as i8);
            while i + 16 <= n {
                let m = _mm_movemask_epi8(_mm_cmpeq_epi8(_mm_loadu_si128(p.add(i) as *const __m128i), v)) as u32;
                count += m.count_ones() as usize;
                i += 16;
            }
            while i < n {
                if *p.add(i) == needle {
                    count += 1;
                }
                i += 1;
            }
            count
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        hay.iter().filter(|&&b| b == needle).count()
    }
}

/// Substring search (simple, first-byte memchr accelerated).
pub fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > hay.len() {
        return None;
    }
    let first = needle[0];
    let last_start = hay.len() - needle.len();
    let mut i = 0;
    while i <= last_start {
        match memchr(first, &hay[i..=last_start]) {
            None => return None,
            Some(k) => {
                let s = i + k;
                if &hay[s..s + needle.len()] == needle {
                    return Some(s);
                }
                i = s + 1;
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Line reading without per-line allocation
// ---------------------------------------------------------------------------

/// Buffered record reader yielding borrowed lines (delimiter included when
/// present).
pub struct LineReader<R> {
    r: R,
    buf: Vec<u8>,
    start: usize,
    end: usize,
    eof: bool,
    delim: u8,
}

impl<R: Read> LineReader<R> {
    pub fn new(r: R) -> Self {
        Self::with_delim(r, b'\n')
    }
    pub fn with_delim(r: R, delim: u8) -> Self {
        LineReader { r, buf: vec![0; BUF], start: 0, end: 0, eof: false, delim }
    }

    /// Next record including its delimiter (if any), or None at EOF.
    pub fn next_line(&mut self) -> io::Result<Option<&[u8]>> {
        let mut scan_from = self.start;
        loop {
            if let Some(k) = memchr(self.delim, &self.buf[scan_from..self.end]) {
                let s = self.start;
                let e = scan_from + k + 1;
                self.start = e;
                return Ok(Some(&self.buf[s..e]));
            }
            if self.eof {
                if self.start < self.end {
                    let s = self.start;
                    self.start = self.end;
                    return Ok(Some(&self.buf[s..self.end]));
                }
                return Ok(None);
            }
            // Need more data: compact, grow if full, then read.
            let scanned = self.end - self.start;
            if self.start > 0 {
                self.buf.copy_within(self.start..self.end, 0);
                self.end -= self.start;
                self.start = 0;
            }
            if self.end == self.buf.len() {
                let n = self.buf.len() * 2;
                self.buf.resize(n, 0);
            }
            scan_from = scanned;
            loop {
                match self.r.read(&mut self.buf[self.end..]) {
                    Ok(0) => {
                        self.eof = true;
                        break;
                    }
                    Ok(n) => {
                        self.end += n;
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
        }
    }

    /// Give back the inner reader.
    pub fn into_inner(self) -> R {
        self.r
    }
}

/// Strip one trailing delimiter.
#[inline]
pub fn chomp(line: &[u8], delim: u8) -> &[u8] {
    match line.last() {
        Some(&b) if b == delim => &line[..line.len() - 1],
        _ => line,
    }
}

/// Split a whole buffer into records (delimiter excluded); a missing final
/// delimiter is tolerated.
pub fn split_records(data: &[u8], delim: u8) -> Vec<&[u8]> {
    let mut v = Vec::with_capacity(data.len() / 32 + 1);
    let mut s = 0;
    while s < data.len() {
        match memchr(delim, &data[s..]) {
            Some(k) => {
                v.push(&data[s..s + k]);
                s += k + 1;
            }
            None => {
                v.push(&data[s..]);
                break;
            }
        }
    }
    v
}

// ---------------------------------------------------------------------------
// Numbers
// ---------------------------------------------------------------------------

/// Multiplier for a size suffix (`K`, `KB`, `KiB`, `M`, ... `b` = 512).
pub fn suffix_mult(s: &str) -> Option<u64> {
    let (base, rest): (u64, &str) = match s {
        "" => return Some(1),
        "b" => return Some(512),
        "c" => return Some(1),
        "w" => return Some(2),
        _ => {
            let mut ch = s.chars();
            let c = ch.next()?;
            let p = match c.to_ascii_uppercase() {
                'K' => 1,
                'M' => 2,
                'G' => 3,
                'T' => 4,
                'P' => 5,
                'E' => 6,
                _ => return None,
            };
            if c == 'k' || c.is_ascii_uppercase() {
                (p, ch.as_str())
            } else {
                return None;
            }
        }
    };
    let unit: u64 = match rest {
        "" | "iB" => 1024,
        "B" => 1000,
        _ => return None,
    };
    unit.checked_pow(base as u32)
}

/// Parse `123`, `10K`, `1MiB`, `2GB`, `0x10` ... into a byte count.
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let digits_end = if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        let e = h.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(h.len());
        let n = u64::from_str_radix(&h[..e], 16).ok()?;
        return n.checked_mul(suffix_mult(&h[e..])?);
    } else {
        s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len())
    };
    let (num, suf) = s.split_at(digits_end);
    let n: u64 = if num.is_empty() {
        if suf.is_empty() {
            return None;
        }
        1
    } else {
        num.parse().ok()?
    };
    n.checked_mul(suffix_mult(suf)?)
}

/// Parse a decimal integer with optional sign; None on garbage/overflow.
pub fn parse_i64(s: &str) -> Option<i64> {
    let t = s.trim_start();
    let t = t.strip_prefix('+').unwrap_or(t);
    t.parse::<i64>().ok()
}

/// Format a byte count the way `ls -h` / `du -h` do (1024 based, one
/// decimal below 10, rounding up).
pub fn human_size(n: u64, si: bool) -> String {
    let base: f64 = if si { 1000.0 } else { 1024.0 };
    if (n as f64) < base {
        return n.to_string();
    }
    let units = ['K', 'M', 'G', 'T', 'P', 'E', 'Z', 'Y'];
    let mut v = n as f64;
    let mut u = 0usize;
    v /= base;
    while v >= base && u + 1 < units.len() {
        v /= base;
        u += 1;
    }
    let mut out;
    if v < 10.0 {
        let r = (v * 10.0).ceil() / 10.0;
        if r >= 10.0 {
            out = format!("{}", r.ceil() as u64);
        } else {
            out = format!("{r:.1}");
        }
    } else {
        let r = v.ceil();
        if r >= base && u + 1 < units.len() {
            u += 1;
            out = "1.0".to_string();
        } else {
            out = format!("{}", r as u64);
        }
    }
    out.push(units[u]);
    out
}

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

/// Join a display path and a child name with `/` (no doubled slash).
pub fn join_disp(base: &str, name: &str) -> String {
    if base.is_empty() {
        name.to_string()
    } else if base.ends_with('/') || base.ends_with('\\') {
        format!("{base}{name}")
    } else {
        format!("{base}/{name}")
    }
}

/// Last path component of a user-spelled path (handles `/` and `\`,
/// ignores trailing separators).
pub fn base_name(p: &str) -> &str {
    let t = p.trim_end_matches(['/', '\\']);
    if t.is_empty() {
        return if p.is_empty() { "" } else { "/" };
    }
    match t.rfind(['/', '\\']) {
        Some(i) => &t[i + 1..],
        None => {
            // "C:foo" → "foo"
            let b = t.as_bytes();
            if b.len() > 2 && b[1] == b':' && b[0].is_ascii_alphabetic() { &t[2..] } else { t }
        }
    }
}

/// Resolve a path argument via the context's virtual cwd.
pub fn resolve(cwd: &Path, p: &str) -> PathBuf {
    qcore::resolve(cwd, p)
}

/// Interruptible sleep (polls the Ctrl-C flag every 20 ms). Returns false
/// if interrupted.
pub fn sleep_interruptible(d: std::time::Duration) -> bool {
    let end = std::time::Instant::now() + d;
    loop {
        if qcore::interrupted() {
            return false;
        }
        let now = std::time::Instant::now();
        if now >= end {
            return true;
        }
        let left = end - now;
        std::thread::sleep(left.min(std::time::Duration::from_millis(20)));
    }
}

// ---------------------------------------------------------------------------
// Test harness
// ---------------------------------------------------------------------------

#[cfg(test)]
pub mod testing {
    use super::*;
    use qcore::{ChildReader, ChildWriter, Host, RunOpts};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// One recorded `Host::run` call.
    #[derive(Clone, Debug)]
    pub struct RunRec {
        pub argv: Vec<String>,
        pub stdin_null: bool,
        pub env: Option<Vec<(String, String)>>,
        pub cwd: Option<PathBuf>,
        pub timeout: Option<std::time::Duration>,
    }

    /// Host that records `run`/`system` calls. `run` returns 1 when argv[0]
    /// is "false", 0 otherwise.
    #[derive(Default)]
    pub struct RecHost {
        pub runs: Mutex<Vec<RunRec>>,
        pub systems: Mutex<Vec<String>>,
    }

    impl Host for RecHost {
        fn system(&self, cmd: &str) -> i32 {
            self.systems.lock().unwrap().push(cmd.to_string());
            0
        }
        fn run(&self, argv: &[String], opts: &RunOpts) -> i32 {
            self.runs.lock().unwrap().push(RunRec {
                argv: argv.to_vec(),
                stdin_null: opts.stdin_null,
                env: opts.env.clone(),
                cwd: opts.cwd.clone(),
                timeout: opts.timeout,
            });
            if argv.first().map(|s| s.as_str()) == Some("false") { 1 } else { 0 }
        }
        fn popen_read(&self, _cmd: &str) -> io::Result<Box<dyn ChildReader>> {
            Err(io::Error::other("unsupported"))
        }
        fn popen_write(&self, _cmd: &str) -> io::Result<Box<dyn ChildWriter>> {
            Err(io::Error::other("unsupported"))
        }
    }

    pub struct Res {
        pub code: i32,
        pub out: Vec<u8>,
        pub err: String,
    }

    impl Res {
        pub fn out(&self) -> String {
            String::from_utf8_lossy(&self.out).into_owned()
        }
    }

    /// Run an applet with full control.
    pub fn run_full(f: Applet, args: &[&str], stdin: &[u8], cwd: &Path, env: &[(&str, &str)], host: &dyn Host) -> Res {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let env: Vec<(String, String)> = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let mut sin: &[u8] = stdin;
        let mut out: Vec<u8> = Vec::new();
        let mut errv: Vec<u8> = Vec::new();
        let code = {
            let mut ctx = Ctx {
                stdin: &mut sin,
                stdout: &mut out,
                stderr: &mut errv,
                cwd,
                env: &env,
                stdout_tty: false,
                stdin_tty: false,
                host,
            };
            f(&args, &mut ctx)
        };
        Res { code, out, err: String::from_utf8_lossy(&errv).into_owned() }
    }

    /// Run an applet in `cwd` with stdin and a NullHost.
    pub fn run_in(f: Applet, args: &[&str], stdin: &[u8], cwd: &Path) -> Res {
        run_full(f, args, stdin, cwd, &[("PATH", "C:/Windows/System32"), ("TZ", "UTC")], &qcore::NullHost)
    }

    /// Run an applet in the system temp dir; returns (status, stdout, stderr).
    pub fn run(f: Applet, args: &[&str], stdin: &[u8]) -> (i32, String, String) {
        let r = run_in(f, args, stdin, &std::env::temp_dir());
        let o = r.out();
        (r.code, o, r.err)
    }

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// A fresh, empty, unique temporary directory (removed on drop).
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(tag: &str) -> TempDir {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let p = std::env::temp_dir().join(format!("qutils-test-{}-{}-{}", std::process::id(), n, tag));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
        pub fn path(&self) -> &Path {
            &self.0
        }
        pub fn join(&self, s: &str) -> PathBuf {
            self.0.join(s)
        }
        /// Write a file (creating parent dirs).
        pub fn write(&self, rel: &str, data: &[u8]) -> PathBuf {
            let p = self.0.join(rel);
            if let Some(par) = p.parent() {
                std::fs::create_dir_all(par).unwrap();
            }
            std::fs::write(&p, data).unwrap();
            p
        }
        pub fn read(&self, rel: &str) -> Vec<u8> {
            std::fs::read(self.0.join(rel)).unwrap()
        }
        pub fn exists(&self, rel: &str) -> bool {
            std::fs::symlink_metadata(self.0.join(rel)).is_ok()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            // Clear read-only bits so cleanup succeeds.
            fn clear(p: &Path) {
                if let Ok(rd) = std::fs::read_dir(p) {
                    for e in rd.flatten() {
                        let ft = e.file_type();
                        if let Ok(m) = e.metadata() {
                            if m.permissions().readonly() {
                                let mut perm = m.permissions();
                                #[allow(clippy::permissions_set_readonly_false)]
                                perm.set_readonly(false);
                                let _ = std::fs::set_permissions(e.path(), perm);
                            }
                        }
                        if let Ok(ft) = ft {
                            if ft.is_dir() && !ft.is_symlink() {
                                clear(&e.path());
                            }
                        }
                    }
                }
            }
            clear(&self.0);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `["a","b"]` → Vec<String>.
    pub fn sv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str], short: &str, long: &[LongOpt]) -> (Vec<(char, Option<String>)>, Vec<String>, Vec<String>) {
        let a = testing::sv(args);
        let mut g = Getopt::new(&a, short, long);
        let mut opts = vec![];
        let mut errs = vec![];
        while let Some(r) = g.next() {
            match r {
                Ok(o) => opts.push(o),
                Err(e) => errs.push(e),
            }
        }
        (opts, g.operands(), errs)
    }

    #[test]
    fn getopt_basic() {
        let (o, ops, e) = parse(&["x", "-la", "f1", "-n5", "--", "-q"], "lan:", &[]);
        assert!(e.is_empty());
        assert_eq!(o, vec![('l', None), ('a', None), ('n', Some("5".into()))]);
        assert_eq!(ops, vec!["f1", "-q"]);
        let (o, ops, _) = parse(&["x", "-n", "7", "a", "-l"], "ln:", &[]);
        assert_eq!(o, vec![('n', Some("7".into())), ('l', None)]);
        assert_eq!(ops, vec!["a"]);
        let (o, ops, _) = parse(&["x", "a", "-l"], "+l", &[]);
        assert!(o.is_empty());
        assert_eq!(ops, vec!["a", "-l"]);
    }

    #[test]
    fn getopt_long() {
        const L: &[LongOpt] = &[lo("color", HasArg::Opt, 'C'), lo("width", HasArg::Req, 'w'), lo("all", HasArg::No, 'a')];
        let (o, _, e) = parse(&["x", "--col", "--width=3", "--width", "4", "--al", "--help", "--bogus", "-"], "", L);
        assert_eq!(e, vec!["unrecognized option '--bogus'".to_string()]);
        assert_eq!(o[0], ('C', None));
        assert_eq!(o[1], ('w', Some("3".into())));
        assert_eq!(o[2], ('w', Some("4".into())));
        assert_eq!(o[3], ('a', None));
        assert_eq!(o[4], (HELP, None));
        let (_, ops, e) = parse(&["x", "-z", "-"], "a", L);
        assert_eq!(e, vec!["invalid option -- 'z'".to_string()]);
        assert_eq!(ops, vec!["-"]);
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("10"), Some(10));
        assert_eq!(parse_size("1K"), Some(1024));
        assert_eq!(parse_size("1k"), Some(1024));
        assert_eq!(parse_size("2KB"), Some(2000));
        assert_eq!(parse_size("1MiB"), Some(1 << 20));
        assert_eq!(parse_size("3G"), Some(3 << 30));
        assert_eq!(parse_size("1b"), Some(512));
        assert_eq!(parse_size("x"), None);
        assert_eq!(human_size(1023, false), "1023");
        assert_eq!(human_size(1024, false), "1.0K");
        assert_eq!(human_size(1536, false), "1.5K");
        assert_eq!(human_size(10 * 1024 * 1024, false), "10M");
        assert_eq!(human_size(1_000_000, false), "977K");
    }

    #[test]
    fn mem() {
        let mut v = vec![b'a'; 1000];
        v[777] = b'\n';
        v[3] = b'\n';
        assert_eq!(memchr(b'\n', &v), Some(3));
        assert_eq!(memrchr(b'\n', &v), Some(777));
        assert_eq!(memcount(b'\n', &v), 2);
        assert_eq!(memchr(b'z', &v), None);
        assert_eq!(find_bytes(b"hello world", b"o w"), Some(4));
        let data = b"a\nbb\n\nccc";
        let mut lr = LineReader::new(&data[..]);
        let mut got = vec![];
        while let Some(l) = lr.next_line().unwrap() {
            got.push(l.to_vec());
        }
        assert_eq!(got, vec![b"a\n".to_vec(), b"bb\n".to_vec(), b"\n".to_vec(), b"ccc".to_vec()]);
        assert_eq!(split_records(data, b'\n'), vec![&b"a"[..], b"bb", b"", b"ccc"]);
        assert_eq!(base_name("a/b/"), "b");
        assert_eq!(base_name("/"), "/");
        assert_eq!(base_name("C:\\x\\y.txt"), "y.txt");
    }

    #[test]
    fn long_lines_grow() {
        let mut data = vec![b'x'; 200_000];
        data.push(b'\n');
        data.extend_from_slice(b"tail");
        let mut lr = LineReader::new(&data[..]);
        assert_eq!(lr.next_line().unwrap().unwrap().len(), 200_001);
        assert_eq!(lr.next_line().unwrap().unwrap(), b"tail");
        assert!(lr.next_line().unwrap().is_none());
    }
}

/// Placeholder applet (used to initialise const tables).
pub fn dummy(_args: &[String], _ctx: &mut Ctx) -> i32 {
    1
}
