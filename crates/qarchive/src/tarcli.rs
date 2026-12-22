//! `tar` (GNU tar 1.35 compatible): create, extract, list, append;
//! compression detected on read and chosen by -z/-j/-J/--zstd/-a.

use crate::cli;
use crate::tar::{self, Entry, Format, Kind};
use qcore::Ctx;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Op {
    Create,
    Extract,
    List,
    Append,
    Diff,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Comp {
    None,
    Gzip,
    Bzip2,
    Xz,
    Lzma,
    Zstd,
}

#[derive(Clone, Copy, PartialEq)]
enum Old {
    Overwrite,
    Keep,
    Skip,
    KeepNewer,
}

enum Arg {
    Name(String),
    Chdir(String),
}

struct Opts {
    op: Option<Op>,
    file: Option<String>,
    args: Vec<Arg>,
    verbose: u32,
    comp: Option<Comp>,
    auto_comp: bool,
    program: Option<String>,
    to_stdout: bool,
    old: Old,
    touch: bool,
    /// -p: modes as in the archive (else the umask, 022, is applied).
    same_perms: bool,
    strip: usize,
    excludes: Vec<String>,
    exclude_vcs: bool,
    files_from: Vec<String>,
    exclude_from: Vec<String>,
    wildcards: bool,
    recursion: bool,
    deref: bool,
    format: Format,
    owner: Option<(String, u64)>,
    group: Option<(String, u64)>,
    numeric: bool,
    mtime: Option<i64>,
    sort: bool,
    transforms: Vec<(qregex::Regex, String, bool)>,
    totals: bool,
    absolute: bool,
    ignore_zeros: bool,
    null: bool,
    remove_files: bool,
    unlink_first: bool,
}

const HELP: &str = "Usage: tar [OPTION...] [FILE]...
GNU 'tar' saves many files together into a single tape or disk archive, and
can restore individual files from the archive.

Examples:
  tar -cf archive.tar foo bar  # Create archive.tar from files foo and bar.
  tar -tvf archive.tar         # List all files in archive.tar verbosely.
  tar -xf archive.tar          # Extract all files from archive.tar.

 Main operation mode:
  -c, --create               create a new archive
  -x, --extract, --get       extract files from an archive
  -t, --list                 list the contents of an archive
  -r, --append               append files to the end of an archive
  -u, --update               only append files newer than copy in archive
  -d, --diff, --compare      find differences between archive and file system

 Common options:
  -f, --file=ARCHIVE         use archive file ARCHIVE ('-' is stdin/stdout)
  -C, --directory=DIR        change to directory DIR
  -v, --verbose              verbosely list files processed
  -z, --gzip  -j, --bzip2  -J, --xz  --lzma  --zstd   compression
  -a, --auto-compress        use archive suffix to determine the compression
  -I, --use-compress-program=PROG  filter through PROG
  -O, --to-stdout            extract files to standard output
  -k, --keep-old-files       don't replace existing files when extracting
      --skip-old-files       don't replace existing files, silently
      --keep-newer-files     don't replace files newer than their archive copy
  -m, --touch                don't extract file modified time
      --strip-components=N   strip N leading components from file names
      --exclude=PATTERN      exclude files, given as a PATTERN
  -X, --exclude-from=FILE    exclude patterns listed in FILE
      --exclude-vcs          exclude version control system directories
  -T, --files-from=FILE      get names to extract or create from FILE
      --null                 -T reads null-terminated names
      --wildcards            use wildcards for member names
      --no-recursion         avoid descending automatically in directories
  -h, --dereference          follow symlinks; archive the files they point to
  -P, --absolute-names       don't strip leading '/'s from file names
      --transform=EXPR       use sed replace EXPR to transform file names
      --format=FORMAT        gnu (default), ustar, pax/posix, v7
      --owner=NAME[:UID]  --group=NAME[:GID]  --numeric-owner
      --mtime=DATE-OR-FILE   set mtime for added files
      --sort=ORDER           directory sorting order: none (default), name
      --remove-files         remove files after adding them to the archive
      --totals               print total bytes after processing the archive
  -i, --ignore-zeros         ignore zeroed blocks in archive (means EOF)
";

/// Returned after "Error is not recoverable": exit 2 without the closing
/// "Exiting with failure status" line.
const FATAL: i32 = 1002;

fn prog_err(ctx: &mut Ctx, m: impl std::fmt::Display) {
    let _ = writeln!(ctx.stderr, "tar: {m}");
}

pub fn tar(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut o = Opts {
        op: None,
        file: None,
        args: Vec::new(),
        verbose: 0,
        comp: None,
        auto_comp: false,
        program: None,
        to_stdout: false,
        old: Old::Overwrite,
        touch: false,
        same_perms: false,
        strip: 0,
        excludes: Vec::new(),
        exclude_vcs: false,
        files_from: Vec::new(),
        exclude_from: Vec::new(),
        wildcards: false,
        recursion: true,
        deref: false,
        format: Format::Gnu,
        owner: None,
        group: None,
        numeric: false,
        mtime: None,
        sort: false,
        transforms: Vec::new(),
        totals: false,
        absolute: false,
        ignore_zeros: false,
        null: false,
        remove_files: false,
        unlink_first: false,
    };
    if let Err(code) = parse_args(args, ctx, &mut o) {
        return code;
    }
    let Some(op) = o.op else {
        prog_err(ctx, "You must specify one of the '-Acdtrux', '--delete' or '--test-label' options");
        let _ = writeln!(ctx.stderr, "Try 'tar --help' or 'tar --usage' for more information.");
        return 2;
    };
    // Names from -T files.
    for f in o.files_from.clone() {
        let data = if f == "-" { cli::read_all(ctx).unwrap_or_default() } else {
            match std::fs::read(cli::resolve(ctx, &f)) {
                Ok(d) => d,
                Err(e) => {
                    prog_err(ctx, format!("{f}: Cannot open: {}", cli::os_msg(&e)));
                    prog_err(ctx, "Error is not recoverable: exiting now");
                    return FATAL;
                }
            }
        };
        let sep = if o.null { '\0' } else { '\n' };
        for n in String::from_utf8_lossy(&data).split(sep) {
            let n = n.trim_end_matches('\r');
            if !n.is_empty() {
                o.args.push(Arg::Name(n.to_string()));
            }
        }
    }
    for f in o.exclude_from.clone() {
        match std::fs::read_to_string(cli::resolve(ctx, &f)) {
            Ok(s) => o.excludes.extend(s.lines().map(|l| l.trim_end_matches('\r').to_string()).filter(|l| !l.is_empty())),
            Err(e) => {
                prog_err(ctx, format!("{f}: Cannot open: {}", cli::os_msg(&e)));
                return 2;
            }
        }
    }
    if o.exclude_vcs {
        for p in [".git", ".svn", ".hg", ".bzr", "CVS", "RCS", "SCCS", "_darcs", ".gitignore", ".gitattributes", ".gitmodules", ".hgignore", ".bzrignore", ".cvsignore"] {
            o.excludes.push(p.to_string());
        }
    }
    let r = match op {
        Op::Create | Op::Append => create(ctx, &o, op),
        Op::Extract | Op::List | Op::Diff => read_archive(ctx, &o, op),
    };
    if r == FATAL {
        return 2;
    }
    if r != 0 && r != 130 && !matches!(o.op, Some(Op::Diff)) {
        prog_err(ctx, "Exiting with failure status due to previous errors");
    }
    r
}

fn parse_args(args: &[String], ctx: &mut Ctx, o: &mut Opts) -> Result<(), i32> {
    let usage = |ctx: &mut Ctx, m: String| {
        prog_err(ctx, m);
        let _ = writeln!(ctx.stderr, "Try 'tar --help' or 'tar --usage' for more information.");
        2
    };
    let set_op = |o: &mut Opts, ctx: &mut Ctx, op: Op| -> Result<(), i32> {
        if o.op.is_some_and(|x| x != op) {
            prog_err(ctx, "You may not specify more than one '-Acdtrux', '--delete' or  '--test-label' option");
            let _ = writeln!(ctx.stderr, "Try 'tar --help' or 'tar --usage' for more information.");
            return Err(2);
        }
        o.op = Some(op);
        Ok(())
    };
    let mut rest: Vec<String> = args[1..].to_vec();
    // Old style: the first word is a bundle of letters without a dash.
    if let Some(first) = rest.first().cloned() {
        if !first.starts_with('-') && !first.is_empty() {
            rest.remove(0);
            let mut expanded = Vec::new();
            let mut pending: Vec<String> = Vec::new();
            for c in first.chars() {
                if "fCTXbIHNKLVg".contains(c) {
                    if rest.is_empty() {
                        prog_err(ctx, format!("Old option '{c}' requires an argument."));
                        let _ = writeln!(ctx.stderr, "Try 'tar --help' or 'tar --usage' for more information.");
                        return Err(2);
                    }
                    expanded.push(format!("-{c}"));
                    expanded.push(rest.remove(0));
                } else {
                    pending.push(format!("-{c}"));
                }
            }
            pending.extend(expanded);
            pending.extend(rest);
            rest = pending;
        }
    }
    let mut i = 0;
    let mut only_names = false;
    while i < rest.len() {
        let a = rest[i].clone();
        i += 1;
        if only_names || a == "-" || !a.starts_with('-') {
            o.args.push(Arg::Name(a));
            continue;
        }
        if a == "--" {
            only_names = true;
            continue;
        }
        if let Some(long) = a.strip_prefix("--") {
            let (name, val) = match long.split_once('=') {
                Some((n, v)) => (n.to_string(), Some(v.to_string())),
                None => (long.to_string(), None),
            };
            let takes = matches!(
                name.as_str(),
                "file" | "directory" | "exclude" | "exclude-from" | "files-from" | "use-compress-program" | "strip-components" | "format" | "owner" | "group" | "mtime" | "sort" | "transform" | "xform" | "blocking-factor" | "record-size" | "newer" | "after-date" | "newer-mtime" | "mode" | "label" | "checkpoint" | "warning" | "level" | "hole-detection" | "quoting-style" | "occurrence" | "suffix" | "backup" | "atime-preserve" | "checkpoint-action" | "pax-option" | "tape-length" | "volno-file" | "rsh-command" | "rmt-command" | "info-script" | "new-volume-script" | "listed-incremental" | "index-file" | "exclude-tag" | "exclude-tag-all" | "exclude-tag-under" | "add-file" | "transform-file"
            ) && !matches!(name.as_str(), "checkpoint" | "backup" | "occurrence" | "atime-preserve");
            let val = if takes && val.is_none() {
                if i < rest.len() {
                    i += 1;
                    Some(rest[i - 1].clone())
                } else {
                    return Err(usage(ctx, format!("option '--{name}' requires an argument")));
                }
            } else {
                val
            };
            let v = val.clone().unwrap_or_default();
            match name.as_str() {
                "create" => set_op(o, ctx, Op::Create)?,
                "extract" | "get" => set_op(o, ctx, Op::Extract)?,
                "list" => set_op(o, ctx, Op::List)?,
                "append" | "update" => set_op(o, ctx, Op::Append)?,
                "diff" | "compare" => set_op(o, ctx, Op::Diff)?,
                "file" => o.file = Some(v),
                "directory" => o.args.push(Arg::Chdir(v)),
                "verbose" => o.verbose += 1,
                "gzip" | "gunzip" | "ungzip" => o.comp = Some(Comp::Gzip),
                "bzip2" => o.comp = Some(Comp::Bzip2),
                "xz" => o.comp = Some(Comp::Xz),
                "lzma" => o.comp = Some(Comp::Lzma),
                "zstd" => o.comp = Some(Comp::Zstd),
                "no-auto-compress" => o.auto_comp = false,
                "auto-compress" => o.auto_comp = true,
                "use-compress-program" => o.program = Some(v),
                "to-stdout" => o.to_stdout = true,
                "keep-old-files" => o.old = Old::Keep,
                "skip-old-files" => o.old = Old::Skip,
                "keep-newer-files" => o.old = Old::KeepNewer,
                "overwrite" | "overwrite-dir" | "recursive-unlink" => o.old = Old::Overwrite,
                "unlink-first" => o.unlink_first = true,
                "touch" => o.touch = true,
                "same-permissions" | "preserve-permissions" | "preserve" => o.same_perms = true,
                "no-same-permissions" => o.same_perms = false,
                "strip-components" => match v.parse() {
                    Ok(n) => o.strip = n,
                    Err(_) => return Err(usage(ctx, format!("{v}: Invalid number of elements"))),
                },
                "exclude" => o.excludes.push(v),
                "exclude-from" => o.exclude_from.push(v),
                "exclude-vcs" | "exclude-vcs-ignores" => o.exclude_vcs = true,
                "files-from" => o.files_from.push(v),
                "null" => o.null = true,
                "wildcards" => o.wildcards = true,
                "no-wildcards" => o.wildcards = false,
                "no-recursion" => o.recursion = false,
                "recursion" => o.recursion = true,
                "dereference" => o.deref = true,
                "absolute-names" => o.absolute = true,
                "format" => {
                    o.format = match v.as_str() {
                        "gnu" | "oldgnu" => Format::Gnu,
                        "ustar" => Format::Ustar,
                        "pax" | "posix" => Format::Pax,
                        "v7" => Format::V7,
                        _ => return Err(usage(ctx, format!("Invalid archive format '{v}'"))),
                    }
                }
                "owner" | "group" => {
                    let (n, id) = match v.split_once(':') {
                        Some((n, id)) => (n.to_string(), id.parse().unwrap_or(0)),
                        None => match v.parse::<u64>() {
                            Ok(id) => (v.clone(), id),
                            Err(_) => (v.clone(), if v == "root" { 0 } else { 1000 }),
                        },
                    };
                    let n = n.trim_start_matches('+').to_string();
                    if name == "owner" {
                        o.owner = Some((n, id));
                    } else {
                        o.group = Some((n, id));
                    }
                }
                "numeric-owner" => o.numeric = true,
                "mtime" => match parse_mtime(ctx, &v) {
                    Some(t) => o.mtime = Some(t),
                    None => return Err(usage(ctx, format!("Substituting -9223372036854775807 for unknown date format '{v}'"))),
                },
                "sort" => o.sort = v == "name" || v == "inode",
                "transform" | "xform" => match parse_transform(&v) {
                    Ok(t) => o.transforms.extend(t),
                    Err(e) => return Err(usage(ctx, e)),
                },
                "totals" => o.totals = true,
                "ignore-zeros" => o.ignore_zeros = true,
                "remove-files" => o.remove_files = true,
                "help" => {
                    let _ = ctx.stdout.write_all(HELP.as_bytes());
                    return Err(0);
                }
                "usage" => {
                    let _ = writeln!(ctx.stdout, "Usage: tar [-cxtru] [-f ARCHIVE] [OPTION...] [FILE]...");
                    return Err(0);
                }
                "version" => {
                    let _ = writeln!(ctx.stdout, "tar (GNU tar) 1.35 (qpsh)");
                    return Err(0);
                }
                // Accepted and ignored (no effect on Windows or here).
                "same-owner" | "no-same-owner" | "same-order" | "preserve-order" | "one-file-system" | "sparse" | "acls" | "no-acls" | "xattrs" | "no-xattrs" | "selinux" | "no-selinux" | "check-links" | "no-check-device" | "check-device" | "delay-directory-restore" | "no-delay-directory-restore" | "ignore-failed-read" | "ignore-command-error" | "block-number" | "show-defaults" | "show-omitted-dirs" | "show-transformed-names" | "show-stored-names" | "utc" | "full-time" | "interactive" | "confirmation" | "seek" | "no-seek" | "verify" | "force-local" | "no-null" | "anchored" | "no-anchored" | "ignore-case" | "no-ignore-case" | "wildcards-match-slash" | "no-wildcards-match-slash" | "unquote" | "no-unquote" | "clamp-mtime" | "warning" | "blocking-factor" | "record-size" | "checkpoint" | "checkpoint-action" | "mode" | "label" | "atime-preserve" | "level" | "hole-detection" | "quoting-style" | "occurrence" | "suffix" | "backup" | "pax-option" | "newer" | "after-date" | "newer-mtime" | "exclude-caches" | "exclude-caches-all" | "exclude-caches-under" | "exclude-backups" | "exclude-tag" | "exclude-tag-all" | "exclude-tag-under" | "no-overwrite-dir" | "keep-directory-symlink" | "restrict" | "posix" | "old-archive" | "portability" | "read-full-records" | "lzip" | "lzop" | "compress" | "uncompress" => {
                    if matches!(name.as_str(), "lzip" | "lzop" | "compress" | "uncompress") {
                        return Err(usage(ctx, format!("--{name}: this compression is not supported (use -I PROGRAM)")));
                    }
                    if name == "posix" {
                        o.format = Format::Pax;
                    }
                }
                _ => return Err(usage(ctx, format!("unrecognized option '--{name}'"))),
            }
            continue;
        }
        let chars: Vec<char> = a[1..].chars().collect();
        let mut k = 0;
        while k < chars.len() {
            let c = chars[k];
            k += 1;
            let mut arg = |ctx: &mut Ctx| -> Result<String, i32> {
                let r: String = chars[k..].iter().collect();
                if !r.is_empty() {
                    k = chars.len();
                    return Ok(r);
                }
                if i < rest.len() {
                    i += 1;
                    return Ok(rest[i - 1].clone());
                }
                Err(usage(ctx, format!("option requires an argument -- '{c}'")))
            };
            match c {
                'c' => set_op(o, ctx, Op::Create)?,
                'x' => set_op(o, ctx, Op::Extract)?,
                't' => set_op(o, ctx, Op::List)?,
                'r' | 'u' => set_op(o, ctx, Op::Append)?,
                'd' => set_op(o, ctx, Op::Diff)?,
                'f' => o.file = Some(arg(ctx)?),
                'C' => {
                    let d = arg(ctx)?;
                    o.args.push(Arg::Chdir(d));
                }
                'T' => {
                    let f = arg(ctx)?;
                    o.files_from.push(f);
                }
                'X' => {
                    let f = arg(ctx)?;
                    o.exclude_from.push(f);
                }
                'I' => o.program = Some(arg(ctx)?),
                'b' | 'H' | 'N' | 'K' | 'L' | 'V' | 'g' | 'G' => {
                    let v = arg(ctx)?;
                    if c == 'H' {
                        o.format = match v.as_str() {
                            "ustar" => Format::Ustar,
                            "pax" | "posix" => Format::Pax,
                            "v7" => Format::V7,
                            _ => Format::Gnu,
                        };
                    }
                }
                'v' => o.verbose += 1,
                'z' => o.comp = Some(Comp::Gzip),
                'j' => o.comp = Some(Comp::Bzip2),
                'J' => o.comp = Some(Comp::Xz),
                'a' => o.auto_comp = true,
                'O' => o.to_stdout = true,
                'k' => o.old = Old::Keep,
                'm' => o.touch = true,
                'h' => o.deref = true,
                'P' => o.absolute = true,
                'i' => o.ignore_zeros = true,
                'p' => o.same_perms = true,
                'o' | 's' | 'S' | 'U' | 'W' | 'w' | 'R' | 'B' | 'M' | 'l' => {}
                '?' => {
                    let _ = ctx.stdout.write_all(HELP.as_bytes());
                    return Err(0);
                }
                _ => return Err(usage(ctx, format!("invalid option -- '{c}'"))),
            }
        }
    }
    Ok(())
}

fn parse_mtime(ctx: &Ctx, v: &str) -> Option<i64> {
    if let Some(n) = v.strip_prefix('@') {
        return n.split('.').next()?.parse().ok();
    }
    // A file's mtime.
    let p = cli::resolve(ctx, v);
    if v.contains('/') || v.contains('.') || p.exists() {
        if let Ok(m) = std::fs::metadata(&p) {
            if let Ok(t) = m.modified() {
                return Some(t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0));
            }
        }
    }
    // YYYY-MM-DD[ HH:MM[:SS]] (UTC unless TZ says otherwise).
    let (date, time) = v.trim().split_once([' ', 'T']).unwrap_or((v.trim(), "00:00:00"));
    let d: Vec<i64> = date.split('-').filter_map(|x| x.parse().ok()).collect();
    let t: Vec<i64> = time.trim_end_matches('Z').split(':').filter_map(|x| x.parse().ok()).collect();
    if d.len() != 3 {
        return None;
    }
    let zone = qutils::time::zone_from_env(ctx.env);
    Some(qutils::time::local_to_epoch(d[0], d[1], d[2], *t.first().unwrap_or(&0), *t.get(1).unwrap_or(&0), *t.get(2).unwrap_or(&0), &zone))
}

