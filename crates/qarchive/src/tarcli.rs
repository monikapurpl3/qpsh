//! `tar` (GNU tar 1.35 compatible): create, extract, list, append;
//! compression detected on read and chosen by -z/-j/-J/--zstd/-a.

use crate::cli;
use crate::tar::{self, Entry, Format, Kind, ReadError, Reader, Source};
use qcore::stream::{self, Error, PIECE};
use qcore::Ctx;
use std::collections::{HashSet, VecDeque};
use std::io::{self, BufRead, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard};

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
        let data = if f == "-" { cli::read_all(ctx) } else {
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

/// Compress an archive.
fn compress(src: &mut dyn BufRead, dst: &mut dyn Write, c: Comp) -> Result<(), Error> {
    let threads = cli::cores();
    let lzma = crate::xz::LzmaOptions::preset(6, false);
    match c {
        Comp::None => loop {
            let b = src.fill_buf().map_err(Error::Read)?;
            if b.is_empty() {
                return Ok(());
            }
            dst.write_all(b).map_err(Error::Write)?;
            let n = b.len();
            src.consume(n);
        },
        Comp::Gzip => qcore::gzip::compress_stream(src, dst, 6, None, 0, threads).map(drop),
        Comp::Xz => {
            let o = crate::xz::EncodeOptions { lzma, check: crate::xz::CHECK_CRC64, threads, block_size: None, filters: Vec::new() };
            crate::xz::encode_stream(src, dst, &o).map(drop)
        }
        Comp::Lzma => crate::xz::encode_alone_stream(src, dst, &lzma).map(drop),
        Comp::Bzip2 => crate::bzip2::compress_stream(src, dst, 9, threads).map(drop),
        Comp::Zstd => crate::zstd::compress_stream(src, dst, 3, threads, None).map(drop),
    }
}

/// Undo what [`detect`] found.
fn decompress(src: &mut dyn BufRead, dst: &mut dyn Write, c: Comp) -> Result<(), Error> {
    use crate::xz::What;
    match c {
        Comp::None => compress(src, dst, c),
        Comp::Gzip => qcore::gzip::decompress_stream(src, dst).map(drop),
        Comp::Xz => crate::xz::decode_stream(src, dst, What::All, true).map(drop),
        Comp::Lzma => crate::xz::decode_stream(src, dst, What::Alone, true).map(drop),
        Comp::Bzip2 => crate::bzip2::decompress_stream(src, dst).map(drop),
        Comp::Zstd => crate::zstd::decompress_stream(src, dst).map(drop),
    }
}

/// How a file that starts with `head` is compressed.
fn detect(head: &[u8]) -> Result<Comp, String> {
    let is = |m: &[u8]| head.starts_with(m);
    Ok(if is(&[0x1f, 0x8b]) {
        Comp::Gzip
    } else if is(b"BZh") {
        Comp::Bzip2
    } else if crate::xz::is_xz(head) {
        Comp::Xz
    } else if is(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Comp::Zstd
    } else if is(&[0x1f, 0x9d]) {
        return Err("compress (.Z) archives are not supported".into());
    } else if tar::is_header(head) || !crate::xz::is_lzma_alone(head) {
        // .lzma has no magic number.
        Comp::None
    } else {
        let mut start = Small { b: Vec::new(), max: tar::BLOCK };
        let _ = decompress(&mut &head[..], &mut start, Comp::Lzma);
        if tar::is_header(&start.b) || start.b.len() >= tar::BLOCK && start.b[..tar::BLOCK].iter().all(|&b| b == 0) { Comp::Lzma } else { Comp::None }
    })
}

/// Takes about `max` bytes, then fails.
struct Small {
    b: Vec<u8>,
    max: usize,
}

impl Write for Small {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.b.len() >= self.max {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.b.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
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
    // A drive (C:/, C:\\); a: and a:b are names with a colon.
    if b.len() >= 3 && b[1] == b':' && b[0].is_ascii_alphabetic() && (b[2] == b'/' || b[2] == b'\\') {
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
        Kind::Other(b'V') => 'V',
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
            Kind::Other(b'V') => s.push_str("--Volume Header--"),
            _ => {}
        }
        s
    }
}

// ------------------------------------------------------------ reading

/// Where the archive's bytes come from.
enum Raw<'a> {
    File(std::fs::File),
    Stream(&'a mut (dyn Read + Send)),
}

impl<'a> Raw<'a> {
    fn reader(&mut self) -> &mut (dyn Read + Send + 'a) {
        match self {
            Raw::File(f) => f,
            Raw::Stream(s) => *s,
        }
    }
}

/// An uncompressed archive, read on this thread; passes over what isn't
/// needed without reading it if the source can do that.
struct Direct<'a> {
    raw: Raw<'a>,
    /// The size, if it can seek.
    size: Option<u64>,
    buf: Vec<u8>,
    at: usize,
    len: usize,
    /// How much to read next: little after seeking, for a header.
    step: usize,
    pos: u64,
}

