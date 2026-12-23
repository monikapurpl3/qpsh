//! gzip, gunzip, zcat (GNU gzip compatible), on qcore's DEFLATE.

use std::path::Path;

use crate::common::*;
use qcore::gzip::{compress_stream, decompress_stream, parse_header, Header};
use qcore::stream::{self, Error, OutFile, To};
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
    let mut input = if is_stdin {
        if o.decompress && ctx.stdin_tty && !o.force {
            err(ctx.stderr, prog, "compressed data not read from a terminal. Use -f to force decompression.");
            return 1;
        }
        None
    } else {
        match std::fs::File::open(ctx.path(f)) {
            Ok(v) => Some(v),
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
    let meta = input.as_ref().and_then(|f| f.metadata().ok());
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
        let dst = format!("{f}{}", o.suffix);
        let mut to = match open_output(ctx, prog, &dst, o.force, to_stdout) {
            Ok(t) => t,
            Err(st) => return st,
        };
        let (r, failed) = stream::filter(ctx, &mut input, &mut to, |r, w| compress_stream(r, w, o.level, save_name.then_some(base), mtime, o.threads));
        let (before, after) = match (r, failed) {
            (Ok(sizes), None) => sizes,
            (r, failed) => return stopped(ctx, prog, disp, if to_stdout { None } else { Some(&dst) }, r.err(), failed),
        };
        // Like GNU, the ratio counts the compressed payload only.
        let hdr_len = 10 + if save_name { base.len() as u64 + 1 } else { 0 };
        let pct = ratio(after.saturating_sub(hdr_len + 8), before);
        let To::File(out) = to else {
            if o.verbose {
                let _ = writeln!(ctx.stderr, "{disp}:\t{pct}");
            }
            return 0;
        };
        out.finish(meta.as_ref());
        drop(input);
        if !o.keep {
            remove_input(&ctx.path(f));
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
    let pass = o.force && to_stdout && !o.test && !o.list;
    // A file is looked at before anything is made of it.
    let restore = o.no_name == Some(false);
    let mut stored: Option<Header> = None;
    if let Some(file) = &mut input {
        match stream::peek(file, if restore { 1 << 16 } else { 2 }) {
            Ok(h) if !pass && !h.starts_with(&[0x1f, 0x8b]) => {
                err(ctx.stderr, prog, format!("{disp}: not in gzip format"));
                return 1;
            }
            Ok(h) => stored = parse_header(&h).ok(),
            Err(e) => {
                file_err(ctx.stderr, prog, f, &e);
                return 1;
            }
        }
    }
    let mut dst = strip_suffix(f, &o.suffix).unwrap_or_default();
    // -N: restore the stored name (in the same directory) and time.
    if restore {
        if let Some(n) = stored.as_ref().and_then(|h| h.name.as_deref()).filter(|n| !n.is_empty() && !n.contains(['/', '\\'])) {
            dst = match f.rfind(['/', '\\']) {
                Some(i) => format!("{}{n}", &f[..=i]),
                None => n.to_string(),
            };
        }
    }
    let mut to = if o.test || o.list {
        To::Nowhere
    } else {
        match open_output(ctx, prog, &dst, o.force, to_stdout) {
            Ok(t) => t,
            Err(st) => return st,
        }
    };
    let (r, failed) = stream::filter(ctx, &mut input, &mut to, |r, w| {
        if !r.fill_buf().map_err(Error::Read)?.starts_with(&[0x1f, 0x8b]) {
            if pass {
                // gzip -cdf passes other data through (zcat -f is cat).
                return std::io::copy(r, w).map(|_| None).map_err(Error::Read);
            }
            return Err(Error::Data(String::new()));
        }
        decompress_stream(r, w).map(Some)
    });
    let done = match (r, failed) {
        (Ok(Some(d)), None) => d,
        (Ok(None), None) => return 0,
        (Err(Error::Data(e)), None) if e.is_empty() => {
            err(ctx.stderr, prog, format!("{disp}: not in gzip format"));
            return 1;
        }
        (r, failed) => return stopped(ctx, prog, disp, if matches!(to, To::File(_)) { Some(&dst) } else { None }, r.err(), failed),
    };
    let st = if let Some(w) = &done.warning {
        if !o.quiet && !o.list {
            let _ = writeln!(ctx.stderr, "\n{prog}: {disp}: {w}");
        }
        2
    } else {
        0
    };
    // The ratio counts the compressed payload, without header and trailer.
    let payload = done.input.saturating_sub(done.header.len as u64 + 8);
    if o.list {
        let name = if is_stdin { String::new() } else { strip_suffix(f, &o.suffix).unwrap_or_else(|| f.to_string()) };
        let (c, u) = (done.input, done.output);
        let _ = writeln!(ctx.stdout, "{c:>19} {u:>19} {} {name}", ratio(payload, u));
        totals.0 += c;
        totals.1 += u;
        totals.2 += 1;
        return st;
    }
    if o.test && o.verbose {
        let _ = writeln!(ctx.stderr, "{disp}:\t OK");
    }
    let To::File(out) = to else { return st };
    out.finish(meta.as_ref());
    if restore {
        set_mtime(&ctx.path(&dst), done.header.mtime);
    }
    drop(input);
    if !o.keep {
        remove_input(&ctx.path(f));
    }
    if o.verbose {
        let what = if o.keep { "created" } else { "replaced with" };
        let _ = writeln!(ctx.stderr, "{f}:\t{} -- {what} {dst}", ratio(payload, done.output));
    }
    st
}

/// Say why it stopped. `dst` is the output file's name.
fn stopped(ctx: &mut Ctx, prog: &str, disp: &str, dst: Option<&str>, e: Option<Error>, failed: Option<std::io::Error>) -> i32 {
    match (failed, e) {
        (Some(e), _) | (None, Some(Error::Write(e))) => match dst {
            None => return write_failed(ctx.stderr, prog, &e),
            Some(d) => file_err(ctx.stderr, prog, d, &e),
        },
        (None, Some(Error::Read(e))) => file_err(ctx.stderr, prog, disp, &e),
        // GNU starts mid-stream errors on a fresh line.
        (None, Some(Error::Data(e))) => drop(writeln!(ctx.stderr, "\n{prog}: {disp}: {e}")),
        (None, None) => {}
    }
    1
}

/// Stdout or a new file. The status if not: 2 when it exists (a warning,
/// as in GNU), 1 for an error.
fn open_output(ctx: &mut Ctx, prog: &str, dst: &str, force: bool, to_stdout: bool) -> Result<To, i32> {
    if to_stdout {
        return Ok(To::Stdout);
    }
    let p = ctx.path(dst);
    if p.exists() && !force {
        err(ctx.stderr, prog, format!("{dst} already exists;\tnot overwritten"));
        return Err(2);
    }
    OutFile::create(&p, force).map(To::File).map_err(|e| {
        file_err(ctx.stderr, prog, dst, &e);
        1
    })
}

fn remove_input(p: &Path) {
    if std::fs::remove_file(p).is_err() {
        // A read-only file goes too, as in GNU.
        if let Ok(m) = std::fs::metadata(p) {
            let mut perm = m.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = std::fs::set_permissions(p, perm);
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qcore::gzip::compress as gzip_bytes;

    fn gunzip_all(b: &[u8]) -> Result<(Vec<u8>, Header, Option<String>), String> {
        let (out, r) = stream::in_memory(b, decompress_stream);
        r.map(|d| (out, d.header, d.warning))
    }

    #[test]
    fn gzip_format() {
        let data = b"hello hello hello gzip".repeat(100);
        let one = gzip_bytes(&data, 9, Some("x.txt"), 1234, 0);
        let h = qcore::gzip::parse_header(&one).unwrap();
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
