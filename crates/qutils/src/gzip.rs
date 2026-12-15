//! gzip, gunzip, zcat (GNU gzip compatible), on qcore's DEFLATE.

use std::path::{Path, PathBuf};

use crate::common::*;
use qcore::deflate::{crc32, deflate_parallel, inflate_with_capacity};
use qcore::Ctx;

pub const APPLETS: &[(&str, Applet)] = &[("gzip", gzip), ("gunzip", gunzip), ("zcat", zcat)];

#[derive(Default)]
struct Opts {
    stdout: bool,
    decompress: bool,
    force: bool,
    keep: bool,
    list: bool,
    no_name: Option<bool>,
    quiet: bool,
    recursive: bool,
    suffix: String,
    test: bool,
    verbose: bool,
    level: u32,
    /// Compression threads (pigz's -p); 0 = all cores.
    threads: usize,
}

const USAGE: &str = "Usage: gzip [OPTION]... [FILE]...
Compress or uncompress FILEs (by default, compress FILES in-place).

  -c, --stdout      write on standard output, keep original files unchanged
  -d, --decompress  decompress
  -f, --force       force overwrite of output file and compress links
  -k, --keep        keep (don't delete) input files
  -l, --list        list compressed file contents
  -n, --no-name     do not save or restore the original name and timestamp
  -N, --name        save or restore the original name and timestamp
  -q, --quiet       suppress all warnings
  -r, --recursive   operate recursively on directories
  -S, --suffix=SUF  use suffix SUF on compressed files
  -t, --test        test compressed file integrity
  -v, --verbose     verbose mode
  -1, --fast        compress faster
  -9, --best        compress better
  -p, --processes=N compress on N threads (default: all cores; output is
                    the same for any N)

With no FILE, or when FILE is -, read standard input.
";

pub fn gzip(args: &[String], ctx: &mut Ctx) -> i32 {
    run(args, ctx, false, false)
}

pub fn gunzip(args: &[String], ctx: &mut Ctx) -> i32 {
    run(args, ctx, true, false)
}

pub fn zcat(args: &[String], ctx: &mut Ctx) -> i32 {
    run(args, ctx, true, true)
}

fn run(args: &[String], ctx: &mut Ctx, decompress: bool, to_stdout: bool) -> i32 {
    use HasArg::{No, Req};
    const LONG: &[LongOpt] = &[
        lo("stdout", No, 'c'),
        lo("to-stdout", No, 'c'),
        lo("decompress", No, 'd'),
        lo("uncompress", No, 'd'),
        lo("force", No, 'f'),
        lo("keep", No, 'k'),
        lo("list", No, 'l'),
        lo("no-name", No, 'n'),
        lo("name", No, 'N'),
        lo("quiet", No, 'q'),
        lo("silent", No, 'q'),
        lo("recursive", No, 'r'),
        lo("suffix", Req, 'S'),
        lo("test", No, 't'),
        lo("verbose", No, 'v'),
        lo("fast", No, '1'),
        lo("best", No, '9'),
        lo("processes", Req, 'p'),
        lo("rsyncable", No, '\u{1}'),
        lo("synchronous", No, '\u{1}'),
        lo("no-time", No, '\u{1}'),
    ];
    let prog = if to_stdout { "zcat" } else if decompress { "gunzip" } else { "gzip" };
    let mut o = Opts { decompress, stdout: to_stdout, level: 6, suffix: ".gz".into(), ..Default::default() };
    let mut g = Getopt::new(args, "cdfhklLnNp:qrS:tvV123456789", LONG);
    while let Some(r) = g.next() {
        match r {
            Err(e) => {
                usage_err(ctx.stderr, prog, e);
                return 1;
            }
            Ok((c, val)) => match c {
                'c' => o.stdout = true,
                'd' => o.decompress = true,
                'f' => o.force = true,
                'k' => o.keep = true,
                'l' => o.list = true,
                'n' => o.no_name = Some(true),
                'N' => o.no_name = Some(false),
                'q' => o.quiet = true,
                'r' => o.recursive = true,
                'S' => o.suffix = val.unwrap_or_default(),
                'p' => match val.as_deref().and_then(|v| v.parse::<usize>().ok()) {
                    Some(n) if n > 0 => o.threads = n,
                    _ => {
                        usage_err(ctx.stderr, prog, "-p needs a positive number of threads");
                        return 1;
                    }
                },
                't' => o.test = true,
                'v' => o.verbose = true,
                '1'..='9' => o.level = c as u32 - '0' as u32,
                'h' | HELP => return help(ctx.stdout, USAGE),
                'V' | VERSION_OPT => return version(ctx.stdout, prog),
                'L' => {
                    let _ = writeln!(ctx.stdout, "{prog} (qpsh) is distributed under the EUPL-1.2.");
                    return 0;
                }
                _ => {}
            },
        }
    }
    if o.suffix.is_empty() {
        err(ctx.stderr, prog, "invalid suffix ''");
        return 1;
    }
    if o.test || o.list {
        o.decompress = true;
    }
    let mut files = g.operands();
    if files.is_empty() {
        files.push("-".into());
    }
    let mut st = 0;
    let mut totals = (0u64, 0u64, 0usize);
    if o.list {
        let _ = writeln!(ctx.stdout, "         compressed        uncompressed  ratio uncompressed_name");
    }
    let mut work: Vec<String> = Vec::new();
    for f in files {
        let p = ctx.path(&f);
        if f != "-" && p.is_dir() {
            if o.recursive {
                walk(&p, &f, &mut work);
            } else {
                if !o.quiet {
                    err(ctx.stderr, prog, format!("{f} is a directory -- ignored"));
                }
                st = st.max(2);
            }
            continue;
        }
        work.push(f);
    }
    for f in work {
        let r = one(&f, &o, ctx, prog, &mut totals);
        st = st.max(r);
    }
    if o.list && totals.2 > 1 {
        let (c, u) = (totals.0, totals.1);
        let _ = writeln!(ctx.stdout, "{c:>19} {u:>19} {} (totals)", ratio(c, u));
    }
    let _ = ctx.stdout.flush();
    st
}

fn walk(dir: &Path, disp: &str, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = format!("{}/{}", disp.trim_end_matches('/'), e.file_name().to_string_lossy());
        if e.path().is_dir() {
            walk(&e.path(), &name, out);
        } else {
            out.push(name);
        }
    }
}