impl<'a> Direct<'a> {
    /// `first` is what was read of `raw` already.
    fn new(raw: Raw<'a>, first: Vec<u8>) -> Direct<'a> {
        let size = match &raw {
            Raw::File(f) => f.metadata().ok().filter(|m| m.is_file() && m.len() >= first.len() as u64).map(|m| m.len()),
            _ => None,
        };
        Direct { raw, size, len: first.len(), buf: first, at: 0, step: PIECE, pos: 0 }
    }
}

impl Read for Direct<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let have = self.fill_buf()?;
        let n = have.len().min(b.len());
        b[..n].copy_from_slice(&have[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for Direct<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.at >= self.len {
            if self.buf.len() < PIECE {
                self.buf.resize(PIECE, 0);
            }
            self.at = 0;
            self.len = 0;
            self.len = loop {
                match self.raw.reader().read(&mut self.buf[..self.step]) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    r => break r?,
                }
            };
            self.step = (self.step * 4).min(PIECE);
        }
        Ok(&self.buf[self.at..self.len])
    }
    fn consume(&mut self, n: usize) {
        self.at += n;
        self.pos += n as u64;
    }
}

impl Source for Direct<'_> {
    fn skip(&mut self, n: u64) -> io::Result<u64> {
        let have = (self.len - self.at) as u64;
        let k = n.min(have);
        self.consume(k as usize);
        let mut left = n - k;
        if let (Some(size), Raw::File(f)) = (self.size, &mut self.raw) {
            left = left.min(size.saturating_sub(self.pos));
            if left > 0 {
                self.pos += left;
                f.seek(SeekFrom::Start(self.pos))?;
                self.step = PIECE / 16;
            }
            return Ok(k + left);
        }
        let mut done = k;
        while left > 0 {
            let have = self.fill_buf()?.len();
            if have == 0 {
                break;
            }
            let k = left.min(have as u64);
            self.consume(k as usize);
            left -= k;
            done += k;
        }
        Ok(done)
    }
}

fn open_input<'a>(ctx: &mut Ctx<'a>, o: &Opts) -> Result<Raw<'a>, i32> {
    match o.file.as_deref() {
        None | Some("-") => {
            if ctx.stdin_tty {
                prog_err(ctx, "Refusing to read archive contents from terminal (missing -f option?)");
                return Err(fatal(ctx));
            }
            // (Nothing else reads it, and it may be read on another thread.)
            Ok(Raw::Stream(std::mem::replace(&mut ctx.stdin, Box::leak(Box::new(io::empty())))))
        }
        Some(f) => std::fs::File::open(cli::resolve(ctx, f)).map(Raw::File).map_err(|e| {
            prog_err(ctx, format!("{f}: Cannot open: {}", cli::os_msg(&e)));
            fatal(ctx)
        }),
    }
}

fn fatal(ctx: &mut Ctx) -> i32 {
    prog_err(ctx, "Error is not recoverable: exiting now");
    FATAL
}

fn quoted(ctx: &Ctx, f: &str) -> String {
    format!("'{}'", qcore::display_path(&cli::resolve(ctx, f)).replace('\'', "'\\''"))
}

/// Open the archive and run `work` on it, uncompressed. `all`: every byte
/// is going to be read. `work` is told whether it was compressed.
fn reading(ctx: &mut Ctx, o: &Opts, all: bool, work: impl FnOnce(&mut Ctx, &mut dyn Source, bool) -> i32) -> i32 {
    if let Some(p) = &o.program {
        let cmd = match o.file.as_deref() {
            None | Some("-") => format!("{p} -d"),
            Some(f) => format!("{p} -d < {}", quoted(ctx, f)),
        };
        let mut child = match ctx.host.popen_read(&cmd) {
            Ok(c) => c,
            Err(e) => {
                prog_err(ctx, format!("{p}: Cannot exec: {}", cli::os_msg(&e)));
                return fatal(ctx);
            }
        };
        let st = work(ctx, &mut Direct::new(Raw::Stream(&mut child), Vec::new()), true);
        let code = child.wait();
        if code != 0 && st != FATAL {
            prog_err(ctx, format!("Child returned status {code}"));
            return fatal(ctx);
        }
        return st;
    }
    let mut raw = match open_input(ctx, o) {
        Ok(r) => r,
        Err(c) => return c,
    };
    let found = stream::first_piece(raw.reader()).map_err(|e| format!("{}: Cannot read: {}", o.file.as_deref().unwrap_or("-"), cli::os_msg(&e))).and_then(|(first, whole)| Ok((detect(&first)?, first, whole)));
    let (comp, first, whole) = match found {
        Ok(x) => x,
        Err(e) => {
            prog_err(ctx, e);
            return fatal(ctx);
        }
    };
    if comp == Comp::None && (whole || !all) {
        return work(ctx, &mut Direct::new(raw, first), false);
    }
    if whole {
        // On this thread, unless it turns out to be large.
        let mut small = Small { b: Vec::new(), max: 16 << 20 };
        if decompress(&mut &first[..], &mut small, comp).is_ok() {
            return work(ctx, &mut &small.b[..], true);
        }
    }
    std::thread::scope(|s| {
        let mut packed = stream::ahead(s, first, raw.reader());
        if comp == Comp::None {
            return work(ctx, &mut packed, false);
        }
        let (mut w, mut r) = stream::pipe();
        s.spawn(move || {
            let e = match decompress(&mut packed, &mut w, comp) {
                Ok(()) | Err(Error::Write(_)) => return,
                Err(Error::Read(e)) => cli::os_msg(&e),
                Err(Error::Data(e)) => match comp {
                    Comp::Gzip => format!("gzip: {e}"),
                    Comp::Xz | Comp::Lzma => format!("xz: {e}"),
                    _ => e,
                },
            };
            w.fail(io::Error::other(e));
        });
        let st = work(ctx, &mut r, true);
        // (Which ends the other threads if there is more.)
        drop(r);
        st
    })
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
    data: Vec<u8>,
    mode: u32,
    mtime: Option<i64>,
}

