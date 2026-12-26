//! dd.
//!
//! A file, /dev/zero and /dev/urandom always fill a block, so for them the
//! block size only matters for the counts: they are read in large pieces,
//! whatever `bs` is, and the records are worked out from the bytes. From
//! stdin each `read` is a record, as in GNU's, and no more is taken than the
//! blocks asked for: `{ dd bs=1 count=3; cat; }`.

use crate::common::{self, squote, Applet, Input, EPIPE_STATUS};
use qcore::{strerror, Ctx, Dev};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

pub const APPLETS: &[(&str, Applet)] = &[("dd", dd)];

/// How much is read or written at once when the blocks are smaller.
const PIECE: usize = 1 << 20;

const ASCII: u32 = 1;
const EBCDIC: u32 = 1 << 1;
const IBM: u32 = 1 << 2;
const BLOCK: u32 = 1 << 3;
const UNBLOCK: u32 = 1 << 4;
const LCASE: u32 = 1 << 5;
const UCASE: u32 = 1 << 6;
const SWAB: u32 = 1 << 7;
const NOERROR: u32 = 1 << 8;
const NOTRUNC: u32 = 1 << 9;
const SYNC: u32 = 1 << 10;
const EXCL: u32 = 1 << 11;
const NOCREAT: u32 = 1 << 12;
const FSYNC: u32 = 1 << 13;
const SPARSE: u32 = 1 << 14;

const CONVS: &[(&str, u32)] = &[
    ("ascii", ASCII | UNBLOCK),
    ("ebcdic", EBCDIC | BLOCK),
    ("ibm", IBM | BLOCK),
    ("block", BLOCK),
    ("unblock", UNBLOCK),
    ("lcase", LCASE),
    ("ucase", UCASE),
    ("sparse", SPARSE),
    ("swab", SWAB),
    ("noerror", NOERROR),
    ("nocreat", NOCREAT),
    ("notrunc", NOTRUNC),
    ("excl", EXCL),
    ("sync", SYNC),
    ("fdatasync", FSYNC),
    ("fsync", FSYNC),
];

const F_APPEND: u32 = 1;
const F_DIRECT: u32 = 1 << 1;
const F_DIRECTORY: u32 = 1 << 2;
const F_SYNC: u32 = 1 << 3;
const F_FULLBLOCK: u32 = 1 << 4;
const F_NOCACHE: u32 = 1 << 5;
const F_COUNT_BYTES: u32 = 1 << 6;
const F_SKIP_BYTES: u32 = 1 << 7;
const F_SEEK_BYTES: u32 = 1 << 8;

/// Those that mean nothing on Windows are 0.
const FLAGS: &[(&str, u32)] = &[
    ("append", F_APPEND),
    ("binary", 0),
    ("direct", F_DIRECT),
    ("directory", F_DIRECTORY),
    ("dsync", F_SYNC),
    ("sync", F_SYNC),
    ("noatime", 0),
    ("nocache", F_NOCACHE),
    ("noctty", 0),
    ("nofollow", 0),
    ("nolinks", 0),
    ("nonblock", 0),
    ("text", 0),
    ("fullblock", F_FULLBLOCK),
    ("count_bytes", F_COUNT_BYTES),
    ("skip_bytes", F_SKIP_BYTES),
    ("seek_bytes", F_SEEK_BYTES),
];

/// POSIX's tables for `conv=ebcdic`, `conv=ibm` and `conv=ascii`.
const TO_EBCDIC: &str = "00010203372d2e2f1605250b0c0d0e0f101112133c3d322618193f271c1d1e1f\
    405a7f7b5b6c507d4d5d5c4e6b604b61f0f1f2f3f4f5f6f7f8f97a5e4c7e6e6f\
    7cc1c2c3c4c5c6c7c8c9d1d2d3d4d5d6d7d8d9e2e3e4e5e6e7e8e9ade0bd9a6d\
    79818283848586878889919293949596979899a2a3a4a5a6a7a8a9c04fd05f07\
    202122232415061728292a2b2c090a1b30311a333435360838393a3b04143ee1\
    4142434445464748495152535455565758596263646566676869707172737475\
    767778808a8b8c8d8e8f906a9b9c9d9e9fa0aaabac4aaeafb0b1b2b3b4b5b6b7\
    b8b9babbbca1bebfcacbcccdcecfdadbdcdddedfeaebecedeeeffafbfcfdfeff";
const TO_IBM: &str = "00010203372d2e2f1605250b0c0d0e0f101112133c3d322618193f271c1d1e1f\
    405a7f7b5b6c507d4d5d5c4e6b604b61f0f1f2f3f4f5f6f7f8f97a5e4c7e6e6f\
    7cc1c2c3c4c5c6c7c8c9d1d2d3d4d5d6d7d8d9e2e3e4e5e6e7e8e9ade0bd5f6d\
    79818283848586878889919293949596979899a2a3a4a5a6a7a8a9c04fd0a107\
    202122232415061728292a2b2c090a1b30311a333435360838393a3b04143ee1\
    4142434445464748495152535455565758596263646566676869707172737475\
    767778808a8b8c8d8e8f909a9b9c9d9e9fa0aaabacadaeafb0b1b2b3b4b5b6b7\
    b8b9babbbcbdbebfcacbcccdcecfdadbdcdddedfeaebecedeeeffafbfcfdfeff";