/// `s/REGEX/REPL/FLAGS` expressions separated by ';'.
fn parse_transform(v: &str) -> Result<Vec<(qregex::Regex, String, bool)>, String> {
    let mut out = Vec::new();
    let mut s = v;
    while !s.is_empty() {
        let mut ch = s.chars();
        if ch.next() != Some('s') {
            return Err(format!("Invalid transform expression: {v}"));
        }
        let Some(d) = ch.next() else { return Err(format!("Invalid transform expression: {v}")) };
        let body = &s[1 + d.len_utf8()..];
        let mut parts = Vec::new();
        let mut cur = String::new();
        let mut it = body.char_indices();
        let mut end = body.len();
        while let Some((idx, c)) = it.next() {
            if c == '\\' {
                if let Some((_, n)) = it.next() {
                    if n == d {
                        cur.push(n);
                    } else {
                        cur.push('\\');
                        cur.push(n);
                    }
                }
                continue;
            }
            if c == d {
                parts.push(std::mem::take(&mut cur));
                if parts.len() == 2 {
                    end = idx + c.len_utf8();
                    break;
                }
                continue;
            }
            cur.push(c);
        }
        if parts.len() != 2 {
            return Err(format!("Invalid transform expression: {v}"));
        }
        let rest = &body[end..];
        let flags_end = rest.find(';').unwrap_or(rest.len());
        let flags = &rest[..flags_end];
        let global = flags.contains('g');
        let icase = flags.contains('i');
        let syn = if flags.contains('x') { qregex::Syntax::Extended } else { qregex::Syntax::Basic };
        let re = qregex::Regex::with_flags(&parts[0], syn, qregex::Flags { icase, ..Default::default() }).map_err(|e| format!("Invalid transform expression: {e}"))?;
        out.push((re, parts[1].clone(), global));
        s = if flags_end < rest.len() { &rest[flags_end + 1..] } else { "" };
    }
    Ok(out)
}