fn ratio(compressed: u64, uncompressed: u64) -> String {
    if uncompressed == 0 {
        return "  0.0%".into();
    }
    let r = (uncompressed as f64 - compressed as f64) * 100.0 / uncompressed as f64;
    // GNU: "%5.1f%%"
    format!("{r:5.1}%")
}

const SUFFIXES: &[&str] = &[".gz", ".z", "-gz", "-z", "_z", ".tgz", ".taz"];

/// The decompressed name for `name`, if it has a known suffix.
fn strip_suffix(name: &str, user: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    if lower.len() > user.len() && lower.ends_with(&user.to_ascii_lowercase()) {
        return Some(name[..name.len() - user.len()].to_string());
    }
    for s in SUFFIXES {
        if lower.len() > s.len() && lower.ends_with(s) {
            let base = &name[..name.len() - s.len()];
            return Some(if *s == ".tgz" || *s == ".taz" { format!("{base}.tar") } else { base.to_string() });
        }
    }
    None
}

struct Header {
    name: Option<String>,
    mtime: u32,
    len: usize,
}

fn parse_header(d: &[u8]) -> Result<Header, String> {
    if d.len() < 10 || d[0] != 0x1f || d[1] != 0x8b {
        return Err("not in gzip format".into());
    }
    if d[2] != 8 {
        return Err(format!("unknown method {} -- not supported", d[2]));
    }
    let flg = d[3];
    let mtime = u32::from_le_bytes([d[4], d[5], d[6], d[7]]);
    let mut p = 10;
    let need = |p: usize, n: usize| if p + n > d.len() { Err("unexpected end of file".to_string()) } else { Ok(()) };
    if flg & 4 != 0 {
        need(p, 2)?;
        let xlen = u16::from_le_bytes([d[p], d[p + 1]]) as usize;
        p += 2 + xlen;
    }
    let mut name = None;
    if flg & 8 != 0 {
        let end = d[p.min(d.len())..].iter().position(|&b| b == 0).ok_or("unexpected end of file")?;
        name = Some(String::from_utf8_lossy(&d[p..p + end]).into_owned());
        p += end + 1;
    }
    if flg & 16 != 0 {
        let end = d[p.min(d.len())..].iter().position(|&b| b == 0).ok_or("unexpected end of file")?;
        p += end + 1;
    }
    if flg & 2 != 0 {
        p += 2;
    }
    need(p, 0)?;
    Ok(Header { name, mtime, len: p })
}

