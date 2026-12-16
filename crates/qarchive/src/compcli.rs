//! `bzip2`/`bunzip2`/`bzcat` (bzip2 1.0.8 messages) and
//! `zstd`/`unzstd`/`zstdcat` (zstd 1.5 messages).

use crate::cli::{self, InputKind};
use qcore::Ctx;

fn prog_of(a0: &str) -> String {
    a0.rsplit(['/', '\\']).next().unwrap_or(a0).trim_end_matches(".exe").to_ascii_lowercase()
}

// ------------------------------------------------------------ bzip2

const BZ_HELP: &str = "bzip2, a block-sorting file compressor.  Version 1.0.8 (qpsh).

   usage: bzip2 [flags and input files in any order]

   -h --help           print this message
   -d --decompress     force decompression
   -z --compress       force compression
   -k --keep           keep (don't delete) input files
   -f --force          overwrite existing output files
   -t --test           test compressed file integrity
   -c --stdout         output to standard out
   -q --quiet          suppress noncritical error messages
   -v --verbose        be verbose (a 2nd -v gives more)
   -L --license        display software version & license
   -V --version        display software version & license
   -s --small          use less memory (at most 2500k)
   -1 .. -9            set block size to 100k .. 900k
   --fast              alias for -1
   --best              alias for -9

   If no file names are given, bzip2 compresses or decompresses
   from standard input to standard output.
";

pub fn bzip2(args: &[String], ctx: &mut Ctx) -> i32 {
    let prog = prog_of(&args[0]);
    let (mut decompress, mut test, mut keep, mut force, mut stdout, mut quiet, mut verbose) = (prog == "bunzip2" || prog == "bzcat", false, false, false, prog == "bzcat", false, 0);
    let mut level = 9u32;
    let mut files = Vec::new();
    let mut only = false;
    for a in &args[1..] {
        if only || !a.starts_with('-') || a == "-" {
            files.push(a.clone());
            continue;
        }
        match a.as_str() {
            "--" => only = true,
            "--decompress" => decompress = true,
            "--compress" => decompress = false,
            "--keep" => keep = true,
            "--force" => force = true,
            "--test" => test = true,
            "--stdout" => stdout = true,
            "--quiet" => quiet = true,
            "--verbose" => verbose += 1,
            "--small" | "--repetitive-fast" | "--repetitive-best" => {}
            "--fast" => level = 1,
            "--best" => level = 9,
            "--help" => {
                let _ = ctx.stderr.write_all(BZ_HELP.as_bytes());
                return 0;
            }
            "--license" | "--version" => {
                let _ = writeln!(ctx.stdout, "bzip2, a block-sorting file compressor.  Version 1.0.8 (qpsh).");
                return 0;
            }
            s if s.starts_with("--") => {
                let _ = writeln!(ctx.stderr, "{prog}: Bad flag `{s}'");
                let _ = ctx.stderr.write_all(BZ_HELP.as_bytes());
                return 1;
            }
            s => {
                for c in s[1..].chars() {
                    match c {
                        'd' => decompress = true,
                        'z' => decompress = false,
                        'k' => keep = true,
                        'f' => force = true,
                        't' => test = true,
                        'c' => stdout = true,
                        'q' => quiet = true,
                        'v' => verbose += 1,
                        's' => {}
                        '1'..='9' => level = c as u32 - '0' as u32,
                        'h' => {
                            let _ = ctx.stderr.write_all(BZ_HELP.as_bytes());
                            return 0;
                        }
                        'L' | 'V' => {
                            let _ = writeln!(ctx.stdout, "bzip2, a block-sorting file compressor.  Version 1.0.8 (qpsh).");
                            return 0;
                        }
                        _ => {
                            let _ = writeln!(ctx.stderr, "{prog}: Bad flag `{s}'");
                            let _ = ctx.stderr.write_all(BZ_HELP.as_bytes());
                            return 1;
                        }
                    }
                }
            }
        }
    }
    let _ = quiet;
    if files.is_empty() {
        files.push("-".into());
    }
    let mut status = 0;
    // bzip2 aligns names to the longest one (at least "(stdin)").
    let longest = files.iter().map(|f| f.len()).max().unwrap_or(0).max(7);
    for name in &files {
        let from_stdin = name == "-";
        let shown = if from_stdin { "(stdin)".to_string() } else { name.clone() };
        let pad = " ".repeat(longest - shown.len().min(longest));
        let path = cli::resolve(ctx, name);
        if !from_stdin && !test && !decompress {
            for suf in [".bz2", ".bz", ".tbz2", ".tbz"] {
                if name.ends_with(suf) && !stdout {
                    let _ = writeln!(ctx.stderr, "{prog}: Input file {name} already has {suf} suffix.");
                    status = status.max(1);
                }
            }
            if name.ends_with(".bz2") || name.ends_with(".bz") || name.ends_with(".tbz2") || name.ends_with(".tbz") {
                if !stdout {
                    continue;
                }
            }
        }
        let (data, meta) = if from_stdin {
            if !decompress && !test && ctx.stdout_tty {
                let _ = writeln!(ctx.stderr, "{prog}: I won't write compressed data to a terminal.");
                let _ = writeln!(ctx.stderr, "{prog}: For help, type: `{prog} --help'.");
                return 1;
            }
            (cli::read_all(ctx).unwrap_or_default(), None)
        } else {
            match cli::input_kind(&path) {
                InputKind::Dir => {
                    let _ = writeln!(ctx.stderr, "{prog}: Input file {name} is a directory.");
                    status = status.max(1);
                    continue;
                }
                InputKind::Missing(e) => {
                    let _ = writeln!(ctx.stderr, "{prog}: Can't open input file {name}: {}.", cli::os_msg(&e));
                    status = status.max(1);
                    continue;
                }
                InputKind::File(m) => match std::fs::read(&path) {
                    Ok(d) => (d, Some(m)),
                    Err(e) => {
                        let _ = writeln!(ctx.stderr, "{prog}: Can't open input file {name}: {}.", cli::os_msg(&e));
                        status = status.max(1);
                        continue;
                    }
                },
            }
        };
        let to_stdout = stdout || from_stdin;
        if test || decompress {
            let mut out = Vec::new();
            let r = crate::bzip2::decompress_into(&data, &mut out);
            let bad = match &r {
                Ok(()) => None,
                Err(e) if e.starts_with("trailing garbage") => {
                    if !quiet {
                        let _ = writeln!(ctx.stderr, "{prog}: {shown}: trailing garbage after EOF ignored");
                    }
                    None
                }
                Err(e) => Some(e.clone()),
            };
            if let Some(e) = bad {
                if e.contains("not a bzip2") {
                    let _ = writeln!(ctx.stderr, "{prog}: {shown} is not a bzip2 file.");
                } else if e.contains("unexpected end") {
                    if to_stdout && !test {
                        let _ = cli::write_stdout(ctx, &out);
                    }
                    let _ = write!(ctx.stderr, "\n{prog}: Compressed file ends unexpectedly;\n\tperhaps it is corrupted?  *Possible* reason follows.\n{prog}: No error\n\tInput file = {shown}, output file = {}\n\nIt is possible that the compressed file(s) have become corrupted.\nYou can use the -tvv option to test integrity of such files.\n\nYou can use the `bzip2recover' program to attempt to recover\ndata from undamaged sections of corrupted files.\n\n", if to_stdout { "(stdout)" } else { "(none)" });
                } else {
                    let _ = write!(ctx.stderr, "\n{prog}: Data integrity error when decompressing.\n\tInput file = {shown}, output file = {}\n\nIt is possible that the compressed file(s) have become corrupted.\nYou can use the -tvv option to test integrity of such files.\n\nYou can use the `bzip2recover' program to attempt to recover\ndata from undamaged sections of corrupted files.\n\n", if to_stdout { "(stdout)" } else { "(none)" });
                }
                status = 2;
                continue;
            }
            if test {
                if verbose > 0 {
                    let _ = writeln!(ctx.stderr, "  {shown}: {pad}ok");
                }
                continue;
            }
            if to_stdout {
                if let Err(e) = cli::write_stdout(ctx, &out) {
                    let _ = writeln!(ctx.stderr, "{prog}: I/O or other error, bailing out.  Possible reason follows.\n{prog}: {}", cli::os_msg(&e));
                    return 1;
                }
                continue;
            }
            let out_name = [(".bz2", ""), (".bz", ""), (".tbz2", ".tar"), (".tbz", ".tar")].iter().find(|(s, _)| name.len() > s.len() && name.ends_with(s)).map(|(s, r)| format!("{}{r}", &name[..name.len() - s.len()]));
            let out_name = match out_name {
                Some(n) => n,
                None => {
                    let n = format!("{name}.out");
                    let _ = writeln!(ctx.stderr, "{prog}: Can't guess original name for {name} -- using {n}");
                    n
                }
            };
            if let Err(e) = finish_output(ctx, &prog, name, &out_name, &out, force, keep, meta.as_ref(), "bz") {
                status = status.max(e);
                continue;
            }
            if verbose > 0 {
                let _ = writeln!(ctx.stderr, "  {name}: {pad}done");
            }
        } else {
            let c = crate::bzip2::compress(&data, level);
            if to_stdout {
                if let Err(e) = cli::write_stdout(ctx, &c) {
                    let _ = writeln!(ctx.stderr, "{prog}: I/O or other error, bailing out.  Possible reason follows.\n{prog}: {}", cli::os_msg(&e));
                    return 1;
                }
            } else if let Err(e) = finish_output(ctx, &prog, name, &format!("{name}.bz2"), &c, force, keep, meta.as_ref(), "bz") {
                status = status.max(e);
                continue;
            }
            if verbose > 0 {
                let (i, o) = (data.len() as f64, c.len() as f64);
                if data.is_empty() {
                    let _ = writeln!(ctx.stderr, "  {shown}: {pad}no data compressed.");
                } else {
                    let _ = writeln!(ctx.stderr, "  {shown}: {pad}{:6.3}:1, {:6.3} bits/byte, {:5.2}% saved, {} in, {} out.", i / o, 8.0 * o / i, 100.0 * (1.0 - o / i), data.len(), c.len());
                }
            }
        }
    }
    status
}

/// Write a (de)compressed file next to the input; remove the input
/// unless `keep`. Returns the exit status on failure.
#[allow(clippy::too_many_arguments)]
fn finish_output(ctx: &mut Ctx, prog: &str, input: &str, out_name: &str, data: &[u8], force: bool, keep: bool, meta: Option<&std::fs::Metadata>, style: &str) -> Result<(), i32> {
    let op = cli::resolve(ctx, out_name);
    let mut force = force;
    if op.exists() && !force {
        if style == "bz" {
            let _ = writeln!(ctx.stderr, "{prog}: Output file {out_name} already exists.");
            return Err(1);
        }
        // zstd asks; without a terminal to answer, the answer is no.
        let _ = write!(ctx.stderr, "zstd: {out_name} already exists; overwrite (y/n) ? ");
        let _ = ctx.stderr.flush();
        let mut yes = false;
        if ctx.stdin_tty {
            let mut b = [0u8; 1];
            let mut line = Vec::new();
            while let Ok(1) = ctx.stdin.read(&mut b) {
                if b[0] == b'\n' {
                    break;
                }
                line.push(b[0]);
            }
            yes = matches!(line.first(), Some(b'y') | Some(b'Y'));
        }
        if !yes {
            let _ = writeln!(ctx.stderr, "Not overwritten  \n ");
            return Err(1);
        }
        force = true;
    }
    if let Err(e) = cli::write_output(&op, data, force, meta) {
        if style == "bz" {
            let _ = writeln!(ctx.stderr, "{prog}: Can't create output file {out_name}: {}.", cli::os_msg(&e));
        } else {
            let _ = writeln!(ctx.stderr, "zstd: {out_name}: {}", cli::os_msg(&e));
        }
        return Err(1);
    }
    if !keep {
        let _ = cli::remove_input(&cli::resolve(ctx, input));
    }
    Ok(())
}

// ------------------------------------------------------------ zstd

const ZSTD_HELP: &str = "Compress or decompress the INPUT file(s); reads from STDIN if INPUT is `-` or not provided.

Usage: zstd [OPTIONS...] [INPUT... | -] [-o OUTPUT]

Options:
  -o OUTPUT                     Write output to a single file, OUTPUT.
  -k, --keep                    Preserve INPUT file(s). [Default]
  --rm                          Remove INPUT file(s) after successful (de)compression.

  -#                            Desired compression level, where `#` is a number between 1 and 19;
                                lower numbers provide faster compression, higher numbers yield
                                better compression ratios. [Default: 3]

  -d, --decompress              Perform decompression.
  -D DICT                       (not supported here)
  -f, --force                   Disable input and output checks.
  -c, --stdout                  Write to STDOUT (even if it is a console) and keep the INPUT file(s).
  -t, --test                    Test compressed file integrity.
  -l, --list                    Print information about Zstandard-compressed files.
  -q, --quiet                   Suppress warnings; pass twice to suppress errors.
  -v, --verbose                 Increase verbosity level.
  -T#                           Spawn # compression threads. [Default: all cores here]
  -h                            Display short usage and exit.
  -V, --version                 Display the program version and exit.
";

fn hr(v: u64) -> String {
    let (val, suf) = if v >= 1 << 30 {
        (v as f64 / (1u64 << 30) as f64, " GiB")
    } else if v >= 1 << 20 {
        (v as f64 / (1u64 << 20) as f64, " MiB")
    } else if v >= 1 << 10 {
        (v as f64 / 1024.0, " KiB")
    } else {
        (v as f64, " B")
    };
    let prec = if val >= 100.0 || val as u64 == v { 0 } else if val >= 10.0 { 1 } else if val > 1.0 { 2 } else { 3 };
    format!("{val:6.prec$}{suf}")
}

pub fn zstd(args: &[String], ctx: &mut Ctx) -> i32 {
    let prog = prog_of(&args[0]);
    let (mut decompress, mut test, mut list, mut rm, mut force, mut stdout, mut quiet, mut verbose) = (prog == "unzstd" || prog == "zstdcat", false, false, false, false, prog == "zstdcat", 0, 0);
    let mut level = 3i32;
    let mut output: Option<String> = None;
    let mut threads = cli::cores();
    let mut files = Vec::new();
    let mut i = 1;
    let mut only = false;
    while i < args.len() {
        let a = args[i].clone();
        i += 1;
        if only || !a.starts_with('-') || a == "-" {
            files.push(a);
            continue;
        }
        match a.as_str() {
            "--" => only = true,
            "--decompress" | "--uncompress" => decompress = true,
            "--compress" => decompress = false,
            "--test" => test = true,
            "--list" => list = true,
            "--rm" => rm = true,
            "--keep" => rm = false,
            "--force" => force = true,
            "--stdout" => stdout = true,
            "--quiet" => quiet += 1,
            "--verbose" => verbose += 1,
            "--fast" => level = 1,
            "--ultra" | "--long" | "--no-progress" | "--progress" | "--check" | "--no-check" | "--sparse" | "--no-sparse" | "--content-size" | "--no-content-size" | "--single-thread" | "--adapt" | "--rsyncable" => {}
            "--version" => {
                let _ = writeln!(ctx.stdout, "*** Zstandard CLI (64-bit) v1.5.7 (qpsh) ***");
                return 0;
            }
            "--help" => {
                let _ = ctx.stdout.write_all(ZSTD_HELP.as_bytes());
                return 0;
            }
            s if s.starts_with("--threads=") => threads = s[10..].parse::<usize>().ok().filter(|&n| n > 0).unwrap_or_else(cli::cores),
            s if s.starts_with("--long=") || s.starts_with("--memory=") || s.starts_with("--format=") || s.starts_with("--output-dir-flat=") => {}
            s if s.starts_with("--") => {
                let _ = writeln!(ctx.stderr, "Incorrect parameter: {s}");
                return 1;
            }
            s => {
                let chars: Vec<char> = s[1..].chars().collect();
                let mut k = 0;
                while k < chars.len() {
                    let c = chars[k];
                    k += 1;
                    match c {
                        'd' => decompress = true,
                        'z' => decompress = false,
                        't' => test = true,
                        'l' => list = true,
                        'k' => rm = false,
                        'f' => force = true,
                        'c' => stdout = true,
                        'q' => quiet += 1,
                        'v' => verbose += 1,
                        'h' | 'H' => {
                            let _ = ctx.stdout.write_all(ZSTD_HELP.as_bytes());
                            return 0;
                        }
                        'V' => {
                            let _ = writeln!(ctx.stdout, "*** Zstandard CLI (64-bit) v1.5.7 (qpsh) ***");
                            return 0;
                        }
                        '0'..='9' => {
                            let mut n = c.to_digit(10).unwrap() as i32;
                            while k < chars.len() && chars[k].is_ascii_digit() {
                                n = n * 10 + chars[k].to_digit(10).unwrap() as i32;
                                k += 1;
                            }
                            level = n.max(1);
                        }
                        'T' => {
                            let rest: String = chars[k..].iter().collect();
                            k = chars.len();
                            let n: usize = rest.parse().unwrap_or(0);
                            threads = if n == 0 { cli::cores() } else { n };
                        }
                        'o' => {
                            let rest: String = chars[k..].iter().collect();
                            k = chars.len();
                            output = Some(if !rest.is_empty() {
                                rest
                            } else if i < args.len() {
                                i += 1;
                                args[i - 1].clone()
                            } else {
                                let _ = writeln!(ctx.stderr, "zstd: error: -o requires an argument");
                                return 1;
                            });
                        }
                        'D' => {
                            let _ = writeln!(ctx.stderr, "zstd: dictionaries are not supported");
                            return 1;
                        }
                        _ => {
                            let _ = writeln!(ctx.stderr, "Incorrect parameter: -{c}");
                            return 1;
                        }
                    }
                }
            }
        }
    }
    if files.is_empty() {
        files.push("-".into());
    }
    if list {
        return zstd_list(ctx, &files);
    }
    let mut status = 0;
    for name in &files {
        let from_stdin = name == "-";
        let shown = if from_stdin { "/*stdin*\\".to_string() } else { name.clone() };
        let path = cli::resolve(ctx, name);
        let (data, meta) = if from_stdin {
            if !decompress && !test && ctx.stdout_tty && !stdout && !force && output.is_none() {
                let _ = writeln!(ctx.stderr, "zstd: stdout is a console, aborting");
                return 1;
            }
            (cli::read_all(ctx).unwrap_or_default(), None)
        } else {
            match cli::input_kind(&path) {
                InputKind::Dir => {
                    let _ = writeln!(ctx.stderr, "zstd: {name} is a directory -- ignored");
                    status = 1;
                    continue;
                }
                InputKind::Missing(e) => {
                    let _ = writeln!(ctx.stderr, "zstd: can't stat {name} : {} -- ignored ", cli::os_msg(&e));
                    status = 1;
                    continue;
                }
                InputKind::File(m) => match std::fs::read(&path) {
                    Ok(d) => (d, Some(m)),
                    Err(e) => {
                        let _ = writeln!(ctx.stderr, "zstd: {name}: {}", cli::os_msg(&e));
                        status = 1;
                        continue;
                    }
                },
            }
        };
        let to_stdout = stdout || (from_stdin && output.is_none());
        if decompress || test {
            if !data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
                let _ = writeln!(ctx.stderr, "zstd: {shown}: unsupported format ");
                status = 1;
                continue;
            }
            let out = match crate::zstd::decompress(&data) {
                Ok(o) => o,
                Err(e) => {
                    let _ = writeln!(ctx.stderr, "zstd: {shown}: {}", e.trim_start_matches("zstd: "));
                    status = 1;
                    continue;
                }
            };
            if test {
                if quiet == 0 {
                    let _ = writeln!(ctx.stderr, "{shown:<20}: {} bytes ", out.len());
                }
                continue;
            }
            if to_stdout {
                if let Err(e) = cli::write_stdout(ctx, &out) {
                    let _ = writeln!(ctx.stderr, "zstd: {}", cli::os_msg(&e));
                    return 1;
                }
                continue;
            }
            let out_name = output.clone().or_else(|| [".zst", ".tzst"].iter().find(|s| name.len() > s.len() && name.ends_with(*s)).map(|s| {
                let stem = &name[..name.len() - s.len()];
                if *s == ".tzst" { format!("{stem}.tar") } else { stem.to_string() }
            }));
            let Some(out_name) = out_name else {
                let _ = writeln!(ctx.stderr, "zstd: {name}: unknown suffix -- ignored ");
                status = 1;
                continue;
            };
            if let Err(e) = finish_output(ctx, &prog, name, &out_name, &out, force, !rm, meta.as_ref(), "zstd") {
                status = status.max(e);
                continue;
            }
            if quiet == 0 {
                let _ = writeln!(ctx.stderr, "{shown:<20}: {} bytes ", out.len());
            }
        } else {
            let c = crate::zstd_enc::compress_threads(&data, level.min(22), threads);
            let out_name = output.clone().unwrap_or_else(|| format!("{name}.zst"));
            if to_stdout {
                if let Err(e) = cli::write_stdout(ctx, &c) {
                    let _ = writeln!(ctx.stderr, "zstd: {}", cli::os_msg(&e));
                    return 1;
                }
            } else {
                if !force && !from_stdin && name.ends_with(".zst") && output.is_none() {
                    let _ = writeln!(ctx.stderr, "zstd: {name} already has .zst suffix -- ignored ");
                    continue;
                }
                if let Err(e) = finish_output(ctx, &prog, name, &out_name, &c, force, !rm || from_stdin, meta.as_ref(), "zstd") {
                    status = status.max(e);
                    continue;
                }
            }
            if quiet == 0 && (!to_stdout || verbose > 0) {
                let pct = if data.is_empty() { 0.0 } else { c.len() as f64 * 100.0 / data.len() as f64 };
                let dest = if to_stdout { "/*stdout*\\".to_string() } else { out_name };
                let _ = writeln!(ctx.stderr, "{shown:<20} :{pct:6.2}%   ({} => {}, {dest}) ", hr(data.len() as u64), hr(c.len() as u64));
            }
        }
    }
    status
}