fn apply_transforms(name: &str, ts: &[(qregex::Regex, String, bool)]) -> String {
    let mut s = name.to_string();
    for (re, rep, global) in ts {
        let b = s.clone().into_bytes();
        let mut out = Vec::new();
        let mut pos = 0;
        while pos <= b.len() {
            let Some(caps) = re.captures_at(&b, pos) else { break };
            let Some((ms, me)) = caps[0] else { break };
            out.extend_from_slice(&b[pos..ms]);
            let rb = rep.as_bytes();
            let mut k = 0;
            while k < rb.len() {
                if rb[k] == b'\\' && k + 1 < rb.len() {
                    let n = rb[k + 1];
                    if n.is_ascii_digit() {
                        if let Some(Some((a, e))) = caps.get((n - b'0') as usize) {
                            out.extend_from_slice(&b[*a..*e]);
                        }
                    } else {
                        out.push(n);
                    }
                    k += 2;
                } else if rb[k] == b'&' {
                    out.extend_from_slice(&b[ms..me]);
                    k += 1;
                } else {
                    out.push(rb[k]);
                    k += 1;
                }
            }
            pos = if me > ms { me } else { me + 1 };
            if me == ms && ms < b.len() {
                out.push(b[ms]);
            }
            if !global {
                break;
            }
        }
        if pos < b.len() {
            out.extend_from_slice(&b[pos..]);
        }
        s = String::from_utf8_lossy(&out).into_owned();
    }
    s
}