/// Writes files on several threads: creating and closing them dominates on
/// Windows (a virus scanner looks at each), and that still gets faster up
/// to 32 threads.
struct Pool {
    q: Mutex<Queue>,
    /// There is something to write.
    more: Condvar,
    /// Something was written.
    done: Condvar,
    unlink: bool,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<FileJob>,
    /// Of files waiting and being written.
    bytes: usize,
    busy: usize,
    threads: usize,
    closed: bool,
    errors: Vec<String>,
}

/// Larger files are written as they are read.
const LARGE: u64 = 8 << 20;
/// What may wait to be written.
const WAITING: usize = 128 << 20;

impl Pool {
    fn new(unlink: bool) -> Pool {
        Pool { q: Mutex::default(), more: Condvar::new(), done: Condvar::new(), unlink }
    }
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.q.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn write(&self, j: FileJob) -> Option<String> {
        if qcore::interrupted() {
            return None;
        }
        let r = open_new(&j.path, self.unlink).and_then(|mut f| {
            f.write_all(&j.data)?;
            finish_file(f, &j.path, j.data.starts_with(b"#!"), j.mode, j.mtime);
            Ok(())
        });
        r.err().map(|e| format!("{}: Cannot open: {}", qcore::display_path(&j.path), cli::os_msg(&e)))
    }
    fn push<'s>(&'s self, s: &'s std::thread::Scope<'s, '_>, j: FileJob) {
        let mut q = self.lock();
        while q.bytes > WAITING {
            q = self.done.wait(q).unwrap_or_else(|e| e.into_inner());
        }
        q.bytes += j.data.len();
        q.jobs.push_back(j);
        // The first file waits for a second one: a single one needs no thread.
        if q.threads + q.jobs.len() < 2 {
            return;
        }
        while q.threads < 32.min(cli::cores()) && q.jobs.len() > q.threads - q.busy {
            q.threads += 1;
            s.spawn(|| self.run());
        }
        drop(q);
        self.more.notify_one();
    }
    fn run(&self) {
        let mut q = self.lock();
        loop {
            let Some(j) = q.jobs.pop_front() else {
                if q.closed {
                    return;
                }
                q = self.more.wait(q).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            q.busy += 1;
            drop(q);
            let n = j.data.len();
            let e = self.write(j);
            q = self.lock();
            q.busy -= 1;
            q.bytes -= n;
            q.errors.extend(e);
            self.done.notify_one();
        }
    }
    /// Until everything is written.
    fn wait(&self) {
        let mut q = self.lock();
        if q.threads == 0 {
            while let Some(j) = q.jobs.pop_front() {
                q.bytes -= j.data.len();
                q.errors.extend(self.write(j));
            }
        }
        while q.busy > 0 || !q.jobs.is_empty() {
            q = self.done.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }
    fn close(&self) {
        self.wait();
        self.lock().closed = true;
        self.more.notify_all();
    }
}

/// What is left to do at the end of extracting.
#[derive(Default)]
struct Later {
    dirs: Vec<(PathBuf, i64, u32)>,
    links: Vec<(PathBuf, String, Kind, Option<PathBuf>)>,
}

fn read_archive(ctx: &mut Ctx, o: &Opts, op: Op) -> i32 {
    // The names asked for, and where to extract.
    let mut names: Vec<String> = Vec::new();
    let mut base = ctx.cwd.to_path_buf();
    for a in &o.args {
        match a {
            Arg::Name(n) => names.push(n.clone()),
            Arg::Chdir(d) => base = qcore::resolve(&base, d),
        }
    }
    let all = op == Op::Extract && names.is_empty() && o.excludes.is_empty();
    reading(ctx, o, all, |ctx, src, packed| {
        if op == Op::Extract && !o.to_stdout && !base.is_dir() {
            let shown = o.args.iter().rev().find_map(|a| if let Arg::Chdir(d) = a { Some(d.clone()) } else { None }).unwrap_or_default();
            prog_err(ctx, format!("{shown}: Cannot open: No such file or directory"));
            return fatal(ctx);
        }
        let pool = Pool::new(o.unlink_first || o.old == Old::Overwrite);
        let mut later = Later::default();
        let mut st = std::thread::scope(|s| {
            let st = members(ctx, o, op, src, &names, &base, packed, &mut later, &mut |j| match j {
                Some(j) => pool.push(s, j),
                None => pool.wait(),
            });
            pool.close();
            st
        });
        for e in std::mem::take(&mut pool.lock().errors) {
            prog_err(ctx, e);
            st = st.max(2);
        }
        st.max(finish_extract(ctx, o, later))
    })
}

/// Go through the archive. `write` gets the files, or None to wait until
/// those it has are written.
#[allow(clippy::too_many_arguments)]
fn members(ctx: &mut Ctx, o: &Opts, op: Op, src: &mut dyn Source, names: &[String], base: &Path, packed: bool, later: &mut Later, write: &mut dyn FnMut(Option<FileJob>)) -> i32 {
    let mut status = 0;
    let mut hit = vec![false; names.len()];
    let mut lister = Lister { ugswidth: 19 };
    let mut warned_prefix: Vec<String> = Vec::new();
    let mut out = String::new();
    // Files written so far. (Names that differ in case are one file.)
    let mut seen: HashSet<String> = HashSet::new();
    let key = |p: &Path| p.to_string_lossy().to_lowercase();
    // Directories known to exist.
    let mut made: HashSet<PathBuf> = HashSet::new();
    // Without -p, as GNU tar for ordinary users: the umask (022), and no
    // setuid/setgid/sticky bits.
    let umask = if o.same_perms { 0o7777 } else { 0o755 };
    let verbose_to = |ctx: &mut Ctx, s: &str| {
        // With the archive on stdout (-O), verbose output goes to stderr.
        if o.to_stdout {
            let _ = writeln!(ctx.stderr, "{s}");
        } else {
            let _ = writeln!(ctx.stdout, "{s}");
        }
    };
    let mut ar = Reader::new(src);
    ar.ignore_zeros = o.ignore_zeros;
    // In the middle of blocks that are no headers.
    let mut lost = false;
    let stopped = |ctx: &mut Ctx, e: ReadError| {
        match e {
            ReadError::Io(e) => prog_err(ctx, if e.raw_os_error().is_some() { format!("{}: Cannot read: {}", o.file.as_deref().unwrap_or("-"), cli::os_msg(&e)) } else { e.to_string() }),
            _ => prog_err(ctx, "Unexpected EOF in archive"),
        }
        fatal(ctx)
    };
    loop {
        if qcore::interrupted() {
            return 130;
        }
        let e = match ar.next() {
            Ok(Some(e)) => e,
            Ok(None) => break,
            Err(e @ (ReadError::Io(_) | ReadError::Truncated)) => {
                let _ = ctx.stdout.write_all(out.as_bytes());
                return stopped(ctx, e);
            }
            // (Compressed, nothing is fine.)
            Err(ReadError::Short) if packed => break,
            Err(ReadError::Short) => {
                prog_err(ctx, "This does not look like a tar archive");
                status = 2;
                break;
            }
            Err(ReadError::LoneZero(n)) => {
                let _ = ctx.stdout.write_all(std::mem::take(&mut out).as_bytes());
                prog_err(ctx, format!("A lone zero block at {n}"));
                break;
            }
            Err(e) => {
                if !std::mem::replace(&mut lost, true) {
                    let _ = ctx.stdout.write_all(std::mem::take(&mut out).as_bytes());
                    if matches!(e, ReadError::NotTar) {
                        prog_err(ctx, "This does not look like a tar archive");
                    }
                    prog_err(ctx, "Skipping to next header");
                }
                status = 2;
                continue;
            }
        };
        lost = false;
        let e = &e;
        if !wanted(o, names, &e.path, &mut hit) || excluded(o, &e.path) {
            continue;
        }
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
                if e.kind == Kind::File {
                    match differs(&mut ar, e, &qcore::join_name(base, &name)) {
                        Ok(Ok(None)) => {}
                        Ok(Ok(Some(what))) => {
                            let _ = writeln!(ctx.stdout, "{name}: {what}");
                            status = status.max(1);
                        }
                        Ok(Err(err)) => {
                            let _ = writeln!(ctx.stdout, "{name}: Warning: Cannot stat: {}", cli::os_msg(&err));
                            status = status.max(1);
                        }
                        Err(e) => return stopped(ctx, e),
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
            while e.kind == Kind::File {
                let n = match ar.data() {
                    Ok([]) => break,
                    Ok(b) => {
                        if let Err(err) = ctx.stdout.write_all(b) {
                            prog_err(ctx, format!("-: Cannot write: {}", cli::os_msg(&err)));
                            return 2;
                        }
                        b.len()
                    }
                    Err(e) => return stopped(ctx, e),
                };
                ar.used(n);
            }
            continue;
        }
        if e.kind == Kind::Other(b'V') {
            continue; // the archive's label
        }
        let path = qcore::join_name(base, safe.trim_end_matches('/'));
        match e.kind {
            Kind::Dir => {
                if made.contains(&path) {
                    later.dirs.push((path, e.mtime, e.mode));
                    continue;
                }
                if seen.contains(&key(&path)) {
                    write(None);
                }
                if let Err(err) = std::fs::create_dir_all(&path) {
                    prog_err(ctx, format!("{safe}: Cannot mkdir: {}", cli::os_msg(&err)));
                    status = 2;
                    continue;
                }
                made.insert(path.clone());
                later.dirs.push((path, e.mtime, e.mode));
            }
            Kind::File | Kind::Other(_) => {
                if let Some(parent) = path.parent() {
                    if !made.contains(parent) {
                        let _ = std::fs::create_dir_all(parent);
                        made.insert(parent.to_path_buf());
                    }
                }
                // A later member of the same name wins.
                if !seen.insert(key(&path)) {
                    write(None);
                    // One that differs in upper and lower case only is another file elsewhere.
                    if let Ok(there) = path.canonicalize() {
                        let there = there.to_string_lossy().replace('\\', "/");
                        let there = qcore::from_fs_name(&there);
                        let tail = there.len().checked_sub(safe.len()).and_then(|i| there.get(i..)).unwrap_or(&safe);
                        if tail != safe && tail.to_lowercase() == safe.to_lowercase() {
                            prog_err(ctx, format!("{safe}: replaces '{tail}', which is the same name on Windows"));
                        }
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
                let (mode, mtime) = (e.mode & umask, (!o.touch).then_some(e.mtime));
                if e.size <= LARGE {
                    let mut data = Vec::new();
                    let r = ar.all(&mut data);
                    // (Of a damaged archive, what there is.)
                    write(Some(FileJob { path, data, mode, mtime }));
                    if let Err(e) = r {
                        return stopped(ctx, e);
                    }
                    continue;
                }
                match write_large(&mut ar, &path, mode, mtime, o.unlink_first || o.old == Old::Overwrite) {
                    Ok(Ok(())) => {}
                    Ok(Err((what, err))) => {
                        prog_err(ctx, format!("{}: Cannot {what}: {}", qcore::display_path(&path), cli::os_msg(&err)));
                        status = 2;
                    }
                    Err(e) => return stopped(ctx, e),
                }
            }
            Kind::Symlink | Kind::Hardlink => {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if seen.contains(&key(&path)) {
                    write(None);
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
                    let (mut t, mut removed) = safe_name(&t, o.absolute);
                    // Never to a file outside: from after the last `..`.
                    if !o.absolute && has_dotdot(&t) {
                        let end = t.rfind("..").map_or(0, |i| i + 2);
                        let end = end + (t.len() - end).min(1);
                        removed = Some(removed.unwrap_or_default() + &t[..end]);
                        t.drain(..end);
                    }
                    if let Some(r) = removed.filter(|r| !warned_prefix.contains(r)) {
                        prog_err(ctx, format!("Removing leading `{r}' from hard link targets"));
                        warned_prefix.push(r);
                    }
                    Some(qcore::join_name(base, &t))
                } else {
                    None
                };
                later.links.push((path, e.link.clone(), e.kind, target));
            }
            Kind::CharDev | Kind::BlockDev | Kind::Fifo => {
                prog_err(ctx, format!("{safe}: Cannot create special file on Windows"));
            }
        }
    }
    if !out.is_empty() {
        let _ = ctx.stdout.write_all(out.as_bytes());
    }
    // (An error after the last member is one of the compression.)
    let total = match ar.finish() {
        Ok(n) => n,
        Err(e) => return stopped(ctx, e),
    };
    for (k, n) in names.iter().enumerate() {
        if !hit[k] {
            prog_err(ctx, format!("{n}: Not found in archive"));
            status = 2;
        }
    }
    if o.totals {
        let _ = writeln!(ctx.stderr, "Total bytes read: {total} ({})", human_total(total));
    }
    status
}

/// How the file differs from the member, if it does.
fn differs(ar: &mut Reader, e: &Entry, p: &Path) -> Result<io::Result<Option<&'static str>>, ReadError> {
    let opened = std::fs::File::open(p).and_then(|f| f.metadata().map(|m| (m, f)));
    let (m, mut f) = match opened {
        Ok(x) => x,
        Err(e) => return Ok(Err(e)),
    };
    if m.len() != e.size {
        return Ok(Ok(Some("Size differs")));
    }
    let mut buf = vec![0; PIECE];
    loop {
        let b = ar.data()?;
        if b.is_empty() {
            return Ok(Ok(None));
        }
        let n = b.len().min(PIECE);
        if f.read_exact(&mut buf[..n]).is_err() || buf[..n] != b[..n] {
            return Ok(Ok(Some("Contents differ")));
        }
        ar.used(n);
    }
}

/// Write a file as it is read; what failed, if writing did.
fn write_large(ar: &mut Reader, p: &Path, mode: u32, mtime: Option<i64>, unlink: bool) -> Result<Result<(), (&'static str, io::Error)>, ReadError> {
    let mut f = match open_new(p, unlink) {
        Ok(f) => f,
        Err(e) => return Ok(Err(("open", e))),
    };
    let mut script = None;
    let mut holes = false;
    loop {
        let hole = ar.hole();
        if hole > 0 {
            // Without this Windows writes the zeros after all.
            if !std::mem::replace(&mut holes, true) {
                qutils::win::set_sparse(&f);
            }
            if let Err(e) = f.seek(SeekFrom::Current(hole as i64)).and_then(|at| f.set_len(at)) {
                return Ok(Err(("write", e)));
            }
            ar.pass(hole);
            continue;
        }
        let b = ar.data()?;
        if b.is_empty() || qcore::interrupted() {
            break;
        }
        script.get_or_insert(b.starts_with(b"#!"));
        if let Err(e) = f.write_all(b) {
            return Ok(Err(("write", e)));
        }
        let n = b.len();
        ar.used(n);
    }
    finish_file(f, p, script == Some(true), mode, mtime);
    Ok(Ok(()))
}

/// Links once their targets exist, then what the contents of directories
/// would change.
fn finish_extract(ctx: &mut Ctx, o: &Opts, later: Later) -> i32 {
    let mut status = 0;
    // Hard links first, so that none goes through a symlink of the archive;
    // but one to such a symlink itself has to wait for it.
    let symlink = |p: &Path| later.links.iter().any(|(l, _, k, _)| *k == Kind::Symlink && l == p);
    let turn = |(_, _, kind, target): &&(PathBuf, String, Kind, Option<PathBuf>)| match target {
        _ if *kind == Kind::Symlink => 1,
        Some(t) if later.links.len() > 1 && symlink(t) => 2,
        _ => 0,
    };
    let mut links: Vec<_> = later.links.iter().collect();
    links.sort_by_cached_key(turn);
    for (path, link, kind, target) in links {
        let _ = remove_existing(path);
        let r = match kind {
            Kind::Hardlink => {
                let t = target.as_ref().unwrap();
                // (Windows' own copying doesn't return if it is a folder.)
                std::fs::hard_link(t, path).or_else(|e| match std::fs::metadata(t) {
                    Ok(m) if !m.is_file() => Err(e),
                    _ => std::fs::copy(t, path).map(|_| ()),
                })
            }
            _ => qutils::fileops::make_symlink(path.parent().unwrap_or(path), link, path).map(|_| ()),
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
    // Directory modes other than the derived 755 are stored (see finish_file).
    let umask = if o.same_perms { 0o7777 } else { 0o755 };
    for (p, _, m) in &later.dirs {
        let m = m & umask & 0o7777;
        if m != 0o755 {
            let _ = qcore::lxmeta::set_mode(p, Some(0o040000 | m));
        }
    }
    // Directory times last (deepest first), so contents don't touch them.
    if !o.touch {
        for (p, t, _) in later.dirs.iter().rev() {
            set_mtime_dir(p, *t);
        }
    }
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

/// A new file in one call; if something is in the way, remove it first
/// (never write through an existing symlink).
fn open_new(p: &Path, unlink: bool) -> io::Result<std::fs::File> {
    let open = || std::fs::OpenOptions::new().write(true).create_new(true).open(p);
    match open() {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if unlink {
                remove_existing(p)?;
                open()
            } else {
                std::fs::File::create(p)
            }
        }
        r => r,
    }
}

/// Mode and time of a file that is written. `script`: it starts with `#!`.
fn finish_file(f: std::fs::File, p: &Path, script: bool, mode: u32, mtime: Option<i64>) {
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
    let x_derived = x_ext || script;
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
// ------------------------------------------------------------ creating

/// What the archive is written to.
trait Out: Write {
    /// Up to `max` bytes of `src`; how many there were.
    fn read_from(&mut self, src: &mut dyn Read, max: u64) -> Result<u64, Error>;
}

impl<'s, F: FnOnce(&mut dyn BufRead) -> R + Send + 's, R: Send + 's> Out for stream::Behind<'s, '_, F, R> {
    fn read_from(&mut self, src: &mut dyn Read, max: u64) -> Result<u64, Error> {
        stream::Behind::read_from(self, src, max)
    }
}

struct Builder<'a> {
    o: &'a Opts,
    out: &'a mut dyn Out,
    /// Bytes of the archive so far.
    len: u64,
    /// Writing failed: `out` knows why.
    broken: bool,
    status: i32,
    warned: Vec<String>,
    lister: Lister,
    user: String,
    removed: Vec<PathBuf>,
    to_stdout: bool,
    /// The archive itself, and its name in lower case.
    own: Option<(PathBuf, String)>,
}

fn unix_time(t: std::io::Result<std::time::SystemTime>) -> i64 {
    t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// `head` is how the file starts, if that was read.
fn guess_mode(p: &Path, m: &std::fs::Metadata, head: Option<&[u8]>) -> u32 {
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
    // Scripts with a #! line are executable.
    if head.is_some_and(|h| h.starts_with(b"#!")) {
        mode = 0o755;
    }
    if m.permissions().readonly() {
        mode &= !0o222;
    }
    mode
}

impl Builder<'_> {
    fn put(&mut self, b: &[u8]) {
        self.len += b.len() as u64;
        self.broken |= self.out.write_all(b).is_err();
    }
    fn is_own(&self, p: &Path) -> bool {
        let Some((own, name)) = &self.own else { return false };
        p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase() == *name) && p.canonicalize().is_ok_and(|p| p == *own)
    }
    fn add(&mut self, ctx: &mut Ctx, base: &Path, name: &str) {
        if self.broken || qcore::interrupted() {
            return;
        }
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
        // Open it once, for the mode and the contents.
        let mut head = [0; 2];
        let mut got = 0;
        let mut content = None;
        if kind == Kind::File {
            if self.is_own(&p) {
                prog_err(ctx, format!("{name}: archive cannot contain itself; not dumped"));
                return;
            }
            let opened = std::fs::File::open(&p).and_then(|mut f| {
                got = f.read(&mut head)?;
                Ok(f)
            });
            match opened {
                Ok(f) => content = Some(f),
                Err(err) => {
                    prog_err(ctx, format!("{name}: Cannot open: {}", cli::os_msg(&err)));
                    self.status = 2;
                    return;
                }
            }
        }
        // (Of a link followed, or a file that is being written, the open file knows better.)
        let size = content.as_ref().and_then(|f| f.metadata().ok()).map_or(0, |m| m.len()).max(got as u64);
        let e = Entry {
            path: if kind == Kind::Dir && !member.ends_with('/') { format!("{member}/") } else { member.clone() },
            kind,
            mode: if is_link { 0o777 } else { guess_mode(&p, &meta, Some(&head[..got])) },
            uid: self.o.owner.as_ref().map(|x| x.1).unwrap_or(1000),
            gid: self.o.group.as_ref().map(|x| x.1).unwrap_or(1000),
            size,
            mtime: self.o.mtime.unwrap_or_else(|| unix_time(meta.modified())),
            link: if is_link { qutils::meta::link_target(&p).unwrap_or_default() } else { String::new() },
            uname: if self.o.numeric { String::new() } else { self.o.owner.as_ref().map(|x| x.0.clone()).unwrap_or_else(|| self.user.clone()) },
            gname: if self.o.numeric { String::new() } else { self.o.group.as_ref().map(|x| x.0.clone()).unwrap_or_else(|| self.user.clone()) },
            devmajor: 0,
            devminor: 0,
        };
        let mut h = Vec::new();
        if let Err(tar::WriteError::TooLong(n)) = tar::write_header(&mut h, &e, self.o.format) {
            prog_err(ctx, format!("{n}: file name is too long (max 256); not dumped"));
            self.status = 2;
            return;
        }
        self.put(&h);
        if let Some(mut f) = content {
            self.put(&head[..got]);
            let want = size - got as u64;
            let n = match self.out.read_from(&mut f, want) {
                Ok(n) => n,
                Err(Error::Read(err)) => {
                    prog_err(ctx, format!("{name}: Read error at byte {got}, while reading: {}", cli::os_msg(&err)));
                    self.status = 2;
                    0
                }
                Err(_) => {
                    self.broken = true;
                    return;
                }
            };
            self.len += n;
            let mut short = want - n;
            if short > 0 && self.status < 2 {
                prog_err(ctx, format!("{name}: File shrank by {short} bytes; padding with zeros"));
                self.status = 1;
            }
            short += size.wrapping_neg() % tar::BLOCK as u64;
            let zeros = [0; 4096];
            while short > 0 && !self.broken {
                let n = short.min(4096);
                self.put(&zeros[..n as usize]);
                short -= n;
            }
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
    let shown = o.file.clone().unwrap_or_else(|| "-".into());
    let mut len = 0;
    let mut child = None;
    let mut file = None;
    if op == Op::Append {
        let Some(f) = o.file.as_deref().filter(|f| *f != "-") else {
            prog_err(ctx, "Options '-Aru' are incompatible with '-f -'");
            return 2;
        };
        match append_to(ctx, &cli::resolve(ctx, f)) {
            Ok((f, at)) => {
                file = Some(f);
                len = at;
            }
            Err(st) => return st,
        }
    } else if let Some(p) = &o.program {
        let cmd = if to_stdout { p.clone() } else { format!("{p} > {}", quoted(ctx, &shown)) };
        match ctx.host.popen_write(&cmd) {
            Ok(c) => child = Some(c),
            Err(e) => {
                prog_err(ctx, format!("{p}: Cannot exec: {}", cli::os_msg(&e)));
                return fatal(ctx);
            }
        }
    } else if !to_stdout {
        match std::fs::File::create(cli::resolve(ctx, &shown)) {
            Ok(f) => file = Some(f),
            Err(e) => {
                prog_err(ctx, format!("{shown}: Cannot open: {}", cli::os_msg(&e)));
                return fatal(ctx);
            }
        }
    }
    let own = if to_stdout { None } else { cli::resolve(ctx, &shown).canonicalize().ok() };
    let own = own.and_then(|p| Some((p.clone(), p.file_name()?.to_string_lossy().to_lowercase())));
    let user = ctx.var("USERNAME").or_else(|| ctx.var("USER")).unwrap_or("user").to_string();
    let lister = Lister { ugswidth: 19 };
    let packing = if o.program.is_some() || op == Op::Append { Comp::None } else { comp };
    let (st, wrote, len, removed) = std::thread::scope(|s| {
        // (Only the archive goes there, maybe from another thread.)
        let mut stdout = to_stdout.then(|| std::mem::replace(&mut ctx.stdout, Box::leak(Box::new(io::sink()))));
        let (child, file) = (&mut child, &mut file);
        let mut out = stream::Behind::new(s, move |r| {
            let dst: &mut dyn Write = match (child, file, &mut stdout) {
                (Some(c), ..) => c,
                (_, Some(f), _) => f,
                (_, _, Some(o)) => o,
                _ => &mut io::sink(),
            };
            compress(r, dst, packing).and_then(|_| dst.flush().map_err(Error::Write))
        });
        let mut b = Builder { o, out: &mut out, len, broken: false, status: 0, warned: Vec::new(), lister, user, removed: Vec::new(), to_stdout, own };
        let mut base = ctx.cwd.to_path_buf();
        for a in &o.args {
            match a {
                Arg::Chdir(d) => {
                    base = qcore::resolve(&base, d);
                    if !base.is_dir() {
                        prog_err(ctx, format!("{d}: Cannot open: No such file or directory"));
                        b.status = fatal(ctx);
                        break;
                    }
                }
                Arg::Name(n) => b.add(ctx, &base, n),
            }
        }
        if b.status != FATAL && !qcore::interrupted() {
            let end = tar::end(b.len);
            b.put(&end);
        }
        let r = (b.status, b.len, std::mem::take(&mut b.removed));
        let wrote = out.finish().unwrap_or(Err(Error::Data("internal error".into())));
        (r.0, wrote, r.1, r.2)
    });
    if st == FATAL {
        return st;
    }
    if qcore::interrupted() {
        return 130;
    }
    if let Some(c) = child {
        let code = c.wait();
        if code != 0 {
            prog_err(ctx, format!("Child returned status {code}"));
            return fatal(ctx);
        }
    }
    match wrote {
        Ok(()) => {}
        Err(Error::Read(e) | Error::Write(e)) => {
            prog_err(ctx, format!("{shown}: Cannot write: {}", cli::os_msg(&e)));
            return fatal(ctx);
        }
        Err(Error::Data(e)) => {
            prog_err(ctx, e);
            return fatal(ctx);
        }
    }
    if o.totals {
        let _ = writeln!(ctx.stderr, "Total bytes written: {len} ({})", human_total(len));
    }
    for p in removed.iter().rev() {
        let _ = std::fs::remove_file(p).or_else(|_| std::fs::remove_dir(p));
    }
    st
}

/// The archive open where its last member ends, and that place.
fn append_to(ctx: &mut Ctx, p: &Path) -> Result<(std::fs::File, u64), i32> {
    let bad = |ctx: &mut Ctx, m: String| {
        prog_err(ctx, m);
        fatal(ctx)
    };
    let mut f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(p).map_err(|e| bad(ctx, format!("{}: Cannot open: {}", qcore::display_path(p), cli::os_msg(&e))))?;
    let head = stream::peek(&mut f, PIECE).map_err(|e| bad(ctx, cli::os_msg(&e)))?;
    if detect(&head) != Ok(Comp::None) {
        return Err(bad(ctx, "Cannot update compressed archives".into()));
    }
    let copy = f.try_clone().map_err(|e| bad(ctx, cli::os_msg(&e)))?;
    let mut src = Direct::new(Raw::File(copy), Vec::new());
    let mut ar = Reader::new(&mut src);
    let mut end = 0;
    loop {
        match ar.next() {
            Ok(Some(_)) => end = ar.next_at(),
            Ok(None) | Err(ReadError::LoneZero(_) | ReadError::Short) => break,
            Err(ReadError::NotTar) => {
                prog_err(ctx, "This does not look like a tar archive");
                return Err(2);
            }
            Err(ReadError::Io(e)) => return Err(bad(ctx, cli::os_msg(&e))),
            Err(_) => return Err(bad(ctx, "Unexpected EOF in archive".into())),
        }
    }
    f.seek(SeekFrom::Start(end)).and_then(|_| f.set_len(end)).map_err(|e| bad(ctx, cli::os_msg(&e)))?;
    Ok((f, end))
}