const TO_ASCII: &str = "000102039c09867f978d8e0b0c0d0e0f101112139d8508871819928f1c1d1e1f\
    80818283840a171b88898a8b8c050607909116939495960498999a9b14159e1a\
    20a0a1a2a3a4a5a6a7a8d52e3c282b7c26a9aaabacadaeafb0b121242a293b7e\
    2d2fb2b3b4b5b6b7b8b9cb2c255f3e3fbabbbcbdbebfc0c1c2603a2340273d22\
    c3616263646566676869c4c5c6c7c8c9ca6a6b6c6d6e6f7071725ecccdcecfd0\
    d1e5737475767778797ad2d3d45bd6d7d8d9dadbdcdddedfe0e1e2e3e45de6e7\
    7b414243444546474849e8e9eaebeced7d4a4b4c4d4e4f505152eeeff0f1f2f3\
    5c9f535455565758595af4f5f6f7f8f930313233343536373839fafbfcfdfeff";

fn table(hex: &str) -> [u8; 256] {
    std::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap_or(0))
}

const HELP: &str = "Usage: dd [OPERAND]...
  or:  dd OPTION
Copy a file, converting and formatting according to the operands.

  bs=BYTES        read and write up to BYTES bytes at a time (default: 512);
                  overrides ibs and obs
  cbs=BYTES       convert BYTES bytes at a time
  conv=CONVS      convert the file as per the comma separated symbol list
  count=N         copy only N input blocks
  ibs=BYTES       read up to BYTES bytes at a time (default: 512)
  if=FILE         read from FILE instead of stdin
  iflag=FLAGS     read as per the comma separated symbol list
  obs=BYTES       write BYTES bytes at a time (default: 512)
  of=FILE         write to FILE instead of stdout
  oflag=FLAGS     write as per the comma separated symbol list
  seek=N          (or oseek=N) skip N obs-sized output blocks
  skip=N          (or iseek=N) skip N ibs-sized input blocks
  status=LEVEL    none: only error messages, noxfer: no transfer statistics,
                  progress: statistics while it runs

N and BYTES may be followed by c=1, w=2, b=512, kB=1000, K=1024, MB=1000*1000,
M=1024*1024, xM=M, and so on for G, T, P and E, or KiB, MiB...
If N ends in 'B', it counts bytes not blocks.

CONV: ascii, ebcdic, ibm, block, unblock, lcase, ucase, sparse, swab, sync,
excl, nocreat, notrunc, noerror, fdatasync, fsync

FLAG: append, direct, directory, dsync, sync, fullblock, nocache, and for
compatibility nonblock, noatime, noctty, nofollow
";

/// A number with its suffixes, `2x3k`; whether it ended in B.
fn number(s: &str, warn: &mut dyn FnMut(String)) -> Result<(u64, bool), bool> {
    // Err(true): too large.
    let digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    let rest = &s[digits..];
    let suffix = |c: u8| b"bcwKkMGTPE".contains(&c);
    let mut n: u64 = match digits {
        0 if rest.bytes().next().is_some_and(suffix) => 1,
        0 => return Err(false),
        _ => s[..digits].parse().map_err(|_| true)?,
    };
    let mut rest = rest;
    if let Some(c) = rest.bytes().next().filter(|&c| suffix(c)) {
        rest = &rest[1..];
        let mult: u64 = match c {
            b'b' => 512,
            b'c' => 1,
            b'w' => 2,
            _ => {
                let power = match c {
                    b'k' | b'K' => 1,
                    b'M' => 2,
                    b'G' => 3,
                    b'T' => 4,
                    b'P' => 5,
                    _ => 6,
                };
                let base: u64 = if let Some(r) = rest.strip_prefix("iB") {
                    rest = r;
                    1024
                } else if let Some(r) = rest.strip_prefix('B') {
                    rest = r;
                    1000
                } else {
                    1024
                };
                base.pow(power)
            }
        };
        n = n.checked_mul(mult).ok_or(true)?;
    }
    let mut bytes = false;
    if let Some(r) = rest.strip_prefix('B') {
        // (Not `kBB`.)
        if s[..s.len() - rest.len()].ends_with('B') {
            return Err(false);
        }
        bytes = true;
        rest = r;
    }
    if let Some(r) = rest.strip_prefix('x') {
        let (m, b) = number(r, warn)?;
        if n == 0 && s.starts_with("0x") {
            warn("'0x' is a zero multiplier; use '00x' if that is intended".into());
        }
        return Ok((n.checked_mul(m).ok_or(true)?, b || bytes));
    }
    if rest.is_empty() { Ok((n, bytes)) } else { Err(false) }
}

/// `1.0 kB`, `12 MiB`: rounded to the nearest, one decimal below 10.
fn human(n: u64, base: u64) -> String {
    let unit = |e: usize| match (e, base) {
        (0, _) => "B".to_string(),
        (1, 1000) => "kB".to_string(),
        (_, 1000) => format!("{}B", b"?KMGTPE"[e] as char),
        _ => format!("{}iB", b"?KMGTPE"[e] as char),
    };
    let (mut e, mut p) = (0, 1u128);
    let n = n as u128;
    while n >= p * base as u128 && e < 6 {
        p *= base as u128;
        e += 1;
    }
    if e == 0 {
        return format!("{n} B");
    }
    let even = |a: u128| {
        let (q, r) = (a / p, a % p);
        q + u128::from(2 * r > p || 2 * r == p && q % 2 == 1)
    };
    let tenths = even(n * 10);
    if tenths < 100 {
        return format!("{}.{} {}", tenths / 10, tenths % 10, unit(e));
    }
    let whole = even(n);
    if whole == base as u128 && e < 6 { format!("1.0 {}", unit(e + 1)) } else { format!("{whole} {}", unit(e)) }
}