// ------------------------------------------------------------ compression

fn comp_from_suffix(name: &str) -> Comp {
    let l = name.to_ascii_lowercase();
    let ends = |s: &[&str]| s.iter().any(|x| l.ends_with(x));
    if ends(&[".gz", ".tgz", ".taz"]) {
        Comp::Gzip
    } else if ends(&[".bz2", ".tbz", ".tbz2", ".tz2"]) {
        Comp::Bzip2
    } else if ends(&[".xz", ".txz"]) {
        Comp::Xz
    } else if ends(&[".lzma", ".tlz"]) {
        Comp::Lzma
    } else if ends(&[".zst", ".tzst"]) {
        Comp::Zstd
    } else {
        Comp::None
    }
}

/// Compress a finished archive.
pub fn compress(data: &[u8], c: Comp) -> Result<Vec<u8>, String> {
    let threads = cli::cores();
    Ok(match c {
        Comp::None => data.to_vec(),
        Comp::Gzip => qcore::gzip::compress(data, 6, None, 0, threads),
        Comp::Xz => {
            let o = crate::xz::EncodeOptions { lzma: crate::xz::LzmaOptions::preset(6, false), check: crate::xz::CHECK_CRC64, threads, block_size: None, filters: Vec::new() };
            crate::xz::encode(data, &o)
        }
        Comp::Lzma => crate::xz::encode_alone(data, &crate::xz::LzmaOptions::preset(6, false)),
        Comp::Bzip2 => crate::bzip2::compress(data, 9),
        Comp::Zstd => crate::zstd::compress(data, 3),
    })
}

/// Detect and undo any compression (as GNU tar does on read).
pub fn decompress_auto(data: Vec<u8>) -> Result<(Vec<u8>, Comp), String> {
    if data.starts_with(&[0x1f, 0x8b]) {
        return qcore::gzip::decompress_all(&data).map(|r| (r.0, Comp::Gzip)).map_err(|e| format!("gzip: {e}"));
    }
    if data.starts_with(b"BZh") {
        return crate::bzip2::decompress(&data).map(|d| (d, Comp::Bzip2));
    }
    if crate::xz::is_xz(&data) {
        return crate::xz::decode(&data, true).map(|r| (r.0, Comp::Xz)).map_err(|e| format!("xz: {e}"));
    }
    if data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return crate::zstd::decompress(&data).map(|d| (d, Comp::Zstd));
    }
    if data.starts_with(&[0x1f, 0x9d]) {
        return Err("compress (.Z) archives are not supported".into());
    }
    // A tar header has its checksum field; .lzma has no magic, so test it last.
    if data.len() >= 512 && tar::read(&data[..512]).is_ok() {
        return Ok((data, Comp::None));
    }
    if crate::xz::is_lzma_alone(&data) {
        if let Ok(d) = crate::xz::decode_alone(&data) {
            return Ok((d, Comp::Lzma));
        }
    }
    Ok((data, Comp::None))
}

// ------------------------------------------------------------ names

fn excluded(o: &Opts, name: &str) -> bool {
    let n = name.trim_end_matches('/');
    let fl = qcore::FnmatchFlags::default();
    o.excludes.iter().any(|p| {
        let p = p.trim_end_matches('/');
        if qcore::fnmatch(p, n, fl) {
            return true;
        }
        // A pattern also matches any trailing run of components.
        let mut rest = n;
        while let Some(i) = rest.find('/') {
            rest = &rest[i + 1..];
            if qcore::fnmatch(p, rest, fl) {
                return true;
            }
        }
        false
    })
}

/// Strip what makes a name absolute or unsafe; returns the name and the
/// removed prefix (for the warning).
fn safe_name(name: &str, absolute: bool) -> (String, Option<String>) {
    if absolute {
        return (name.to_string(), None);
    }
    let mut s = name;
    let mut removed = String::new();
    let b = s.as_bytes();
    // A drive (C:/, C:\\, a bare C:); a:b is a name with a colon.
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/' || b[2] == b'\\') {
        removed.push_str(&s[..2]);
        s = &s[2..];
    }
    let t = s.trim_start_matches(['/', '\\']);
    removed.push_str(&s[..s.len() - t.len()]);
    let removed = if removed.is_empty() { None } else { Some(removed) };
    (t.to_string(), removed)
}

fn has_dotdot(name: &str) -> bool {
    name.split(['/', '\\']).any(|c| c == "..")
}

fn mode_string(kind: Kind, mode: u32) -> String {
    let t = match kind {
        Kind::Dir => 'd',
        Kind::Symlink => 'l',
        Kind::Hardlink => 'h',
        Kind::CharDev => 'c',
        Kind::BlockDev => 'b',
        Kind::Fifo => 'p',
        _ => '-',
    };
    let mut s = String::from(t);
    for (i, ch) in "rwxrwxrwx".chars().enumerate() {
        let bit = 1 << (8 - i);
        s.push(if mode & bit != 0 { ch } else { '-' });
    }
    let b: Vec<char> = s.chars().collect();
    let mut b = b;
    if mode & 0o4000 != 0 {
        b[3] = if b[3] == 'x' { 's' } else { 'S' };
    }
    if mode & 0o2000 != 0 {
        b[6] = if b[6] == 'x' { 's' } else { 'S' };
    }
    if mode & 0o1000 != 0 {
        b[9] = if b[9] == 'x' { 't' } else { 'T' };
    }
    b.into_iter().collect()
}