fn zstd_list(ctx: &mut Ctx, files: &[String]) -> i32 {
    let mut status = 0;
    let _ = writeln!(ctx.stdout, "Frames  Skips  Compressed  Uncompressed  Ratio  Check  Filename");
    for name in files {
        let data = match std::fs::read(cli::resolve(ctx, name)) {
            Ok(d) => d,
            Err(e) => {
                let _ = writeln!(ctx.stderr, "zstd: {name}: {}", cli::os_msg(&e));
                status = 1;
                continue;
            }
        };
        let unc = match crate::zstd::decompress(&data) {
            Ok(d) => d.len(),
            Err(_) => {
                let _ = writeln!(ctx.stderr, "zstd: {name}: not a zstd file");
                status = 1;
                continue;
            }
        };
        let ratio = if data.is_empty() { 0.0 } else { unc as f64 / data.len() as f64 };
        let sz = |v: usize| -> String {
            let s = hr(v as u64);
            let s = s.trim().to_string();
            let (num, unit) = s.split_once(' ').unwrap_or((&s, "B"));
            format!("{num:>7} {unit:>3}")
        };
        let _ = writeln!(ctx.stdout, "{:>6} {:>6} {} {:>9} {:>6.3}  {:<5}  {name}", 1, 0, sz(data.len()), sz(unc), ratio, "XXH64");
    }
    status
}