fn rate(bytes: u64, secs: f64) -> String {
    if secs <= 0.0 {
        return "Infinity B/s".into();
    }
    let mut v = bytes as f64 / secs / 1000.0;
    let mut e = 0;
    while v >= 1000.0 && e < 5 {
        v /= 1000.0;
        e += 1;
    }
    let s = format!("{v:.1}");
    format!("{} {}B/s", if s.len() > 4 { format!("{v:.0}") } else { s }, b"kMGTPE"[e] as char)
}

fn copied(bytes: u64, secs: f64, progress: bool) -> String {
    let (si, iec) = (human(bytes, 1000), human(bytes, 1024));
    let size = match (si.ends_with(" B"), iec.ends_with(" B")) {
        (true, _) => format!("{bytes} byte{} copied", if bytes == 1 { "" } else { "s" }),
        (_, true) => format!("{bytes} bytes ({si}) copied"),
        _ => format!("{bytes} bytes ({si}, {iec}) copied"),
    };
    let time = if progress { format!("{secs:.0}") } else { crate::dump::fmt_g(secs, 6) };
    format!("{size}, {time} s, {}", rate(bytes, secs))
}

enum Out<'a> {
    Std(&'a mut (dyn Write + Send)),
    Err(&'a mut Vec<u8>),
    Clipboard(qcore::clipboard::Writer),
    Null,
    File { f: File, append: bool },
}

/// The output and what went into it.
struct Sink<'a> {
    out: Out<'a>,
    bytes: u64,
    /// Blocks of zeros are skipped over (conv=sparse).
    sparse: Option<usize>,
    /// The file ends in such a hole.
    hole: bool,
}

impl Sink<'_> {
    fn raw(&mut self, b: &[u8]) -> io::Result<()> {
        match &mut self.out {
            Out::Std(w) => w.write_all(b)?,
            Out::Err(v) => v.extend_from_slice(b),
            Out::Clipboard(w) => w.write_all(b)?,
            Out::Null => {}
            Out::File { f, append } => {
                if *append {
                    f.seek(SeekFrom::End(0))?;
                }
                f.write_all(b)?;
            }
        }
        self.bytes += b.len() as u64;
        self.hole = false;
        Ok(())
    }

    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        let Some(unit) = self.sparse else { return self.raw(b) };
        let zero = |c: &[u8]| c.iter().all(|&x| x == 0);
        let mut from = 0;
        let mut i = 0;
        while i < b.len() {
            let end = (i + unit).min(b.len());
            if zero(&b[i..end]) {
                if from < i {
                    self.raw(&b[from..i])?;
                }
                match &mut self.out {
                    Out::File { f, .. } => {
                        f.seek(SeekFrom::Current((end - i) as i64))?;
                        self.bytes += (end - i) as u64;
                        self.hole = true;
                    }
                    _ => self.raw(&b[i..end])?,
                }
                from = end;
            }
            i = end;
        }
        if from < b.len() { self.raw(&b[from..]) } else { Ok(()) }
    }
}

/// The conversions that change the bytes, over the whole stream.
struct Convert {
    conv: u32,
    trans: Option<[u8; 256]>,
    newline: u8,
    space: u8,
    cbs: u64,
    saved: Option<u8>,
    col: u64,
    pending: u64,
    truncated: u64,
}

impl Convert {
    fn new(conv: u32, cbs: u64) -> Convert {
        let mut t: [u8; 256] = std::array::from_fn(|i| i as u8);
        let (mut newline, mut space) = (b'\n', b' ');
        if conv & ASCII != 0 {
            t = table(TO_ASCII);
        }
        if conv & UCASE != 0 {
            t.make_ascii_uppercase();
        } else if conv & LCASE != 0 {
            t.make_ascii_lowercase();
        }
        if conv & (EBCDIC | IBM) != 0 {
            let e = table(if conv & EBCDIC != 0 { TO_EBCDIC } else { TO_IBM });
            t = t.map(|c| e[c as usize]);
            (newline, space) = (e[b'\n' as usize], e[b' ' as usize]);
        }
        let trans = (conv & (ASCII | EBCDIC | IBM | UCASE | LCASE) != 0).then_some(t);
        Convert { conv, trans, newline, space, cbs, saved: None, col: 0, pending: 0, truncated: 0 }
    }

    fn any(&self) -> bool {
        self.trans.is_some() || self.conv & (SWAB | BLOCK | UNBLOCK) != 0
    }

    /// `b` converted: in place where it can be, else in `out`.
    fn feed<'b>(&mut self, b: &'b mut [u8], out: &'b mut Vec<u8>) -> &'b [u8] {
        out.clear();
        if let Some(t) = &self.trans {
            b.iter_mut().for_each(|c| *c = t[*c as usize]);
        }
        if self.conv & SWAB != 0 {
            if self.saved.is_some() || b.len() % 2 == 1 {
                let mut v = Vec::with_capacity(b.len() + 1);
                v.extend(self.saved.take());
                v.extend_from_slice(b);
                if v.len() % 2 == 1 {
                    self.saved = v.pop();
                }
                v.as_chunks_mut::<2>().0.iter_mut().for_each(|p| p.swap(0, 1));
                self.records(&v, out);
                return out;
            }
            for w in b.as_chunks_mut::<2>().0 {
                *w = u16::from_ne_bytes(*w).swap_bytes().to_ne_bytes();
            }
        }
        if self.conv & (BLOCK | UNBLOCK) == 0 {
            return b;
        }
        self.records(b, out);
        out
    }