struct Lister {
    ugswidth: usize,
}

impl Lister {
    fn line(&mut self, ctx: &Ctx, e: &Entry, name: &str, numeric: bool) -> String {
        let user = if e.uname.is_empty() || numeric { e.uid.to_string() } else { e.uname.clone() };
        let group = if e.gname.is_empty() || numeric { e.gid.to_string() } else { e.gname.clone() };
        let size = match e.kind {
            Kind::CharDev | Kind::BlockDev => format!("{},{}", e.devmajor, e.devminor),
            _ => e.size.to_string(),
        };
        let pad = user.len() + 1 + group.len() + 1 + size.len();
        if pad > self.ugswidth {
            self.ugswidth = pad;
        }
        let zone = qutils::time::zone_from_env(ctx.env);
        let tm = qutils::time::to_tm(e.mtime, 0, &zone);
        let ts = qutils::time::strftime("%Y-%m-%d %H:%M", &tm);
        let mut s = format!("{} {}/{} {:>w$} {} {}", mode_string(e.kind, e.mode), user, group, size, ts, name, w = self.ugswidth - pad + size.len());
        match e.kind {
            Kind::Symlink => s.push_str(&format!(" -> {}", e.link)),
            Kind::Hardlink => s.push_str(&format!(" link to {}", e.link)),
            _ => {}
        }
        s
    }
}

// ------------------------------------------------------------ reading

fn read_input(ctx: &mut Ctx, o: &Opts) -> Result<Vec<u8>, i32> {
    match o.file.as_deref() {
        None | Some("-") => {
            if ctx.stdin_tty {
                prog_err(ctx, "Refusing to read archive contents from terminal (missing -f option?)");
                prog_err(ctx, "Error is not recoverable: exiting now");
                return Err(FATAL);
            }
            cli::read_all(ctx).map_err(|e| {
                prog_err(ctx, format!("-: Read error: {}", cli::os_msg(&e)));
                2
            })
        }
        Some(f) => std::fs::read(cli::resolve(ctx, f)).map_err(|e| {
            prog_err(ctx, format!("{f}: Cannot open: {}", cli::os_msg(&e)));
            prog_err(ctx, "Error is not recoverable: exiting now");
            FATAL
        }),
    }
}

