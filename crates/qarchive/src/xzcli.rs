//! `xz`, `unxz`, `xzcat`, `lzma`, `unlzma`, `lzcat` (XZ Utils 5.8
//! compatible messages and exit codes).

use crate::cli::{self, InputKind, Status};
use crate::lzma_enc::Options;
use crate::xz;
use qcore::Ctx;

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
                    let _ = writeln!(ctx.stdout, "xz (XZ Utils) 5.8.2 (qpsh)\nliblzma 5.8.2 (qpsh)");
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
                    let list = if v.is_empty() || v == "-" { cli::read_all(ctx).unwrap_or_default() } else { std::fs::read(cli::resolve(ctx, &v)).unwrap_or_default() };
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
                    let _ = writeln!(ctx.stdout, "xz (XZ Utils) 5.8.2 (qpsh)\nliblzma 5.8.2 (qpsh)");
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
                "dict" => lz.dict = cli::parse_size(v).ok_or(format!("{v}: Invalid multiplier suffix"))?.clamp(4096, 1 << 30) as usize,
                "lc" => lz.lc = num()?.min(4),
                "lp" => lz.lp = num()?.min(4),
                "pb" => lz.pb = num()?.min(4),
                "nice" => lz.nice = (num()? as usize).clamp(2, crate::lzma_enc::MATCH_LEN_MAX),
                "depth" => {
                    let d = num()?;
                    if d > 0 {
                        lz.depth = d;
                    }
                }
                "mode" => lz.normal = v == "normal",
                "mf" => {}
                _ => return Err(format!("{k}: Invalid option name")),
            }
        }
        if lz.lc + lz.lp > 4 {
            return Err("The sum of lc and lp must not exceed 4".into());
        }
    }
    Ok(lz)
}

fn compress(data: &[u8], o: &Opts, lz: &Options, threads: usize) -> Vec<u8> {
    if o.format == Format::Lzma {
        return xz::encode_alone(data, lz);
    }
    let eo = xz::EncodeOptions { lzma: *lz, check: o.check, threads, block_size: o.block_size, filters: o.filters.clone() };
    xz::encode(data, &eo)
}

/// Decode by format; errors in xz's words, with what was decoded before
/// the error (xz writes that out first).
fn decompress(data: &[u8], o: &Opts) -> Result<Vec<u8>, (Vec<u8>, String)> {
    let xz_partial = |data: &[u8]| -> Result<Vec<u8>, (Vec<u8>, String)> {
        if o.single_stream {
            return xz::decode_first(data, !o.ignore_check).map_err(|e| (Vec::new(), e));
        }
        let mut out = Vec::new();
        match xz::decode_into(data, !o.ignore_check, &mut out) {
            Ok(_) => Ok(out),
            Err(e) => Err((out, e)),
        }
    };
    let r = match o.format {
        Format::Lzma => crate::lzma::decode_alone(data).map_err(|e| (Vec::new(), e)),
        Format::Xz => xz_partial(data),
        Format::Auto => {
            if xz::is_xz(data) {
                xz_partial(data)
            } else if crate::lzma::is_lzma_alone(data) {
                crate::lzma::decode_alone(data).map_err(|e| (Vec::new(), e))
            } else {
                Err((Vec::new(), "file format not recognized".into()))
            }
        }
    };
    r.map_err(|(d, e)| (d, xz_message(&e)))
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
    let (data, meta) = if from_stdin {
        if o.mode == Mode::Compress && ctx.stdout_tty && !o.force {
            err(ctx, st, "Compressed data cannot be written to a terminal".into());
            return;
        }
        if o.mode != Mode::Compress && ctx.stdin_tty && !o.force {
            err(ctx, st, "Compressed data cannot be read from a terminal".into());
            return;
        }
        match cli::read_all(ctx) {
            Ok(d) => (d, None),
            Err(e) => {
                err(ctx, st, format!("{shown}: {}", cli::os_msg(&e)));
                return;
            }
        }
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
            InputKind::File(m) => match std::fs::read(&path) {
                Ok(d) => (d, Some(m)),
                Err(e) => {
                    err(ctx, st, format!("{name}: {}", cli::os_msg(&e)));
                    return;
                }
            },
        }
    };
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
                // xz looks at the data first: not compressed data is an error.
                let known = match o.format {
                    Format::Xz => xz::is_xz(&data),
                    Format::Lzma => crate::lzma::is_lzma_alone(&data),
                    Format::Auto => xz::is_xz(&data) || crate::lzma::is_lzma_alone(&data),
                };
                if known {
                    warn(ctx, st, format!("{name}: Filename has an unknown suffix, skipping"));
                } else {
                    err(ctx, st, format!("{name}: File format not recognized"));
                }
                return;
            }
        }
    };
    if let Some(out) = &out_name {
        if !o.force && cli::resolve(ctx, out).exists() {
            err(ctx, st, format!("{out}: File exists"));
            return;
        }
    }
    let t0 = std::time::Instant::now();
    let result = match o.mode {
        Mode::Compress => Ok(compress(&data, o, lz, threads)),
        _ => decompress(&data, o),
    };
    let outdata = match result {
        Ok(d) => d,
        Err((partial, m)) => {
            // To standard output, what was decoded goes out first.
            if out_name.is_none() && o.mode == Mode::Decompress && !partial.is_empty() {
                let _ = cli::write_stdout(ctx, &partial);
            }
            err(ctx, st, format!("{shown}: {m}"));
            return;
        }
    };
    if o.mode == Mode::Test {
        return;
    }
    let (comp, unc) = if o.mode == Mode::Compress { (outdata.len() as u64, data.len() as u64) } else { (data.len() as u64, outdata.len() as u64) };
    match &out_name {
        None => {
            if let Err(e) = cli::write_stdout(ctx, &outdata) {
                err(ctx, st, format!("(stdout): {}", cli::os_msg(&e)));
                return;
            }
        }
        Some(out) => {
            let op = cli::resolve(ctx, out);
            if let Err(e) = cli::write_output(&op, &outdata, o.force, meta.as_ref()) {
                err(ctx, st, format!("{out}: {}", cli::os_msg(&e)));
                return;
            }
            if !o.keep {
                if let Err(e) = cli::remove_input(&path) {
                    err(ctx, st, format!("{name}: Cannot remove: {}", cli::os_msg(&e)));
                }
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
        let data = match std::fs::read(&p) {
            Ok(d) => d,
            Err(e) => {
                st.error();
                let _ = writeln!(ctx.stderr, "{prog}: {name}: {}", cli::os_msg(&e));
                continue;
            }
        };
        if !xz::is_xz(&data) {
            st.error();
            let _ = writeln!(ctx.stderr, "{prog}: {name}: File format not recognized");
            continue;
        }
        let infos = match xz::decode(&data, false) {
            Ok((_, i)) => i,
            Err(e) => {
                st.error();
                let _ = writeln!(ctx.stderr, "{prog}: {name}: {}", xz_message(&e));
                continue;
            }
        };
        let streams = infos.len();
        let blocks: usize = infos.iter().map(|i| i.blocks).sum();
        let comp = data.len() as u64;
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