/// Decompress every member. Returns (data, first header, warning).
fn gunzip_all(d: &[u8]) -> Result<(Vec<u8>, Header, Option<String>), String> {
    let mut out = Vec::with_capacity(d.len() * 4);
    let mut p = 0;
    let mut first: Option<Header> = None;
    loop {
        let h = parse_header(&d[p..])?;
        // The last four bytes hold the (last member's) size: size the output.
        let hint = if d.len() >= 4 { u32::from_le_bytes([d[d.len() - 4], d[d.len() - 3], d[d.len() - 2], d[d.len() - 1]]) as usize } else { 0 };
        let (data, used) = inflate_with_capacity(&d[p + h.len..], hint.max(d.len() - p)).map_err(|e| if e.contains("unexpected end") { "unexpected end of file".to_string() } else { "invalid compressed data--format violated".to_string() })?;
        let t = p + h.len + used;
        if t + 8 > d.len() {
            return Err("unexpected end of file".into());
        }
        let crc = u32::from_le_bytes([d[t], d[t + 1], d[t + 2], d[t + 3]]);
        let isize = u32::from_le_bytes([d[t + 4], d[t + 5], d[t + 6], d[t + 7]]);
        if crc != crc32(&data) {
            return Err("invalid compressed data--crc error".into());
        }
        if isize != data.len() as u32 {
            return Err("invalid compressed data--length error".into());
        }
        out.extend_from_slice(&data);
        if first.is_none() {
            first = Some(h);
        }
        p = t + 8;
        if p >= d.len() {
            break;
        }
        let rest = &d[p..];
        if rest.iter().all(|&b| b == 0) {
            break;
        }
        if rest.len() < 2 || rest[0] != 0x1f || rest[1] != 0x8b {
            return Ok((out, first.unwrap(), Some("decompression OK, trailing garbage ignored".into())));
        }
    }
    Ok((out, first.unwrap(), None))
}

fn gzip_bytes(data: &[u8], level: u32, name: Option<&str>, mtime: u32, threads: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2 + 32);
    let flg = if name.is_some() { 8 } else { 0 };
    out.extend_from_slice(&[0x1f, 0x8b, 8, flg]);
    out.extend_from_slice(&mtime.to_le_bytes());
    out.push(match level {
        9 => 2,
        1 => 4,
        _ => 0,
    });
    out.push(11); // NTFS
    if let Some(n) = name {
        out.extend_from_slice(n.as_bytes());
        out.push(0);
    }
    // Large inputs compress on all cores (pigz-style chunks); the CRC runs
    // alongside.
    let threads = if threads == 0 { std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) } else { threads };
    let (body, crc) = std::thread::scope(|s| {
        let c = s.spawn(|| crc32(data));
        let b = deflate_parallel(data, level, threads);
        (b, c.join().unwrap_or(0))
    });
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

fn mtime_secs(p: &Path) -> Option<u32> {
    let m = std::fs::metadata(p).ok()?.modified().ok()?;
    Some(m.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as u32)
}

fn set_mtime(p: &Path, secs: u32) {
    if secs == 0 {
        return;
    }
    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(p) {
        let _ = f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs as u64));
    }
}