fn run_program(ctx: &mut Ctx, prog: &str, input: &[u8], decompress: bool) -> Result<Vec<u8>, String> {
    let dir = std::env::temp_dir();
    let id = format!("{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    let inp = dir.join(format!("qpsh-tar-{id}.in"));
    let outp = dir.join(format!("qpsh-tar-{id}.out"));
    std::fs::write(&inp, input).map_err(|e| e.to_string())?;
    let q = |p: &Path| format!("'{}'", qcore::display_path(p).replace('\'', "'\\''"));
    let cmd = format!("{prog}{} < {} > {}", if decompress { " -d" } else { "" }, q(&inp), q(&outp));
    let st = ctx.host.system(&cmd);
    let r = std::fs::read(&outp);
    let _ = std::fs::remove_file(&inp);
    let _ = std::fs::remove_file(&outp);
    if st != 0 {
        return Err(format!("Child returned status {st}"));
    }
    r.map_err(|e| e.to_string())
}

/// Does `member` match one of the requested names?
fn wanted(o: &Opts, names: &[String], member: &str, hit: &mut [bool]) -> bool {
    if names.is_empty() {
        return true;
    }
    let m = member.trim_end_matches('/');
    let mut any = false;
    for (k, n) in names.iter().enumerate() {
        let n = n.trim_end_matches('/');
        let ok = if o.wildcards && qcore::has_glob_meta(n) {
            qcore::fnmatch(n, m, qcore::FnmatchFlags::default()) || m.starts_with(&format!("{n}/"))
        } else {
            m == n || (o.recursion && m.starts_with(n) && m.as_bytes().get(n.len()) == Some(&b'/'))
        };
        if ok {
            hit[k] = true;
            any = true;
        }
    }
    any
}

struct FileJob {
    path: PathBuf,
    range: std::ops::Range<usize>,
    mode: u32,
    mtime: i64,
}

fn read_archive(ctx: &mut Ctx, o: &Opts, op: Op) -> i32 {
    let raw = match read_input(ctx, o) {
        Ok(d) => d,
        Err(c) => return c,
    };
    let data = if let Some(p) = &o.program {
        match run_program(ctx, p, &raw, true) {
            Ok(d) => d,
            Err(e) => {
                prog_err(ctx, e);
                return 2;
            }
        }
    } else {
        match decompress_auto(raw) {
            Ok((d, _)) => d,
            Err(e) => {
                prog_err(ctx, e);
                prog_err(ctx, "Error is not recoverable: exiting now");
                return FATAL;
            }
        }
    };
    let entries = match tar::read(&data) {
        Ok(e) => e,
        Err(tar::ReadError::NotTar) => {
            prog_err(ctx, "This does not look like a tar archive");
            return 2;
        }
        Err(tar::ReadError::Corrupt(_)) => {
            prog_err(ctx, "Skipping to next header");
            return 2;
        }
        Err(tar::ReadError::Truncated) => {
            prog_err(ctx, "Unexpected EOF in archive");
            prog_err(ctx, "Error is not recoverable: exiting now");
            return FATAL;
        }
    };
    let mut status = 0;
    // The names asked for, and where to extract.
    let mut names: Vec<String> = Vec::new();
    let mut base = ctx.cwd.to_path_buf();
    for a in &o.args {
        match a {
            Arg::Name(n) => names.push(n.clone()),
            Arg::Chdir(d) => base = qcore::resolve(&base, d),
        }
    }
    if op == Op::Extract && !o.to_stdout && !base.is_dir() {
        let shown = o.args.iter().rev().find_map(|a| if let Arg::Chdir(d) = a { Some(d.clone()) } else { None }).unwrap_or_default();
        prog_err(ctx, format!("{shown}: Cannot open: No such file or directory"));
        prog_err(ctx, "Error is not recoverable: exiting now");
        return FATAL;
    }
    let mut hit = vec![false; names.len()];
    let mut lister = Lister { ugswidth: 19 };
    let mut warned_prefix: Vec<String> = Vec::new();
    let mut out = String::new();
    let mut jobs: Vec<FileJob> = Vec::new();
    // Path -> index into jobs (a later entry for the same path wins).
    let mut job_index: std::collections::HashMap<PathBuf, usize> = std::collections::HashMap::new();
    // Directories known to exist.
    let mut made: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    let mut dirs: Vec<(PathBuf, i64, u32)> = Vec::new();
    let mut links: Vec<(PathBuf, String, Kind, Option<PathBuf>)> = Vec::new();
    let mut total: u64 = 0;
    let verbose_to = |ctx: &mut Ctx, s: &str| {
        // With the archive on stdout (-O), verbose output goes to stderr.
        if o.to_stdout {
            let _ = writeln!(ctx.stderr, "{s}");
        } else {
            let _ = writeln!(ctx.stdout, "{s}");
        }
    };
    for e in &entries {
        if !wanted(o, &names, &e.path, &mut hit) || excluded(o, &e.path) {
            continue;
        }
        total += e.size;
        // Name on disk: strip components, transform, make safe.
        let mut name = e.path.clone();
        if o.strip > 0 {
            let comps: Vec<&str> = name.split('/').filter(|c| !c.is_empty()).collect();
            if comps.len() <= o.strip {
                continue;
            }
            name = comps[o.strip..].join("/");
            if e.path.ends_with('/') {
                name.push('/');
            }
        }
        if !o.transforms.is_empty() {
            name = apply_transforms(&name, &o.transforms);
        }
        match op {
            Op::List => {
                if o.verbose > 0 {
                    out.push_str(&lister.line(ctx, e, &name, o.numeric));
                } else {
                    out.push_str(&name);
                }
                out.push('\n');
                if out.len() > 1 << 16 {
                    let _ = ctx.stdout.write_all(out.as_bytes());
                    out.clear();
                }
                continue;
            }
            Op::Diff => {
                let p = qcore::join_name(&base, &name);
                if e.kind == Kind::File {
                    match std::fs::read(&p) {
                        Ok(d) if d == data[e.data.clone()] => {}
                        Ok(_) => {
                            let _ = writeln!(ctx.stdout, "{name}: Contents differ");
                            status = status.max(1);
                        }
                        Err(err) => {
                            let _ = writeln!(ctx.stdout, "{name}: Warning: Cannot stat: {}", cli::os_msg(&err));
                            status = status.max(1);
                        }
                    }
                }
                continue;
            }
            _ => {}
        }
        // Extract.
        let (safe, removed) = safe_name(&name, o.absolute);
        if let Some(r) = removed {
            if !warned_prefix.contains(&r) {
                prog_err(ctx, format!("Removing leading `{r}' from member names"));
                warned_prefix.push(r);
            }
        }
        if !o.absolute && has_dotdot(&safe) {
            prog_err(ctx, format!("{safe}: Member name contains '..'"));
            status = 2;
            continue;
        }
        if safe.is_empty() || safe == "." || safe == "./" {
            continue;
        }
        if o.verbose > 0 {
            let s = if o.verbose > 1 { lister.line(ctx, e, &name, o.numeric) } else { name.clone() };
            verbose_to(ctx, &s);
        }
        if o.to_stdout {
            if e.kind == Kind::File {
                if let Err(err) = ctx.stdout.write_all(&data[e.data.clone()]) {
                    prog_err(ctx, format!("-: Cannot write: {}", cli::os_msg(&err)));
                    return 2;
                }
            }
            continue;
        }
        let path = qcore::join_name(&base, safe.trim_end_matches('/'));
        match e.kind {
            Kind::Dir => {
                if made.contains(&path) {
                    dirs.push((path, e.mtime, e.mode));
                    continue;
                }
                if let Err(err) = std::fs::create_dir_all(&path) {
                    prog_err(ctx, format!("{safe}: Cannot mkdir: {}", cli::os_msg(&err)));
                    status = 2;
                    continue;
                }
                made.insert(path.clone());
                dirs.push((path, e.mtime, e.mode));
            }
            Kind::File | Kind::Other(_) => {
                if let Some(parent) = path.parent() {
                    if !made.contains(parent) {
                        let _ = std::fs::create_dir_all(parent);
                        made.insert(parent.to_path_buf());
                    }
                }
                // Only the keep/skip modes need to know what is there.
                if o.old != Old::Overwrite && path.symlink_metadata().is_ok() {
                    match o.old {
                        Old::Keep => {
                            prog_err(ctx, format!("{}: Cannot open: File exists", safe.trim_end_matches('/')));
                            status = 2;
                            continue;
                        }
                        Old::Skip => continue,
                        Old::KeepNewer => {
                            let newer = std::fs::metadata(&path).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).is_some_and(|d| d.as_secs() as i64 >= e.mtime);
                            if newer {
                                prog_err(ctx, format!("Current '{safe}' is newer or same age"));
                                continue;
                            }
                        }
                        Old::Overwrite => {}
                    }
                }
                let job = FileJob { path: path.clone(), range: e.data.clone(), mode: e.mode, mtime: e.mtime };
                match job_index.get(&path) {
                    Some(&k) => jobs[k] = job,
                    None => {
                        job_index.insert(path, jobs.len());
                        jobs.push(job);
                    }
                }
            }
            Kind::Symlink | Kind::Hardlink => {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if path.symlink_metadata().is_ok() && o.old == Old::Keep {
                    prog_err(ctx, format!("{safe}: Cannot open: File exists"));
                    status = 2;
                    continue;
                }
                let target = if e.kind == Kind::Hardlink {
                    let mut t = e.link.clone();
                    if o.strip > 0 {
                        let comps: Vec<&str> = t.split('/').filter(|c| !c.is_empty()).collect();
                        t = comps.get(o.strip..).map(|c| c.join("/")).unwrap_or_default();
                    }
                    if !o.transforms.is_empty() {
                        t = apply_transforms(&t, &o.transforms);
                    }
                    Some(qcore::join_name(&base, &safe_name(&t, o.absolute).0))
                } else {
                    None
                };
                links.push((path, e.link.clone(), e.kind, target));
            }
            Kind::CharDev | Kind::BlockDev | Kind::Fifo => {
                prog_err(ctx, format!("{safe}: Cannot create special file on Windows"));
            }
        }
    }
    if op == Op::List && !out.is_empty() {
        let _ = ctx.stdout.write_all(out.as_bytes());
    }
    // Write the files on several threads: creating and closing them
    // dominates on Windows (a virus scanner looks at each), and that still
    // gets faster up to 32 threads.
    if !jobs.is_empty() {
        let threads = cli::cores().min(jobs.len()).clamp(1, 32);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let errors: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let touch = o.touch;
        let unlink = o.unlink_first || o.old == Old::Overwrite;
        // Without -p, as GNU tar for ordinary users: the umask (022), and no
        // setuid/setgid/sticky bits.
        let umask = if o.same_perms { 0o7777 } else { 0o755 };
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| loop {
                    let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if k >= jobs.len() || qcore::interrupted() {
                        break;
                    }
                    let j = &jobs[k];
                    if let Err(e) = write_file(&j.path, &data[j.range.clone()], j.mode & umask, if touch { None } else { Some(j.mtime) }, unlink) {
                        errors.lock().unwrap().push(format!("{}: Cannot open: {}", qcore::display_path(&j.path), cli::os_msg(&e)));
                    }
                });
            }
        });
        for e in errors.into_inner().unwrap() {
            prog_err(ctx, e);
            status = 2;
        }
    }
    // Links once their targets exist.
    for (path, link, kind, target) in &links {
        let _ = remove_existing(path);
        let r = match kind {
            Kind::Hardlink => {
                let t = target.as_ref().unwrap();
                std::fs::hard_link(t, path).or_else(|_| std::fs::copy(t, path).map(|_| ()))
            }
            _ => make_symlink(path, link),
        };
        if let Err(e) = r {
            let shown = qcore::display_path(path);
            if *kind == Kind::Hardlink {
                prog_err(ctx, format!("{shown}: Cannot hard link to '{link}': {}", cli::os_msg(&e)));
            } else {
                prog_err(ctx, format!("{shown}: Cannot create symlink to '{link}': {}", cli::os_msg(&e)));
            }
            status = 2;
        }
    }
    // Directory modes other than the derived 755 are stored (see write_file).
    let umask = if o.same_perms { 0o7777 } else { 0o755 };
    for (p, _, m) in &dirs {
        let m = m & umask & 0o7777;
        if m != 0o755 {
            let _ = qcore::lxmeta::set_mode(p, Some(0o040000 | m));
        }
    }
    // Directory times last (deepest first), so contents don't touch them.
    if !o.touch {
        for (p, t, _) in dirs.iter().rev() {
            set_mtime_dir(p, *t);
        }
    }
    for (k, n) in names.iter().enumerate() {
        if !hit[k] {
            prog_err(ctx, format!("{n}: Not found in archive"));
            status = 2;
        }
    }
    if o.totals {
        let _ = writeln!(ctx.stderr, "Total bytes read: {} ({})", data.len(), human_total(data.len() as u64));
    }
    let _ = total;
    status
}