    fn records(&mut self, b: &[u8], out: &mut Vec<u8>) {
        let pad = |out: &mut Vec<u8>, n: u64, c: u8| out.resize(out.len() + n as usize, c);
        if self.conv & BLOCK != 0 {
            for &c in b {
                if c == self.newline {
                    pad(out, self.cbs.saturating_sub(self.col), self.space);
                    self.col = 0;
                    continue;
                }
                match self.col.cmp(&self.cbs) {
                    std::cmp::Ordering::Less => out.push(c),
                    std::cmp::Ordering::Equal => self.truncated += 1,
                    _ => {}
                }
                self.col += 1;
            }
        } else if self.conv & UNBLOCK != 0 {
            for &c in b {
                if self.col >= self.cbs {
                    out.push(self.newline);
                    (self.col, self.pending) = (0, 0);
                }
                self.col += 1;
                if c == self.space {
                    self.pending += 1;
                } else {
                    pad(out, std::mem::take(&mut self.pending), self.space);
                    out.push(c);
                }
            }
        } else {
            out.extend_from_slice(b);
        }
    }

    fn finish(&mut self, out: &mut Vec<u8>) {
        if let Some(c) = self.saved.take() {
            self.records(&[c], out);
        }
        if self.conv & BLOCK != 0 && self.col > 0 {
            out.resize(out.len() + self.cbs.saturating_sub(self.col) as usize, self.space);
        }
        if self.conv & UNBLOCK != 0 && self.col == self.cbs {
            out.push(self.newline);
        }
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Status {
    None,
    Noxfer,
    Default,
    Progress,
}

/// Is this a disk or volume (`//./PhysicalDrive1`), which can only be opened?
fn device(p: &std::path::Path) -> bool {
    qcore::to_slash(&p.to_string_lossy()).starts_with("//./")
}

pub fn dd(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut warnings = Vec::new();
    let (mut input, mut output): (Option<&str>, Option<&str>) = (None, None);
    let (mut bs, mut ibs, mut obs, mut cbs) = (0u64, 512u64, 512u64, 0u64);
    let (mut skip, mut seek, mut count) = ((0u64, false), (0u64, false), None::<(u64, bool)>);
    let (mut conv, mut iflag, mut oflag, mut status) = (0u32, 0u32, 0u32, Status::Default);
    let mut operands = false;
    for a in &args[1..] {
        if !operands && a.starts_with('-') && a.len() > 1 {
            match a.as_str() {
                "--" => operands = true,
                "--help" => return common::help(ctx.stdout, HELP),
                "--version" => return common::version(ctx.stdout, "dd"),
                _ => {
                    let what = if a.starts_with("--") { format!("unrecognized option '{a}'") } else { format!("invalid option -- '{}'", a[1..].chars().next().unwrap_or('-')) };
                    common::usage_err(ctx.stderr, "dd", what);
                    return 1;
                }
            }
            continue;
        }
        let Some((name, value)) = a.split_once('=') else {
            common::usage_err(ctx.stderr, "dd", format!("unrecognized operand {}", squote(a)));
            return 1;
        };
        let mut list = |all: &[(&str, u32)], what: &str| -> Option<u32> {
            let mut m = 0;
            for w in value.split(',') {
                match all.iter().find(|(n, _)| *n == w) {
                    Some((_, b)) => m |= b,
                    None => {
                        common::usage_err(ctx.stderr, "dd", format!("invalid {what}: {}", squote(w)));
                        return None;
                    }
                }
            }
            Some(m)
        };
        match name {
            "if" => input = Some(value),
            "of" => output = Some(value),
            "conv" => match list(CONVS, "conversion") {
                Some(m) => conv |= m,
                None => return 1,
            },
            "iflag" => match list(FLAGS, "input flag") {
                Some(m) => iflag |= m,
                None => return 1,
            },
            "oflag" => {
                let known: Vec<(&str, u32)> = FLAGS.iter().filter(|(n, _)| *n != "fullblock").copied().collect();
                match list(&known, "output flag") {
                    Some(m) => oflag |= m,
                    None => return 1,
                }
            }
            "status" => {
                status = match value {
                    "none" => Status::None,
                    "noxfer" => Status::Noxfer,
                    "progress" => Status::Progress,
                    _ => {
                        common::usage_err(ctx.stderr, "dd", format!("invalid status level: {}", squote(value)));
                        return 1;
                    }
                }
            }
            "bs" | "ibs" | "obs" | "cbs" | "skip" | "iseek" | "seek" | "oseek" | "count" => {
                let size = name.ends_with("bs");
                match number(value, &mut |w| warnings.push(w)) {
                    Ok((0, _)) if size => {
                        common::err(ctx.stderr, "dd", format!("invalid number: {}", squote(value)));
                        return 1;
                    }
                    Ok(n) => match name {
                        "bs" => bs = n.0,
                        "ibs" => ibs = n.0,
                        "obs" => obs = n.0,
                        "cbs" => cbs = n.0,
                        "skip" | "iseek" => skip = n,
                        "count" => count = Some(n),
                        _ => seek = n,
                    },
                    Err(large) => {
                        common::err(ctx.stderr, "dd", format!("invalid number: {}{}", squote(value), if large { ": Value too large for defined data type" } else { "" }));
                        return 1;
                    }
                }
            }
            _ => {
                common::usage_err(ctx.stderr, "dd", format!("unrecognized operand {}", squote(a)));
                return 1;
            }
        }
    }
    for w in warnings {
        common::err(ctx.stderr, "dd", format!("warning: {w}"));
    }
    let two = |m: u32| (conv & m).count_ones() > 1;
    let wrong = if two(ASCII | EBCDIC | IBM) {
        "any two of {ascii,ebcdic,ibm}"
    } else if cbs > 0 && two(BLOCK | UNBLOCK) {
        "block and unblock"
    } else if two(LCASE | UCASE) {
        "lcase and ucase"
    } else if two(EXCL | NOCREAT) {
        "excl and nocreat"
    } else if [iflag, oflag].iter().any(|f| f & (F_DIRECT | F_NOCACHE) == F_DIRECT | F_NOCACHE) {
        "direct and nocache"
    } else {
        ""
    };
    if !wrong.is_empty() {
        common::err(ctx.stderr, "dd", format!("cannot combine {wrong}"));
        return 1;
    }
    if cbs == 0 {
        conv &= !(BLOCK | UNBLOCK);
    }
    // One buffer: what is read is written as it is.
    let one = bs > 0 && conv & (ASCII | EBCDIC | IBM | BLOCK | UNBLOCK | LCASE | UCASE | SWAB) == 0;
    if bs > 0 {
        (ibs, obs) = (bs, bs);
    }
    let total = |(n, bytes): (u64, bool), flag: bool, block: u64| if bytes || flag { n } else { n.saturating_mul(block) };
    let skip = total(skip, iflag & F_SKIP_BYTES != 0, ibs);
    let seek = total(seek, oflag & F_SEEK_BYTES != 0, obs);
    // Blocks to read, and the bytes of a last, incomplete one.
    let (max_records, max_bytes) = match count {
        None => (u64::MAX, 0),
        Some((n, b)) if b || iflag & F_COUNT_BYTES != 0 => (n / ibs, n % ibs),
        Some((n, _)) => (n, 0),
    };

    let iname = squote(input.unwrap_or("standard input"));
    let mut is_dir = false;
    let mut src = match input {
        None => Input::Stdin(&mut *ctx.stdin),
        Some(n) => {
            let path = ctx.cwd;
            let r = if iflag & F_DIRECTORY != 0 && !qcore::is_dir(&qcore::resolve(path, n)) {
                Err(io::Error::from(io::ErrorKind::NotADirectory))
            } else if n == "-" {
                // (Only a name for dd.)
                File::open(path.join("-")).map(Input::File)
            } else {
                common::open_input(&mut *ctx.stdin, path, n)
            };
            match r {
                Ok(i) => i,
                Err(_) if qcore::is_dir(&qcore::resolve(path, n)) => {
                    is_dir = true;
                    Input::Null
                }
                Err(e) => {
                    common::err(ctx.stderr, "dd", format!("failed to open {iname}: {}", strerror(&e)));
                    return 1;
                }
            }
        }
    };

    let oname = squote(output.unwrap_or("standard output"));
    let mut late = Vec::new();
    let mut same = false;
    let out = match output.map(|n| (n, if n == "-" { None } else { common::special_output(n) })) {
        None | Some((_, Some(Dev::Stdout))) => Out::Std(&mut *ctx.stdout),
        Some((_, Some(Dev::Null))) => Out::Null,
        Some((_, Some(Dev::Stderr))) => Out::Err(&mut late),
        Some((_, Some(Dev::Clipboard))) => match qcore::clipboard::Writer::new(oflag & F_APPEND != 0) {
            Ok(w) => Out::Clipboard(w),
            Err(e) => {
                common::err(ctx.stderr, "dd", format!("failed to open {oname}: {}", strerror(&e)));
                return 1;
            }
        },
        Some((n, _)) => {
            let p = qcore::resolve(ctx.cwd, n);
            same = input.is_some_and(|i| qcore::special_dev(i).is_none() && crate::meta::same_file(&qcore::resolve(ctx.cwd, i), &p));
            let raw = device(&p);
            let mut o = std::fs::OpenOptions::new();
            o.write(true);
            if !raw {
                o.create(conv & NOCREAT == 0).truncate(seek == 0 && conv & NOTRUNC == 0);
                if conv & EXCL != 0 {
                    o.create_new(true);
                }
            }
            if oflag & (F_SYNC | F_DIRECT) != 0 {
                o.custom_flags(0x8000_0000); // FILE_FLAG_WRITE_THROUGH
            }
            let opened = if qcore::is_dir(&p) {
                Err(io::Error::from(io::ErrorKind::IsADirectory))
            } else if oflag & F_DIRECTORY != 0 {
                Err(io::Error::from(io::ErrorKind::NotADirectory))
            } else {
                o.open(&p)
            };
            let mut f = match opened {
                Ok(f) => f,
                Err(e) => {
                    common::err(ctx.stderr, "dd", format!("failed to open {oname}: {}", strerror(&e)));
                    return 1;
                }
            };
            if seek > 0 {
                if !raw && conv & NOTRUNC == 0 {
                    if let Err(e) = f.set_len(seek) {
                        common::err(ctx.stderr, "dd", format!("failed to truncate to {seek} bytes in output file {oname}: {}", strerror(&e)));
                        return 1;
                    }
                }
                if let Err(e) = f.seek(SeekFrom::Start(seek)) {
                    common::err(ctx.stderr, "dd", format!("{oname}: cannot seek: {}", strerror(&e)));
                    return 1;
                }
            }
            if conv & SPARSE != 0 && !raw {
                crate::win::set_sparse(&f);
            }
            Out::File { f, append: oflag & F_APPEND != 0 }
        }
    };
    let sparse = (conv & SPARSE != 0).then(|| obs.min(PIECE as u64) as usize);
    let mut sink = Sink { out, bytes: 0, sparse, hole: false };
    let start = Instant::now();
    let mut code = 0;
    let mut errors: &mut dyn Write = &mut *ctx.stderr;

    // To a pipe or a file that the shell opened: zeros, as a file has there.
    if seek > 0 {
        if let Out::Std(w) = &mut sink.out {
            if let Err(e) = io::copy(&mut io::repeat(0).take(seek), w) {
                return common::write_failed(errors, "dd", &e);
            }
        }
    }

    // These always give as much as is asked for.
    let whole = !matches!(src, Input::Stdin(_)) || iflag & F_FULLBLOCK != 0;
    let (mut in_total, mut full, mut partial) = (0u64, 0u64, 0u64);
    let mut read_failed = false;
    if is_dir {
        common::err(errors, "dd", format!("error reading {iname}: Is a directory"));
        code = 1;
    } else if skip > 0 {
        let short = match &mut src {
            Input::File(f) => {
                let len = f.metadata().ok().filter(|m| m.is_file()).map(|m| m.len());
                let past = len.is_some_and(|l| skip > l);
                if let Err(e) = f.seek(SeekFrom::Start(if past { len.unwrap_or(0) } else { skip })) {
                    common::err(errors, "dd", format!("{iname}: cannot skip: {}", strerror(&e)));
                    return 1;
                }
                past
            }
            Input::Stdin(r) => {
                let mut b = vec![0u8; PIECE.min(skip as usize)];
                let mut left = skip;
                loop {
                    let n = (b.len() as u64).min(left) as usize;
                    match r.read(&mut b[..n]) {
                        _ if left == 0 => break false,
                        Ok(0) => break true,
                        Ok(n) => left -= n as u64,
                        Err(e) => {
                            common::err(errors, "dd", format!("error reading {iname}: {}", strerror(&e)));
                            code = 1;
                            break false;
                        }
                    }
                }
            }
            _ => false,
        };
        if short && status != Status::None {
            let n = input.map_or("'standard input'".to_string(), common::quote);
            common::err(errors, "dd", format!("{n}: cannot skip to specified offset"));
        }
    }

    // A copy within one file is done block by block: a later block may be one
    // that was written before.
    let piece = if same {
        ibs.min(PIECE as u64) as usize
    } else if whole {
        PIECE
    } else if ibs >= PIECE as u64 {
        usize::try_from(ibs).unwrap_or(usize::MAX)
    } else {
        PIECE / ibs as usize * ibs as usize
    };
    let mut buf: Vec<u8> = Vec::new();
    if buf.try_reserve_exact(piece).is_err() {
        common::err(errors, "dd", format!("memory exhausted by input buffer of size {ibs} bytes ({})", human(ibs, 1024)));
        return 1;
    }
    buf.resize(piece, 0);
    let mut convert = Convert::new(conv, cbs);
    let changes = convert.any();
    let zeros = matches!(src, Input::Zero) && !changes;
    let limit = max_records.saturating_mul(ibs).saturating_add(max_bytes);
    let pad = if conv & (BLOCK | UNBLOCK) != 0 { b' ' } else { 0 };
    // What waits for a whole output block.
    let mut waiting: Vec<u8> = Vec::new();
    let unit = obs.min(PIECE as u64) as usize;
    let mut converted: Vec<u8> = Vec::new();
    let warn_partial = iflag & F_FULLBLOCK == 0 && (skip > 0 || max_records > 0 && max_records < u64::MAX || (iflag | oflag) & F_DIRECT != 0);
    let (mut warn, mut previous) = (warn_partial && status != Status::None, 0u64);
    let mut shown = start;
    let mut line_open = false;

    let failed: Option<io::Error> = 'copy: {
        // Whole output blocks of `b` go out, the rest waits.
        macro_rules! send {
            ($b:expr) => {{
                let b: &[u8] = $b;
                let r = if one {
                    sink.put(b)
                } else if waiting.is_empty() {
                    let n = b.len() / unit * unit;
                    waiting.extend_from_slice(&b[n..]);
                    if n > 0 { sink.put(&b[..n]) } else { Ok(()) }
                } else {
                    let n = (unit - waiting.len()).min(b.len());
                    waiting.extend_from_slice(&b[..n]);
                    let mut r = Ok(());
                    if waiting.len() == unit {
                        r = sink.put(&waiting);
                        waiting.clear();
                        let m = (b.len() - n) / unit * unit;
                        if r.is_ok() && m > 0 {
                            r = sink.put(&b[n..n + m]);
                        }
                        waiting.extend_from_slice(&b[n + m..]);
                    }
                    r
                };
                if let Err(e) = r {
                    break 'copy Some(e);
                }
            }};
        }
        while code == 0 {
            if qcore::interrupted() {
                code = 130;
                break;
            }
            if status == Status::Progress && shown.elapsed() >= Duration::from_secs(1) {
                shown = Instant::now();
                line_open = true;
                let _ = write!(errors, "\r{}", copied(sink.bytes, start.elapsed().as_secs_f64(), true));
                let _ = errors.flush();
            }
            let left = if whole {
                limit - in_total
            } else if full + partial < max_records {
                (max_records - full - partial).saturating_mul(ibs)
            } else if full + partial == max_records {
                max_bytes
            } else {
                0
            };
            if left == 0 {
                break;
            }
            let want = left.min(piece as u64) as usize;
            let mut n = 0;
            let mut error = None;
            loop {
                let r = if zeros { Ok(want) } else { src.read(&mut buf[n..want]) };
                match r {
                    Ok(0) => break,
                    Ok(k) => n += k,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        error = Some(e);
                        break;
                    }
                }
                if n == want || !whole {
                    break;
                }
            }
            if n > 0 && warn && previous > 0 && previous < ibs {
                common::err(errors, "dd", format!("warning: partial read ({previous} byte{}); suggest iflag=fullblock", if previous == 1 { "" } else { "s" }));
                warn = false;
            }
            in_total += n as u64;
            if !whole {
                let (f, p) = (n as u64 / ibs, n as u64 % ibs);
                full += f;
                partial += u64::from(p > 0);
                if n > 0 {
                    previous = if p > 0 { p } else { ibs };
                }
            }
            let end = n == 0 && error.is_none();
            // conv=sync fills an incomplete block: each one from stdin, the
            // last one of a file.
            let mut fill = 0;
            if conv & SYNC != 0 && (!whole || end || in_total == limit) {
                let p = if whole { in_total % ibs } else { n as u64 % ibs };
                fill = if p > 0 { ibs - p } else { 0 };
            }
            if n > 0 {
                if changes {
                    send!(convert.feed(&mut buf[..n], &mut converted));
                } else {
                    send!(&buf[..n]);
                }
            }
            let more = |fill: &mut u64| {
                let k = (*fill).min(64 * 1024) as usize;
                *fill -= k as u64;
                vec![pad; k]
            };
            while fill > 0 {
                let mut b = more(&mut fill);
                send!(convert.feed(&mut b, &mut converted));
            }
            if let Some(e) = error {
                common::err(errors, "dd", format!("error reading {iname}: {}", strerror(&e)));
                read_failed = true;
                let Input::File(f) = &mut src else {
                    code = 1;
                    break;
                };
                // The rest of the block it couldn't read is left out, or
                // zeros with conv=sync.
                let rest = ibs - in_total % ibs;
                if conv & NOERROR == 0 || f.seek(SeekFrom::Current(rest as i64)).is_err() {
                    code = 1;
                    break;
                }
                if conv & SYNC != 0 {
                    let mut left = rest;
                    while left > 0 {
                        let mut b = more(&mut left);
                        send!(convert.feed(&mut b, &mut converted));
                    }
                    in_total += rest;
                }
                continue;
            }
            if end {
                break;
            }
        }
        converted.clear();
        convert.finish(&mut converted);
        if !converted.is_empty() {
            send!(&converted);
        }
        if !waiting.is_empty() {
            let b = std::mem::take(&mut waiting);
            if let Err(e) = sink.put(&b) {
                break 'copy Some(e);
            }
        }
        // The file ends with the zeros that were skipped.
        if sink.hole {
            if let Out::File { f, .. } = &mut sink.out {
                let r = f.stream_position().and_then(|at| if f.metadata()?.len() < at { f.set_len(at) } else { Ok(()) });
                if let Err(e) = r {
                    break 'copy Some(e);
                }
            }
        }
        if conv & FSYNC != 0 {
            if let Out::File { f, .. } = &sink.out {
                if let Err(e) = f.sync_all() {
                    common::err(errors, "dd", format!("fsync failed for {oname}: {}", strerror(&e)));
                    code = 1;
                }
            }
        }
        None
    };
    let secs = start.elapsed().as_secs_f64();
    let bytes = sink.bytes;
    if !late.is_empty() {
        let _ = errors.write_all(&late);
    }
    if line_open {
        let _ = writeln!(errors);
    }
    if let Some(e) = &failed {
        if qcore::is_broken_pipe(e) {
            return EPIPE_STATUS;
        }
        common::err(&mut errors, "dd", format!("error writing {oname}: {}", strerror(e)));
        code = 1;
    }
    if status != Status::None {
        let split = |n: u64, b: u64| (n / b, u64::from(n % b > 0));
        let read = if whole { split(in_total, ibs) } else { (full, partial) };
        let written = if !one || whole || failed.is_some() || read_failed {
            split(bytes, obs)
        } else if conv & SYNC != 0 {
            (full + partial, 0)
        } else {
            (full, partial)
        };
        let mut s = format!("{}+{} records in\n{}+{} records out\n", read.0, read.1, written.0, written.1);
        if convert.truncated > 0 {
            s += &format!("{} truncated record{}\n", convert.truncated, if convert.truncated == 1 { "" } else { "s" });
        }
        if status != Status::Noxfer {
            s += &copied(bytes, secs, false);
            s.push('\n');
        }
        let _ = errors.write_all(s.as_bytes());
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{run_in, TempDir};

    #[test]
    fn numbers() {
        let mut said = Vec::new();
        let mut n = |s: &str| number(s, &mut |w| said.push(w));
        assert_eq!(n("2x3k"), Ok((6144, false)));
        assert_eq!(n("k"), Ok((1024, false)));
        assert_eq!((n("1kB"), n("1KiB"), n("3B"), n("2x3B"), n("5b")), (Ok((1000, false)), Ok((1024, false)), Ok((3, true)), Ok((6, true)), Ok((2560, false))));
        for s in ["", "x", "-1", "1kk", "5q", "B", "2xB", "1kBB"] {
            assert_eq!(n(s), Err(false), "{s}");
        }
        assert_eq!((n("99999999999999999999"), n("16E")), (Err(true), Err(true)));
        assert_eq!(n("0x5"), Ok((0, false)));
        assert_eq!(said.len(), 1);
    }

    #[test]
    fn sizes() {
        for (n, want) in [
            (1, "1 byte copied"),
            (999, "999 bytes copied"),
            (1000, "1000 bytes (1.0 kB) copied"),
            (1950, "1950 bytes (2.0 kB, 1.9 KiB) copied"),
            (9949, "9949 bytes (9.9 kB, 9.7 KiB) copied"),
            (9950, "9950 bytes (10 kB, 9.7 KiB) copied"),
            (99999, "99999 bytes (100 kB, 98 KiB) copied"),
            (1048575, "1048575 bytes (1.0 MB, 1.0 MiB) copied"),
            (104857600, "104857600 bytes (105 MB, 100 MiB) copied"),
        ] {
            assert_eq!(copied(n, 1.0, false).split(", 1 s").next(), Some(want));
        }
        assert_eq!((rate(0, 1.0), rate(19627, 1.0), rate(197_000_000, 1.0)), ("0.0 kB/s".into(), "19.6 kB/s".into(), "197 MB/s".into()));
    }

    /// Recorded from GNU coreutils 9.5.
    #[test]
    fn like_gnu() {
        let t = TempDir::new("dd");
        std::fs::write(t.path().join("a"), "hello world\nab\nlonger line here\n").unwrap();
        for (args, out, records) in [
            ("bs=5 count=2", "hello worl", "2+0 2+0"),
            ("bs=5 skip=2B count=6B", "llo wo", "1+1 1+1"),
            ("ibs=5 obs=3 count=3", "hello world\nab\n", "3+0 5+0"),
            ("cbs=8 conv=block", "hello woab      longer l", "0+1 0+1 2 truncated"),
            ("conv=swab ibs=3 obs=7", "ehll oowlr\ndbal\nnoeg rilenh re\ne", "10+1 4+1"),
            ("conv=lcase,swab,sync bs=9", "ehll oowlr\ndbal\nnoeg rilenh re\ne\0\0\0\0", "3+1 4+0"),
            ("bs=4 iseek=7", "ere\n", "1+0 1+0"),
            ("count=0", "", "0+0 0+0"),
        ] {
            let mut v = vec!["dd", "if=a"];
            v.extend(args.split(' '));
            let r = run_in(dd, &v, b"", t.path());
            let e: Vec<&str> = r.err.split_whitespace().collect();
            let mut got = format!("{} {}", e[0], e[3]);
            if r.err.contains("truncated") {
                got += &format!(" {} truncated", e[6]);
            }
            assert_eq!((r.code, r.out().as_str(), got.as_str()), (0, out, records), "{args}");
        }
        // seek= cuts the file there, conv=notrunc doesn't.
        let write = |args: &str| {
            std::fs::write(t.path().join("o"), "1234567890").unwrap();
            let mut v = vec!["dd", "if=a", "of=o", "status=none"];
            v.extend(args.split(' '));
            assert_eq!(run_in(dd, &v, b"", t.path()).code, 0);
            std::fs::read_to_string(t.path().join("o")).unwrap()
        };
        assert_eq!(write("bs=2 count=1 seek=2"), "1234he");
        assert_eq!(write("bs=2 count=1 seek=2 conv=notrunc"), "1234he7890");
        assert_eq!(write("bs=2 count=0 seek=1"), "12");
        assert_eq!(write("bs=5 count=1 oflag=append conv=notrunc"), "1234567890hello");
        // EBCDIC and back.
        assert_eq!(run_in(dd, &["dd", "conv=ebcdic", "cbs=3"], b"ab\n", t.path()).out, [0x81, 0x82, 0x40]);
        assert_eq!(run_in(dd, &["dd", "conv=ascii", "cbs=3"], &[0x81, 0x82, 0x40], t.path()).out(), "ab\n");
        // The table of one is that of the other backwards, as far as POSIX
        // has it so.
        let (e, a) = (table(TO_EBCDIC), table(TO_ASCII));
        assert!((0..128).all(|c| a[e[c] as usize] as usize == c));
    }

    #[test]
    fn holes_and_same_file() {
        let t = TempDir::new("dd-holes");
        let mut data = vec![0u8; 300_000];
        data[150_000] = 1;
        std::fs::write(t.path().join("z"), &data).unwrap();
        assert_eq!(run_in(dd, &["dd", "if=z", "of=y", "bs=4k", "conv=sparse"], b"", t.path()).code, 0);
        assert!(std::fs::read(t.path().join("y")).unwrap() == data);
        std::fs::write(t.path().join("s"), "abcdef").unwrap();
        run_in(dd, &["dd", "if=s", "of=s", "bs=1", "seek=1", "count=5", "conv=notrunc"], b"", t.path());
        assert_eq!(std::fs::read_to_string(t.path().join("s")).unwrap(), "aaaaaa");
    }
}
