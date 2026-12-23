//! `xz`, `unxz`, `xzcat`, `lzma`, `unlzma`, `lzcat` (XZ Utils 5.8
//! compatible messages and exit codes).

use crate::cli::{self, InputKind, Status};
use crate::xz::LzmaOptions as Options;
use crate::xz;
use qcore::stream::{self, Error, OutFile, To};
use qcore::Ctx;
use std::io::{BufRead, Read, Seek, SeekFrom, Write};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Compress,
    Decompress,
    Test,
    List,
}

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Auto,
    Xz,
    Lzma,
}

struct Opts {
    mode: Mode,
    format: Format,
    stdout: bool,
    keep: bool,
    force: bool,
    quiet: u32,
    verbose: u32,
    level: u32,
    extreme: bool,
    check: u8,
    threads: usize,
    block_size: Option<usize>,
    suffix: Option<String>,
    filters: Vec<(u64, Vec<u8>)>,
    lzma2: Option<String>,
    single_stream: bool,
    ignore_check: bool,
}

const HELP: &str = "Usage: xz [OPTION]... [FILE]...
Compress or decompress FILEs in the .xz format.

  -z, --compress      force compression
  -d, --decompress    force decompression
  -t, --test          test compressed file integrity
  -l, --list          list information about .xz files
  -k, --keep          keep (don't delete) input files
  -f, --force         force overwrite of output file and (de)compress links
  -c, --stdout        write to standard output and don't delete input files
  -0 ... -9           compression preset; default is 6
  -e, --extreme       try to improve compression ratio by using more CPU time
  -T, --threads=NUM   use at most NUM threads; the default is 0 which uses as
                      many threads as there are processor cores
  -q, --quiet         suppress warnings; specify twice to suppress errors too
  -v, --verbose       be verbose; specify twice for even more verbose
  -h, --help          display this short help and exit
  -V, --version       display the version number and exit

      --format=FMT    file format to encode or decode; possible values are
                      'auto' (default), 'xz', 'lzma' and 'alone'
  -C, --check=CHECK   integrity check type: 'none', 'crc32', 'crc64' (default)
                      or 'sha256'
      --block-size=SIZE  start a new .xz block after every SIZE bytes of input
      --single-stream decompress only the first stream
      --ignore-check  don't verify the integrity check when decompressing
  -S, --suffix=.SUF   use the suffix '.SUF' on compressed files
      --x86, --arm, --arm64, --armthumb, --powerpc, --sparc  BCJ filters
      --delta[=dist=N]  delta filter
      --lzma2[=OPTS]  LZMA2 with options preset=, dict=, lc=, lp=, pb=,
                      nice=, depth=, mode=fast|normal

With no FILE, or when FILE is -, read standard input.
";

pub fn xz(args: &[String], ctx: &mut Ctx) -> i32 {
    run(args, ctx)
}

fn run(args: &[String], ctx: &mut Ctx) -> i32 {
    let prog = args[0].rsplit(['/', '\\']).next().unwrap_or("xz").trim_end_matches(".exe").to_string();
    let mut o = Opts { mode: Mode::Compress, format: Format::Auto, stdout: false, keep: false, force: false, quiet: 0, verbose: 0, level: 6, extreme: false, check: xz::CHECK_CRC64, threads: 0, block_size: None, suffix: None, filters: Vec::new(), lzma2: None, single_stream: false, ignore_check: false };
    match prog.as_str() {
        "unxz" => o.mode = Mode::Decompress,
        "xzcat" => {
            o.mode = Mode::Decompress;
            o.stdout = true;
        }
        "lzma" => o.format = Format::Lzma,
        "unlzma" => {
            o.format = Format::Lzma;
            o.mode = Mode::Decompress;
        }
        "lzcat" => {
            o.format = Format::Lzma;
            o.mode = Mode::Decompress;
            o.stdout = true;
        }
        _ => {}
    }
    let mut files: Vec<String> = Vec::new();
    let mut i = 1;
    let mut only_files = false;
    let usage_err = |ctx: &mut Ctx, m: String| {
        let _ = writeln!(ctx.stderr, "{prog}: {m}");
        let _ = writeln!(ctx.stderr, "{prog}: Try '{prog} --help' for more information.");
        1
    };
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if only_files || a == "-" || !a.starts_with('-') {
            files.push(a.clone());
            continue;
        }
        if a == "--" {
            only_files = true;
            continue;
        }
        if let Some(long) = a.strip_prefix("--") {
            let (name, val) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (long, None),
            };
            let needs = matches!(name, "format" | "check" | "threads" | "block-size" | "suffix" | "memlimit" | "memlimit-compress" | "memlimit-decompress" | "memory" | "files" | "files0");
            let val = if needs && val.is_none() {
                if i < args.len() {
                    i += 1;
                    Some(args[i - 1].clone())
                } else {
                    return usage_err(ctx, format!("option '--{name}' requires an argument"));
                }
            } else {
                val
            };
            let v = val.clone().unwrap_or_default();
            match name {
                "compress" => o.mode = Mode::Compress,
                "decompress" | "uncompress" => o.mode = Mode::Decompress,
                "test" => o.mode = Mode::Test,
                "list" => o.mode = Mode::List,
                "keep" => o.keep = true,
                "force" => o.force = true,
                "stdout" | "to-stdout" => o.stdout = true,
                "quiet" => o.quiet += 1,
                "verbose" => o.verbose += 1,
                "no-warn" | "no-sparse" | "robot" | "no-adjust" | "flush-timeout" | "info-memory" => {}
                "extreme" => o.extreme = true,
                "fast" => o.level = 0,
                "best" => o.level = 9,
                "single-stream" => o.single_stream = true,
                "ignore-check" => o.ignore_check = true,
                "help" | "long-help" => {
                    let _ = ctx.stdout.write_all(HELP.replace("xz [", &format!("{prog} [")).as_bytes());
                    return 0;
                }
                "version" => {
                    let _ = writeln!(ctx.stdout, "xz (XZ Utils) 5.8.5 (qpsh)\nliblzma 5.8.5 (qpsh)");
                    return 0;
                }
                "format" => {
                    o.format = match v.as_str() {
                        "auto" => Format::Auto,
                        "xz" => Format::Xz,
                        "lzma" | "alone" => Format::Lzma,
                        "raw" => return usage_err(ctx, "the raw format is not supported".into()),
                        _ => return usage_err(ctx, format!("{v}: Unknown file format type")),
                    }
                }
                "check" => {
                    o.check = match v.as_str() {
                        "none" => xz::CHECK_NONE,
                        "crc32" => xz::CHECK_CRC32,
                        "crc64" => xz::CHECK_CRC64,
                        "sha256" => xz::CHECK_SHA256,
                        _ => return usage_err(ctx, format!("{v}: Unsupported integrity check type")),
                    }
                }
                "threads" => match v.parse::<usize>() {
                    Ok(n) => o.threads = n,
                    Err(_) => return usage_err(ctx, format!("{v}: Invalid argument to --threads")),
                },
                "block-size" => match cli::parse_size(&v) {
                    Some(n) if n > 0 => o.block_size = Some(n as usize),
                    _ => return usage_err(ctx, format!("{v}: Invalid multiplier suffix")),
                },
                "suffix" => o.suffix = Some(if v.starts_with('.') { v.clone() } else { format!(".{v}") }),
                "memlimit" | "memlimit-compress" | "memlimit-decompress" | "memory" => {}
                "files" | "files0" => {
                    let sep = if name == "files0" { '\0' } else { '\n' };
                    let list = if v.is_empty() || v == "-" { cli::read_all(ctx) } else { std::fs::read(cli::resolve(ctx, &v)).unwrap_or_default() };
                    for f in String::from_utf8_lossy(&list).split(sep).filter(|s| !s.is_empty()) {
                        files.push(f.to_string());
                    }
                }
                "x86" => o.filters.push((xz::FILTER_X86, Vec::new())),
                "arm" => o.filters.push((xz::FILTER_ARM, Vec::new())),
                "arm64" => o.filters.push((xz::FILTER_ARM64, Vec::new())),
                "armthumb" => o.filters.push((xz::FILTER_ARMTHUMB, Vec::new())),
                "powerpc" => o.filters.push((xz::FILTER_POWERPC, Vec::new())),
                "sparc" => o.filters.push((xz::FILTER_SPARC, Vec::new())),
                "delta" => {
                    let dist = v.strip_prefix("dist=").and_then(|d| d.parse::<u32>().ok()).unwrap_or(1).clamp(1, 256);
                    o.filters.push((xz::FILTER_DELTA, vec![(dist - 1) as u8]));
                }
                "lzma2" | "lzma1" => o.lzma2 = Some(v.clone()),
                _ => return usage_err(ctx, format!("unrecognized option '--{name}'")),
            }
            continue;
        }
        // Short options, possibly bundled (-dc, -9e, -T4).
        let chars: Vec<char> = a[1..].chars().collect();
        let mut k = 0;
        while k < chars.len() {
            let c = chars[k];
            k += 1;
            match c {
                'z' => o.mode = Mode::Compress,
                'd' => o.mode = Mode::Decompress,
                't' => o.mode = Mode::Test,
                'l' => o.mode = Mode::List,
                'k' => o.keep = true,
                'f' => o.force = true,
                'c' => o.stdout = true,
                'q' => o.quiet += 1,
                'v' => o.verbose += 1,
                'Q' => {}
                'e' => o.extreme = true,
                '0'..='9' => o.level = c as u32 - '0' as u32,
                'h' | 'H' => {
                    let _ = ctx.stdout.write_all(HELP.replace("xz [", &format!("{prog} [")).as_bytes());
                    return 0;
                }
                'V' => {
                    let _ = writeln!(ctx.stdout, "xz (XZ Utils) 5.8.5 (qpsh)\nliblzma 5.8.5 (qpsh)");
                    return 0;
                }
                'T' | 'C' | 'S' | 'F' | 'M' => {
                    let rest: String = chars[k..].iter().collect();
                    let v = if !rest.is_empty() {
                        k = chars.len();
                        rest
                    } else if i < args.len() {
                        i += 1;
                        args[i - 1].clone()
                    } else {
                        return usage_err(ctx, format!("option requires an argument -- '{c}'"));
                    };
                    let long = match c {
                        'T' => "--threads",
                        'C' => "--check",
                        'S' => "--suffix",
                        'F' => "--format",
                        _ => "--memlimit",
                    };
                    let _ = long;
                    match c {
                        'T' => match v.parse::<usize>() {
                            Ok(n) => o.threads = n,
                            Err(_) => return usage_err(ctx, format!("{v}: Invalid argument to --threads")),
                        },
                        'C' => {
                            o.check = match v.as_str() {
                                "none" => xz::CHECK_NONE,
                                "crc32" => xz::CHECK_CRC32,
                                "crc64" => xz::CHECK_CRC64,
                                "sha256" => xz::CHECK_SHA256,
                                _ => return usage_err(ctx, format!("{v}: Unsupported integrity check type")),
                            }
                        }
                        'S' => o.suffix = Some(if v.starts_with('.') { v } else { format!(".{v}") }),
                        'F' => {
                            o.format = match v.as_str() {
                                "auto" => Format::Auto,
                                "xz" => Format::Xz,
                                "lzma" | "alone" => Format::Lzma,
                                _ => return usage_err(ctx, format!("{v}: Unknown file format type")),
                            }
                        }
                        _ => {}
                    }
                }
                _ => return usage_err(ctx, format!("invalid option -- '{c}'")),
            }
        }
    }
    if files.is_empty() {
        files.push("-".into());
    }
    let threads = if o.threads == 0 { cli::cores() } else { o.threads };
    let lz = match lzma_options(&o) {
        Ok(l) => l,
        Err(e) => return usage_err(ctx, e),
    };
    let mut st = Status::default();
    if o.mode == Mode::List {
        return list(ctx, &prog, &files, &o);
    }
    for f in &files {
        one(ctx, &prog, f, &o, &lz, threads, &mut st);
        if qcore::interrupted() {
            return 130;
        }
    }
    st.0
}