fn human_total(n: u64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut d = n as f64;
    let mut u = 0;
    while d >= 1024.0 && u < units.len() - 1 {
        d /= 1024.0;
        u += 1;
    }
    format!("{d:.1}{}", units[u])
}

fn remove_existing(p: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => Ok(()),
        Ok(m) => {
            if m.permissions().readonly() {
                let mut perm = m.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perm.set_readonly(false);
                let _ = std::fs::set_permissions(p, perm);
            }
            std::fs::remove_file(p).or_else(|_| std::fs::remove_dir(p))
        }
        Err(_) => Ok(()),
    }
}

fn write_file(p: &Path, data: &[u8], mode: u32, mtime: Option<i64>, unlink: bool) -> std::io::Result<()> {
    // A new file in one call; if something is in the way, remove it first
    // (never write through an existing symlink).
    let open = || std::fs::OpenOptions::new().write(true).create_new(true).open(p);
    let mut f = match open() {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if unlink {
                remove_existing(p)?;
                open()?
            } else {
                std::fs::File::create(p)?
            }
        }
        Err(e) => return Err(e),
    };
    f.write_all(data)?;
    // The archive's mode is stored (WSL's $LXMOD, as chmod does) only when
    // qpsh would derive another one, decided from the name and data in hand:
    // a source tarball's 644 files and 755 `#!` scripts get no EAs.
    let m = mode & 0o7777;
    let (w, x) = (m & 0o200 != 0, m & 0o100 != 0);
    let base = match (w, x) {
        (true, false) => 0o644,
        (true, true) => 0o755,
        (false, false) => 0o444,
        (false, true) => 0o555,
    };
    let x_ext = qutils::meta::is_exec_ext(&p.to_string_lossy());
    let x_derived = x_ext || data.starts_with(b"#!");
    if !(m == base && x_ext == x && x_derived == x) {
        let _ = qcore::lxmeta::set_mode(p, Some(0o100000 | m));
    }
    if let Some(t) = mtime {
        let st = std::time::UNIX_EPOCH + std::time::Duration::from_secs(t.max(0) as u64);
        let _ = f.set_times(std::fs::FileTimes::new().set_modified(st).set_accessed(st));
    }
    drop(f);
    if mode & 0o222 == 0 {
        if let Ok(m) = std::fs::metadata(p) {
            let mut perm = m.permissions();
            perm.set_readonly(true);
            let _ = std::fs::set_permissions(p, perm);
        }
    }
    Ok(())
}

fn set_mtime_dir(p: &Path, t: i64) {
    let st = std::time::UNIX_EPOCH + std::time::Duration::from_secs(t.max(0) as u64);
    // Directories need FILE_FLAG_BACKUP_SEMANTICS to be opened.
    use std::os::windows::fs::OpenOptionsExt;
    if let Ok(f) = std::fs::OpenOptions::new().write(true).custom_flags(0x0200_0000).open(p) {
        let _ = f.set_times(std::fs::FileTimes::new().set_modified(st).set_accessed(st));
    }
}

/// A symlink (file or directory kind by its target); where Windows does
/// not allow symlinks, a copy of the target.
fn make_symlink(path: &Path, link: &str) -> std::io::Result<()> {
    let target_rel = link.replace('/', "\\");
    let resolved = path.parent().map(|d| d.join(&target_rel)).unwrap_or_else(|| PathBuf::from(&target_rel));
    let is_dir = resolved.is_dir();
    let r = if is_dir { std::os::windows::fs::symlink_dir(&target_rel, path) } else { std::os::windows::fs::symlink_file(&target_rel, path) };
    match r {
        Ok(()) => Ok(()),
        Err(e) => {
            if resolved.is_file() {
                std::fs::copy(&resolved, path).map(|_| ())
            } else if is_dir {
                copy_dir(&resolved, path)
            } else {
                Err(e)
            }
        }
    }
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let t = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &t)?;
        } else {
            std::fs::copy(e.path(), &t)?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------ creating

struct Builder<'a> {
    o: &'a Opts,
    out: Vec<u8>,
    status: i32,
    warned: Vec<String>,
    lister: Lister,
    user: String,
    removed: Vec<PathBuf>,
    to_stdout: bool,
}