fn one(f: &str, o: &Opts, ctx: &mut Ctx, prog: &str, totals: &mut (u64, u64, usize)) -> i32 {
    let is_stdin = f == "-";
    let warn = |ctx: &mut Ctx, m: String| {
        if !o.quiet {
            err(ctx.stderr, prog, m);
        }
    };
    // Read the input.
    let input: Vec<u8> = if is_stdin {
        if o.decompress && ctx.stdin_tty && !o.force {
            err(ctx.stderr, prog, "compressed data not read from a terminal. Use -f to force decompression.");
            return 1;
        }
        let mut v = Vec::new();
        if let Err(e) = ctx.stdin.read_to_end(&mut v) {
            err(ctx.stderr, prog, format!("stdin: {e}"));
            return 1;
        }
        v
    } else {
        let p = ctx.path(f);
        match std::fs::read(&p) {
            Ok(v) => v,
            Err(e) => {
                // gunzip foo -> try foo.gz
                if o.decompress && e.kind() == std::io::ErrorKind::NotFound && strip_suffix(f, &o.suffix).is_none() {
                    let alt = format!("{f}{}", o.suffix);
                    if ctx.path(&alt).is_file() {
                        return one(&alt, o, ctx, prog, totals);
                    }
                }
                file_err(ctx.stderr, prog, f, &e);
                return 1;
            }
        }
    };
    let to_stdout = o.stdout || is_stdin;
    let disp = if is_stdin { "stdin" } else { f };

    if !o.decompress {
        // ---- compress
        if !is_stdin && !o.force && strip_suffix(f, &o.suffix).is_some() {
            warn(ctx, format!("{f} already has {} suffix -- unchanged", o.suffix));
            return 0;
        }
        if to_stdout && ctx.stdout_tty && !o.force {
            err(ctx.stderr, prog, "compressed data not written to a terminal. Use -f to force compression.");
            return 1;
        }
        let save_name = o.no_name != Some(true) && !is_stdin;
        let base = f.rsplit(['/', '\\']).next().unwrap_or(f);
        let mtime = if save_name { mtime_secs(&ctx.path(f)).unwrap_or(0) } else { 0 };
        let out = gzip_bytes(&input, o.level, if save_name { Some(base) } else { None }, mtime, o.threads);
        // Like GNU, the ratio counts the compressed payload only.
        let hdr_len = 10 + if save_name { base.len() + 1 } else { 0 };
        let pct = ratio(out.len().saturating_sub(hdr_len + 8) as u64, input.len() as u64);
        if to_stdout {
            if let Err(e) = ctx.stdout.write_all(&out) {
                return write_failed(ctx.stderr, prog, &e);
            }
            if o.verbose {
                let _ = writeln!(ctx.stderr, "{disp}:\t{pct}");
            }
            return 0;
        }
        let dst = format!("{f}{}", o.suffix);
        let w = write_file(ctx, prog, &dst, &out, o.force);
        if w != 0 {
            return w;
        }
        set_mtime(&ctx.path(&dst), mtime_secs(&ctx.path(f)).unwrap_or(0));
        if !o.keep {
            let _ = std::fs::remove_file(ctx.path(f));
        }
        if o.verbose {
            let what = if o.keep { "created" } else { "replaced with" };
            let _ = writeln!(ctx.stderr, "{f}:\t{pct} -- {what} {dst}");
        }
        return 0;
    }

    // ---- decompress / test / list
    if !to_stdout && !o.test && !o.list && strip_suffix(f, &o.suffix).is_none() {
        warn(ctx, format!("{f}: unknown suffix -- ignored"));
        return 2;
    }
    let gz = input.len() >= 2 && input[0] == 0x1f && input[1] == 0x8b;
    if !gz {
        if o.force && to_stdout && !o.test && !o.list {
            // gzip -cdf passes other data through (zcat -f is cat).
            if let Err(e) = ctx.stdout.write_all(&input) {
                return write_failed(ctx.stderr, prog, &e);
            }
            return 0;
        }
        err(ctx.stderr, prog, format!("{disp}: not in gzip format"));
        return 1;
    }
    let (data, hdr, warning) = match gunzip_all(&input) {
        Ok(x) => x,
        Err(e) => {
            // GNU starts mid-stream errors on a fresh line.
            let _ = writeln!(ctx.stderr, "\n{prog}: {disp}: {e}");
            return 1;
        }
    };
    let st = if warning.is_some() { 2 } else { 0 };
    let late_warning = |ctx: &mut Ctx| {
        if let Some(w) = &warning {
            if !o.quiet {
                let _ = writeln!(ctx.stderr, "\n{prog}: {disp}: {w}");
            }
        }
    };
    if o.list {
        let name = if is_stdin { String::new() } else { strip_suffix(f, &o.suffix).unwrap_or_else(|| f.to_string()) };
        let (c, u) = (input.len() as u64, data.len() as u64);
        // The ratio counts the compressed payload, without header and trailer.
        let payload = c.saturating_sub(hdr.len as u64 + 8);
        let _ = writeln!(ctx.stdout, "{c:>19} {u:>19} {} {name}", ratio(payload, u));
        totals.0 += c;
        totals.1 += u;
        totals.2 += 1;
        return st;
    }
    if o.test {
        late_warning(ctx);
        if o.verbose {
            let _ = writeln!(ctx.stderr, "{disp}:\t OK");
        }
        return st;
    }
    if to_stdout {
        if let Err(e) = ctx.stdout.write_all(&data) {
            return write_failed(ctx.stderr, prog, &e);
        }
        let _ = ctx.stdout.flush();
        late_warning(ctx);
        return st;
    }
    let Some(mut dst) = strip_suffix(f, &o.suffix) else {
        warn(ctx, format!("{f}: unknown suffix -- ignored"));
        return 2;
    };
    // -N: restore the stored name (in the same directory) and time.
    let restore = o.no_name == Some(false);
    if restore {
        if let Some(n) = hdr.name.as_deref().filter(|n| !n.is_empty() && !n.contains(['/', '\\'])) {
            dst = match f.rfind(['/', '\\']) {
                Some(i) => format!("{}{n}", &f[..=i]),
                None => n.to_string(),
            };
        }
    }
    let w = write_file(ctx, prog, &dst, &data, o.force);
    if w != 0 {
        return w;
    }
    let t = if restore && hdr.mtime != 0 { hdr.mtime } else { mtime_secs(&ctx.path(f)).unwrap_or(0) };
    set_mtime(&ctx.path(&dst), t);
    if !o.keep {
        let _ = std::fs::remove_file(ctx.path(f));
    }
    if o.verbose {
        let what = if o.keep { "created" } else { "replaced with" };
        let _ = writeln!(ctx.stderr, "{f}:\t{} -- {what} {dst}", ratio(input.len().saturating_sub(hdr.len + 8) as u64, data.len() as u64));
    }
    st
}