fn lzma_options(o: &Opts) -> Result<Options, String> {
    let mut lz = Options::preset(o.level, o.extreme);
    if let Some(spec) = &o.lzma2 {
        for kv in spec.split(',').filter(|s| !s.is_empty()) {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            let num = || v.parse::<u32>().map_err(|_| format!("{v}: Invalid option value"));
            match k {
                "preset" => {
                    let e = v.ends_with('e');
                    let n: u32 = v.trim_end_matches('e').parse().map_err(|_| format!("{v}: Invalid compression preset"))?;
                    lz = Options::preset(n, e);
                }
                "dict" => lz.dict = Some(cli::parse_size(v).ok_or(format!("{v}: Invalid multiplier suffix"))?.clamp(4096, 1536 << 20) as u32),
                "lc" => lz.lc = Some(num()?.min(4)),
                "lp" => lz.lp = Some(num()?.min(4)),
                "pb" => lz.pb = Some(num()?.min(4)),
                "nice" => lz.nice = Some(num()?.clamp(2, 273)),
                "depth" => lz.depth = Some(num()?),
                "mode" => lz.normal = Some(v == "normal"),
                "mf" => {}
                _ => return Err(format!("{k}: Invalid option name")),
            }
        }
        if lz.lc.unwrap_or(3) + lz.lp.unwrap_or(0) > 4 {
            return Err("The sum of lc and lp must not exceed 4".into());
        }
    }
    Ok(lz)
}