fn unix_time(t: std::io::Result<std::time::SystemTime>) -> i64 {
    t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn guess_mode(p: &Path, m: &std::fs::Metadata) -> u32 {
    // A mode chmod stored (WSL's $LXMOD) wins.
    if let Some(sm) = qcore::lxmeta::get_mode(p) {
        let mut mode = sm & 0o7777;
        if !m.is_dir() && m.permissions().readonly() {
            mode &= !0o222;
        }
        return mode;
    }
    if m.is_dir() {
        return 0o755;
    }
    let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let mut mode = if matches!(ext.as_str(), "exe" | "bat" | "cmd" | "com" | "sh" | "dll") { 0o755 } else { 0o644 };
    if mode == 0o644 {
        // Scripts with a #! line are executable.
        if let Ok(mut f) = std::fs::File::open(p) {
            let mut b = [0u8; 2];
            if std::io::Read::read(&mut f, &mut b).unwrap_or(0) == 2 && &b == b"#!" {
                mode = 0o755;
            }
        }
    }
    if m.permissions().readonly() {
        mode &= !0o222;
    }
    mode
}

impl Builder<'_> {
    fn add(&mut self, ctx: &mut Ctx, base: &Path, name: &str) {
        let p = qcore::resolve(base, name);
        let meta = if self.o.deref { std::fs::metadata(&p) } else { std::fs::symlink_metadata(&p) };
        let meta = match meta {
            Ok(m) => m,
            Err(e) => {
                prog_err(ctx, format!("{name}: Cannot stat: {}", cli::os_msg(&e)));
                self.status = 2;
                return;
            }
        };
        let (mut member, removed) = safe_name(&name.replace('\\', "/"), self.o.absolute);
        if let Some(r) = removed {
            if !self.warned.contains(&r) {
                prog_err(ctx, format!("Removing leading `{r}' from member names"));
                self.warned.push(r);
            }
        }
        if excluded(self.o, &member) {
            return;
        }
        if !self.o.transforms.is_empty() {
            member = apply_transforms(&member, &self.o.transforms);
        }
        let is_link = meta.file_type().is_symlink();
        let kind = if is_link {
            Kind::Symlink
        } else if meta.is_dir() {
            Kind::Dir
        } else {
            Kind::File
        };
        let mut e = Entry {
            path: if kind == Kind::Dir && !member.ends_with('/') { format!("{member}/") } else { member.clone() },
            kind,
            mode: if is_link { 0o777 } else { guess_mode(&p, &meta) },
            uid: self.o.owner.as_ref().map(|x| x.1).unwrap_or(1000),
            gid: self.o.group.as_ref().map(|x| x.1).unwrap_or(1000),
            size: if kind == Kind::File { meta.len() } else { 0 },
            mtime: self.o.mtime.unwrap_or_else(|| unix_time(meta.modified())),
            link: if is_link { std::fs::read_link(&p).map(|l| l.to_string_lossy().replace('\\', "/")).unwrap_or_default() } else { String::new() },
            uname: if self.o.numeric { String::new() } else { self.o.owner.as_ref().map(|x| x.0.clone()).unwrap_or_else(|| self.user.clone()) },
            gname: if self.o.numeric { String::new() } else { self.o.group.as_ref().map(|x| x.0.clone()).unwrap_or_else(|| self.user.clone()) },
            devmajor: 0,
            devminor: 0,
            data: 0..0,
        };
        let content = if kind == Kind::File {
            match std::fs::read(&p) {
                Ok(d) => {
                    e.size = d.len() as u64;
                    Some(d)
                }
                Err(err) => {
                    prog_err(ctx, format!("{name}: Cannot open: {}", cli::os_msg(&err)));
                    self.status = 2;
                    return;
                }
            }
        } else {
            None
        };
        if let Err(tar::WriteError::TooLong(n)) = tar::write_header(&mut self.out, &e, self.o.format) {
            prog_err(ctx, format!("{n}: file name is too long (max 256); not dumped"));
            self.status = 2;
            return;
        }
        if let Some(d) = &content {
            tar::write_data(&mut self.out, d);
        }
        if self.o.verbose > 0 {
            let s = if self.o.verbose > 1 { self.lister.line(ctx, &e, &e.path, self.o.numeric) } else { e.path.clone() };
            // Archive on stdout: names go to stderr.
            if self.to_stdout {
                let _ = writeln!(ctx.stderr, "{s}");
            } else {
                let _ = writeln!(ctx.stdout, "{s}");
            }
        }
        if kind == Kind::Dir && self.o.recursion {
            let mut kids: Vec<String> = match std::fs::read_dir(&p) {
                Ok(rd) => rd.flatten().map(|d| qcore::from_fs_name(&d.file_name().to_string_lossy()).into_owned()).collect(),
                Err(err) => {
                    prog_err(ctx, format!("{name}: Cannot open: {}", cli::os_msg(&err)));
                    self.status = 2;
                    return;
                }
            };
            if self.o.sort {
                kids.sort();
            }
            let prefix = name.trim_end_matches(['/', '\\']);
            for k in kids {
                let child = if prefix.is_empty() || prefix == "." && name == "." { if name == "." { format!("./{k}") } else { k } } else { format!("{prefix}/{k}") };
                self.add(ctx, base, &child);
            }
        }
        if self.o.remove_files {
            self.removed.push(p);
        }
    }
}

fn create(ctx: &mut Ctx, o: &Opts, op: Op) -> i32 {
    let names: Vec<&Arg> = o.args.iter().collect();
    if !o.args.iter().any(|a| matches!(a, Arg::Name(_))) {
        prog_err(ctx, "Cowardly refusing to create an empty archive");
        let _ = writeln!(ctx.stderr, "Try 'tar --help' or 'tar --usage' for more information.");
        return 2;
    }
    let to_stdout = matches!(o.file.as_deref(), None | Some("-"));
    if to_stdout && ctx.stdout_tty {
        prog_err(ctx, "Refusing to write archive contents to terminal (missing -f option?)");
        prog_err(ctx, "Error is not recoverable: exiting now");
        return FATAL;
    }
    let comp = match (o.comp, o.auto_comp, o.file.as_deref()) {
        (Some(c), _, _) => c,
        (None, true, Some(f)) => comp_from_suffix(f),
        _ => Comp::None,
    };
    let user = ctx.var("USERNAME").or_else(|| ctx.var("USER")).unwrap_or("user").to_string();
    let mut b = Builder { o, out: Vec::new(), status: 0, warned: Vec::new(), lister: Lister { ugswidth: 19 }, user, removed: Vec::new(), to_stdout };
    // Appending: start from the existing archive, without its end blocks.
    if op == Op::Append {
        let Some(f) = o.file.as_deref().filter(|f| *f != "-") else {
            prog_err(ctx, "Options '-Aru' are incompatible with '-f -'");
            return 2;
        };
        if let Ok(old) = std::fs::read(cli::resolve(ctx, f)) {
            if decompress_auto(old.clone()).map(|r| r.1 != Comp::None).unwrap_or(false) {
                prog_err(ctx, "Cannot update compressed archives");
                prog_err(ctx, "Error is not recoverable: exiting now");
                return FATAL;
            }
            match tar::read(&old) {
                Ok(entries) => {
                    let end = entries.last().map(|e| e.data.start + (e.size as usize).div_ceil(tar::BLOCK) * tar::BLOCK).unwrap_or(0);
                    b.out.extend_from_slice(&old[..end.min(old.len())]);
                }
                Err(_) => {
                    prog_err(ctx, "This does not look like a tar archive");
                    return 2;
                }
            }
        }
    }
    let mut base = ctx.cwd.to_path_buf();
    for a in names {
        match a {
            Arg::Chdir(d) => {
                base = qcore::resolve(&base, d);
                if !base.is_dir() {
                    prog_err(ctx, format!("{d}: Cannot open: No such file or directory"));
                    prog_err(ctx, "Error is not recoverable: exiting now");
                    return FATAL;
                }
            }
            Arg::Name(n) => {
                let base2 = base.clone();
                b.add(ctx, &base2, n);
            }
        }
        if qcore::interrupted() {
            return 130;
        }
    }
    tar::finish(&mut b.out);
    let archive = if let Some(p) = &o.program {
        match run_program(ctx, p, &b.out, false) {
            Ok(d) => d,
            Err(e) => {
                prog_err(ctx, e);
                return 2;
            }
        }
    } else {
        match compress(&b.out, comp) {
            Ok(d) => d,
            Err(e) => {
                prog_err(ctx, e);
                return 2;
            }
        }
    };
    let r = if to_stdout {
        ctx.stdout.write_all(&archive).and_then(|_| ctx.stdout.flush())
    } else {
        let f = o.file.as_deref().unwrap();
        std::fs::write(cli::resolve(ctx, f), &archive)
    };
    if let Err(e) = r {
        prog_err(ctx, format!("{}: Cannot write: {}", o.file.as_deref().unwrap_or("-"), cli::os_msg(&e)));
        return 2;
    }
    if o.totals {
        let _ = writeln!(ctx.stderr, "Total bytes written: {} ({})", b.out.len(), human_total(b.out.len() as u64));
    }
    for p in b.removed.iter().rev() {
        let _ = std::fs::remove_file(p).or_else(|_| std::fs::remove_dir(p));
    }
    b.status
}