/// 0 written, 2 skipped because it exists (a warning, as in GNU), 1 error.
fn write_file(ctx: &mut Ctx, prog: &str, dst: &str, data: &[u8], force: bool) -> i32 {
    let p: PathBuf = ctx.path(dst);
    if p.exists() && !force {
        err(ctx.stderr, prog, format!("{dst} already exists;\tnot overwritten"));
        return 2;
    }
    if let Err(e) = std::fs::write(&p, data) {
        file_err(ctx.stderr, prog, dst, &e);
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gzip_format() {
        let data = b"hello hello hello gzip".repeat(100);
        let one = gzip_bytes(&data, 9, Some("x.txt"), 1234, 0);
        let h = parse_header(&one).unwrap();
        assert_eq!(h.name.as_deref(), Some("x.txt"));
        assert_eq!(h.mtime, 1234);
        let (d, _, w) = gunzip_all(&one).unwrap();
        assert_eq!(d, data);
        assert!(w.is_none());
        // Concatenated members decompress to the concatenation.
        let mut two = one.clone();
        two.extend_from_slice(&gzip_bytes(b"tail", 1, None, 0, 1));
        let (d2, _, _) = gunzip_all(&two).unwrap();
        assert_eq!(&d2[..data.len()], &data[..]);
        assert_eq!(&d2[data.len()..], b"tail");
        // Trailing zeros are fine, other garbage is a warning, damage an error.
        let mut z = one.clone();
        z.extend_from_slice(&[0, 0, 0]);
        assert!(gunzip_all(&z).unwrap().2.is_none());
        let mut g = one.clone();
        g.extend_from_slice(b"junk");
        assert!(gunzip_all(&g).unwrap().2.is_some());
        let mut bad = one.clone();
        let n = bad.len();
        bad[n - 6] ^= 1;
        assert!(gunzip_all(&bad).is_err());
        assert!(gunzip_all(&one[..one.len() - 3]).is_err());
        assert_eq!(strip_suffix("a.tgz", ".gz").as_deref(), Some("a.tar"));
        assert_eq!(strip_suffix("A.GZ", ".gz").as_deref(), Some("A"));
        assert_eq!(strip_suffix("plain", ".gz"), None);
    }
}