/// What is in a file that starts with `head`.
fn format_of(head: &[u8], o: &Opts) -> Option<xz::What> {
    let all = if o.single_stream { xz::What::First } else { xz::What::All };
    match o.format {
        Format::Lzma => xz::is_lzma_alone(head).then_some(xz::What::Alone),
        Format::Xz => xz::is_xz(head).then_some(all),
        Format::Auto if xz::is_xz(head) => Some(all),
        Format::Auto => xz::is_lzma_alone(head).then_some(xz::What::Alone),
    }
}

/// Compress or decompress; the sizes before and after.
fn work(r: &mut dyn BufRead, w: &mut dyn Write, o: &Opts, lz: &Options, threads: usize) -> Result<(u64, u64), Error> {
    if o.mode == Mode::Compress {
        if o.format == Format::Lzma {
            return xz::encode_alone_stream(r, w, lz);
        }
        let eo = xz::EncodeOptions { lzma: *lz, check: o.check, threads, block_size: o.block_size, filters: o.filters.clone() };
        return xz::encode_stream(r, w, &eo);
    }
    let what = format_of(r.fill_buf().map_err(Error::Read)?, o).ok_or_else(|| Error::Data("file format not recognized".into()))?;
    xz::decode_stream(r, w, what, !o.ignore_check)
}

fn xz_message(e: &str) -> String {
    let l = e.to_ascii_lowercase();
    if l.contains("not recognized") {
        "File format not recognized".into()
    } else if l.contains("truncated") || l.contains("unexpected end") {
        "Unexpected end of input".into()
    } else if l.contains("unsupported filter") {
        "Unsupported filter chain".into()
    } else if l.contains("unsupported") {
        "Unsupported options".into()
    } else {
        "Compressed data is corrupt".into()
    }
}

fn suffixes(o: &Opts) -> Vec<(String, String)> {
    // (compressed suffix, replacement when decompressing)
    let mut v = Vec::new();
    if let Some(s) = &o.suffix {
        v.push((s.clone(), String::new()));
    }
    match o.format {
        Format::Lzma => {
            v.push((".lzma".into(), String::new()));
            v.push((".tlz".into(), ".tar".into()));
        }
        _ => {
            v.push((".xz".into(), String::new()));
            v.push((".txz".into(), ".tar".into()));
            if o.format == Format::Auto && o.mode != Mode::Compress {
                v.push((".lzma".into(), String::new()));
                v.push((".tlz".into(), ".tar".into()));
            }
        }
    }
    v
}

fn one(ctx: &mut Ctx, prog: &str, name: &str, o: &Opts, lz: &Options, threads: usize, st: &mut Status) {
    let err = |ctx: &mut Ctx, st: &mut Status, m: String| {
        st.error();
        if o.quiet < 2 {
            let _ = writeln!(ctx.stderr, "{prog}: {m}");
        }
    };
    let warn = |ctx: &mut Ctx, st: &mut Status, m: String| {
        st.warn();
        if o.quiet < 1 {
            let _ = writeln!(ctx.stderr, "{prog}: {m}");
        }
    };
    let from_stdin = name == "-";
    let shown = if from_stdin { "(stdin)".to_string() } else { name.to_string() };
    // Input.
    let path = cli::resolve(ctx, name);
    let (mut input, meta) = if from_stdin {
        if o.mode == Mode::Compress && ctx.stdout_tty && !o.force {
            err(ctx, st, "Compressed data cannot be written to a terminal".into());
            return;
        }
        if o.mode != Mode::Compress && ctx.stdin_tty && !o.force {
            err(ctx, st, "Compressed data cannot be read from a terminal".into());
            return;
        }
        (None, None)
    } else {
        match cli::input_kind(&path) {
            InputKind::Dir => {
                warn(ctx, st, format!("{name}: Is a directory, skipping"));
                return;
            }
            InputKind::Missing(e) => {
                err(ctx, st, format!("{name}: {}", cli::os_msg(&e)));
                return;
            }
            InputKind::File(m) => match std::fs::File::open(&path) {
                Ok(f) => (Some(f), Some(m)),
                Err(e) => {
                    err(ctx, st, format!("{name}: {}", cli::os_msg(&e)));
                    return;
                }
            },
        }
    };
    // A file is looked at before anything is made of it.
    let mut known = true;
    if let (Some(f), true) = (&mut input, o.mode != Mode::Compress) {
        match stream::peek(f, 16) {
            Ok(h) => known = format_of(&h, o).is_some(),
            Err(e) => {
                err(ctx, st, format!("{name}: {}", cli::os_msg(&e)));
                return;
            }
        }
    }
    let to_stdout = o.stdout || from_stdin;
    // Output name.
    let out_name = if to_stdout || o.mode == Mode::Test {
        None
    } else if o.mode == Mode::Compress {
        let suf = o.suffix.clone().unwrap_or_else(|| if o.format == Format::Lzma { ".lzma".into() } else { ".xz".into() });
        if !o.force && suffixes(o).iter().any(|(s, _)| name.len() > s.len() && name.ends_with(s.as_str())) {
            warn(ctx, st, format!("{name}: File already has '{}' suffix, skipping", suffixes(o).into_iter().find(|(s, _)| name.ends_with(s.as_str())).unwrap().0));
            return;
        }
        Some(format!("{name}{suf}"))
    } else {
        match suffixes(o).into_iter().find(|(s, _)| name.len() > s.len() && name.ends_with(s.as_str())) {
            Some((s, rep)) => Some(format!("{}{rep}", &name[..name.len() - s.len()])),
            None => {
                if known {
                    warn(ctx, st, format!("{name}: Filename has an unknown suffix, skipping"));
                } else {
                    err(ctx, st, format!("{name}: File format not recognized"));
                }
                return;
            }
        }
    };
    if !known {
        err(ctx, st, format!("{name}: File format not recognized"));
        return;
    }
    let mut to = match &out_name {
        None if o.mode == Mode::Test => To::Nowhere,
        None => To::Stdout,
        Some(out) => {
            let op = cli::resolve(ctx, out);
            if !o.force && op.exists() {
                err(ctx, st, format!("{out}: File exists"));
                return;
            }
            match OutFile::create(&op, o.force) {
                Ok(f) => To::File(f),
                Err(e) => {
                    err(ctx, st, format!("{out}: {}", cli::os_msg(&e)));
                    return;
                }
            }
        }
    };
    let t0 = std::time::Instant::now();
    let (r, failed) = stream::filter(ctx, &mut input, &mut to, |r, w| work(r, w, o, lz, threads));
    let (before, after) = match (r, failed) {
        (Ok(sizes), None) => sizes,
        (_, Some(e)) | (Err(Error::Write(e)), None) => {
            err(ctx, st, format!("{}: {}", out_name.as_deref().unwrap_or("(stdout)"), cli::os_msg(&e)));
            return;
        }
        (Err(Error::Read(e)), None) => {
            err(ctx, st, format!("{shown}: {}", cli::os_msg(&e)));
            return;
        }
        (Err(Error::Data(e)), None) => {
            err(ctx, st, format!("{shown}: {}", if o.mode == Mode::Compress { e } else { xz_message(&e) }));
            return;
        }
    };
    if o.mode == Mode::Test {
        return;
    }
    let (comp, unc) = if o.mode == Mode::Compress { (after, before) } else { (before, after) };
    if let To::File(f) = to {
        f.finish(meta.as_ref());
        drop(input);
        if !o.keep {
            if let Err(e) = cli::remove_input(&path) {
                err(ctx, st, format!("{name}: Cannot remove: {}", cli::os_msg(&e)));
            }
        }
    }
    if o.verbose > 0 {
        let secs = t0.elapsed().as_secs_f64();
        let speed = if secs > 0.0 { format!(", {}/s", cli::nice_size((unc as f64 / secs) as u64)) } else { String::new() };
        let _ = writeln!(ctx.stderr, "{shown}: {} / {} = {}{}", cli::nice_size(comp), cli::nice_size(unc), cli::ratio(comp, unc), if o.verbose > 1 { speed } else { String::new() });
    }
}

fn list(ctx: &mut Ctx, prog: &str, files: &[String], o: &Opts) -> i32 {
    let mut st = Status::default();
    let mut tot = (0usize, 0usize, 0u64, 0u64, 0usize);
    let mut all_checks: Vec<&'static str> = Vec::new();
    let mut lines = String::new();
    let mut shown_header = false;
    for name in files {
        if name == "-" {
            st.error();
            let _ = writeln!(ctx.stderr, "{prog}: --list does not support reading from standard input");
            continue;
        }
        let p = cli::resolve(ctx, name);
        let opened = std::fs::File::open(&p).and_then(|mut f| Ok((stream::peek(&mut f, 6)?, f.metadata()?.len(), f)));
        let (head, len, mut file) = match opened {
            Ok(x) => x,
            Err(e) => {
                st.error();
                let _ = writeln!(ctx.stderr, "{prog}: {name}: {}", cli::os_msg(&e));
                continue;
            }
        };
        if !xz::is_xz(&head) {
            st.error();
            let _ = writeln!(ctx.stderr, "{prog}: {name}: File format not recognized");
            continue;
        }
        let mut read = |at: u64, n: usize| {
            let mut b = vec![0; n];
            file.seek(SeekFrom::Start(at)).and_then(|_| file.read_exact(&mut b)).map(|_| b).map_err(|_| "unexpected end of input".to_string())
        };
        let infos = match xz::list_info_at(len, &mut read) {
            Ok(i) => i,
            Err(e) => {
                st.error();
                let _ = writeln!(ctx.stderr, "{prog}: {name}: {}", xz_message(&e));
                continue;
            }
        };
        let streams = infos.len();
        let blocks: usize = infos.iter().map(|i| i.blocks).sum();
        let comp = len;
        let unc: u64 = infos.iter().map(|i| i.uncompressed).sum();
        let pad: u64 = infos.iter().map(|i| i.padding).sum();
        let mut checks: Vec<&str> = infos.iter().map(|i| xz::check_name(i.check)).collect();
        checks.dedup();
        let check = checks.join(",");
        for c in &checks {
            if !all_checks.contains(c) {
                all_checks.push(c);
            }
        }
        if o.verbose > 0 {
            lines.push_str(&format!(
                "{name} (1/1)\n  Streams:           {streams}\n  Blocks:            {blocks}\n  Compressed size:   {}\n  Uncompressed size: {}\n  Ratio:             {}\n  Check:             {check}\n  Stream Padding:    {}\n",
                cli::nice_size(comp),
                cli::nice_size(unc),
                cli::ratio(comp, unc),
                cli::nice_size(pad)
            ));
        } else {
            if !shown_header {
                lines.push_str("Strms  Blocks   Compressed Uncompressed  Ratio  Check   Filename\n");
                shown_header = true;
            }
            lines.push_str(&format!("{streams:>5} {blocks:>7} {:>12} {:>12}  {:>5}  {check:<7} {name}\n", cli::nice_size(comp), cli::nice_size(unc), cli::ratio(comp, unc)));
        }
        tot = (tot.0 + streams, tot.1 + blocks, tot.2 + comp, tot.3 + unc, tot.4 + 1);
    }
    if o.verbose == 0 && tot.4 > 1 {
        lines.push_str(&"-".repeat(79));
        lines.push('\n');
        lines.push_str(&format!("{:>5} {:>7} {:>12} {:>12}  {:>5}  {:<7} {} files\n", tot.0, tot.1, cli::nice_size(tot.2), cli::nice_size(tot.3), cli::ratio(tot.2, tot.3), all_checks.join(","), tot.4));
    }
    let _ = ctx.stdout.write_all(lines.as_bytes());
    st.0
}
