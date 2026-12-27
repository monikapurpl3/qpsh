//! Path applets: pwd basename dirname realpath readlink mktemp which.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use crate::common::{self, Ctx, Getopt, HELP, HasArg, LongOpt, VERSION_OPT, lo, squote};
use crate::meta;

pub const APPLETS: &[(&str, crate::common::Applet)] = &[
    ("pwd", pwd),
    ("basename", basename),
    ("dirname", dirname),
    ("realpath", realpath),
    ("readlink", readlink),
    ("mktemp", mktemp),
    ("which", which),
];

fn finish(out: &mut dyn Write, err: &mut dyn Write, prog: &str, data: &[u8], status: i32) -> i32 {
    match out.write_all(data).and_then(|_| out.flush()) {
        Ok(()) => status,
        Err(e) => common::write_failed(err, prog, &e),
    }
}

// ---------------------------------------------------------------------------
// Canonicalisation (component-wise, keeps drive letters, follows links and
// junctions)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Canon {
    /// All components must exist (`-e`).
    Existing,
    /// All but the last must exist (default `-E`).
    AllButLast,
    /// Nothing needs to exist (`-m`).
    Missing,
}

fn join_comp(cur: &str, c: &str) -> String {
    if cur.ends_with('/') { format!("{cur}{c}") } else { format!("{cur}/{c}") }
}

fn pop_comp(cur: &mut String, root_len: usize) {
    if cur.len() <= root_len {
        return;
    }
    match cur.rfind('/') {
        Some(i) if i >= root_len => cur.truncate(i.max(root_len)),
        _ => cur.truncate(root_len),
    }
    if cur.is_empty() {
        cur.push('.');
    }
}

/// Canonical absolute form of `p` ('/'-separated).
pub fn canonicalize(cwd: &Path, p: &str, mode: Canon, follow: bool) -> io::Result<String> {
    let abs = qcore::display_path(&qcore::resolve(cwd, p));
    let norm = qcore::normalize(&abs);
    let (root, rest) = qcore::split_root(&norm);
    let root = root.to_string();
    if !follow {
        if mode != Canon::Missing {
            let md = fs::metadata(&norm);
            if mode == Canon::Existing {
                md?;
            } else if md.is_err() {
                let parent = match norm.rfind('/') {
                    Some(i) if i >= root.len() => norm[..i.max(root.len())].to_string(),
                    _ => root.clone(),
                };
                fs::metadata(&parent)?;
            }
        }
        return Ok(norm);
    }
    let mut pending: Vec<String> = rest.split('/').filter(|c| !c.is_empty()).rev().map(|s| s.to_string()).collect();
    let mut cur = root.clone();
    let root_len = root.len();
    let mut links = 0;
    let mut missing = false;
    while let Some(c) = pending.pop() {
        if c == "." {
            continue;
        }
        if c == ".." {
            pop_comp(&mut cur, root_len);
            continue;
        }
        let next = join_comp(&cur, &c);
        if missing {
            cur = next;
            continue;
        }
        match fs::symlink_metadata(&next) {
            Ok(md) if md.file_type().is_symlink() => {
                links += 1;
                if links > 40 {
                    return Err(io::Error::other("Too many levels of symbolic links"));
                }
                let t = match fs::read_link(&next) {
                    Ok(t) => meta::clean_target(&t),
                    Err(e) => return Err(e),
                };
                let (troot, trest) = qcore::split_root(&t);
                if !troot.is_empty() {
                    cur = troot.to_string();
                    if cur.len() == 2 {
                        cur.push('/');
                    }
                }
                for comp in trest.split('/').filter(|x| !x.is_empty()).rev() {
                    pending.push(comp.to_string());
                }
                if !troot.is_empty() {
                    // Re-root: the new root length may differ.
                    let new_root = cur.clone();
                    return canonicalize_from(new_root, pending, mode, links);
                }
            }
            Ok(md) => {
                if !md.is_dir() && !pending.is_empty() && mode != Canon::Missing {
                    return Err(io::Error::new(io::ErrorKind::NotADirectory, "Not a directory"));
                }
                cur = next;
            }
            Err(e) => {
                if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(3) {
                    match mode {
                        Canon::Existing => return Err(io::Error::new(io::ErrorKind::NotFound, "No such file or directory")),
                        Canon::AllButLast if !pending.is_empty() => {
                            return Err(io::Error::new(io::ErrorKind::NotFound, "No such file or directory"));
                        }
                        _ => {
                            missing = true;
                            cur = next;
                        }
                    }
                } else {
                    return Err(e);
                }
            }
        }
    }
    Ok(cur)
}

fn canonicalize_from(root: String, pending: Vec<String>, mode: Canon, _links: usize) -> io::Result<String> {
    let mut s = root.clone();
    for c in pending.iter().rev() {
        s = join_comp(&s, c);
    }
    canonicalize(Path::new(&root), &s, mode, true)
}

/// Relative path from absolute dir `from` to absolute `to`.
fn relpath(from: &str, to: &str) -> String {
    let f: Vec<&str> = from.split('/').filter(|c| !c.is_empty()).collect();
    let t: Vec<&str> = to.split('/').filter(|c| !c.is_empty()).collect();
    if f.first().map(|x| x.to_ascii_lowercase()) != t.first().map(|x| x.to_ascii_lowercase()) {
        return to.to_string();
    }
    let mut i = 0;
    while i < f.len() && i < t.len() && f[i].eq_ignore_ascii_case(t[i]) {
        i += 1;
    }
    let mut parts: Vec<&str> = vec![".."; f.len() - i];
    parts.extend_from_slice(&t[i..]);
    if parts.is_empty() { ".".into() } else { parts.join("/") }
}

// ---------------------------------------------------------------------------
// pwd / basename / dirname
// ---------------------------------------------------------------------------

/// `pwd [-L|-P]`
pub fn pwd(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut physical = false;
    const L: &[LongOpt] = &[lo("logical", HasArg::No, 'L'), lo("physical", HasArg::No, 'P')];
    let mut g = Getopt::new(args, "LP", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('L', _)) => physical = false,
            Ok(('P', _)) => physical = true,
            Ok((HELP, _)) => return common::help(ctx.stdout, "Usage: pwd [-LP]\nPrint the full filename of the current working directory.\n"),
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "pwd"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "pwd", e);
                return 1;
            }
        }
    }
    let mut s = qcore::display_path(ctx.cwd);
    if physical {
        if let Ok(c) = canonicalize(ctx.cwd, &s, Canon::Existing, true) {
            s = c;
        }
    }
    let (root, rest) = qcore::split_root(&s);
    if !rest.is_empty() {
        let keep = root.len() + rest.trim_end_matches('/').len();
        s.truncate(keep);
    }
    s.push('\n');
    finish(ctx.stdout, ctx.stderr, "pwd", s.as_bytes(), 0)
}

/// POSIX basename (both separators).
fn base_of(p: &str, suffix: &str) -> String {
    let b = common::base_name(p);
    if b == "/" {
        return "/".into();
    }
    let t = p.trim_end_matches(['/', '\\']);
    if t.len() == 2 && t.as_bytes()[1] == b':' {
        return format!("{t}/");
    }
    if !suffix.is_empty() && b.len() > suffix.len() && b.ends_with(suffix) {
        return b[..b.len() - suffix.len()].to_string();
    }
    b.to_string()
}

/// `basename NAME [SUFFIX]` / `basename -a [-s SUF] NAME...`
pub fn basename(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[lo("multiple", HasArg::No, 'a'), lo("suffix", HasArg::Req, 's'), lo("zero", HasArg::No, 'z')];
    let (mut multi, mut zero) = (false, false);
    let mut suffix = String::new();
    let mut g = Getopt::new(args, "+as:z", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('a', _)) => multi = true,
            Ok(('s', v)) => {
                suffix = v.unwrap_or_default();
                multi = true;
            }
            Ok(('z', _)) => zero = true,
            Ok((HELP, _)) => return common::help(ctx.stdout, "Usage: basename NAME [SUFFIX]\n  or:  basename OPTION... NAME...\nPrint NAME with any leading directory components removed.\n"),
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "basename"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "basename", e);
                return 1;
            }
        }
    }
    let ops = g.operands();
    if ops.is_empty() {
        common::usage_err(ctx.stderr, "basename", "missing operand");
        return 1;
    }
    let term = if zero { '\0' } else { '\n' };
    let mut out = String::new();
    if multi {
        for o in &ops {
            out.push_str(&base_of(o, &suffix));
            out.push(term);
        }
    } else {
        if ops.len() > 2 {
            common::usage_err(ctx.stderr, "basename", format!("extra operand {}", squote(&ops[2])));
            return 1;
        }
        out.push_str(&base_of(&ops[0], ops.get(1).map(|s| s.as_str()).unwrap_or("")));
        out.push(term);
    }
    finish(ctx.stdout, ctx.stderr, "basename", out.as_bytes(), 0)
}

/// POSIX dirname (both separators, drive roots kept).
fn dir_of(p: &str) -> String {
    let b = p.as_bytes();
    let is_sep = |c: u8| c == b'/' || c == b'\\';
    let (prefix_len, drive) = if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() { (2, true) } else { (0, false) };
    let body = &p[prefix_len..];
    let t = body.trim_end_matches(['/', '\\']);
    if t.is_empty() {
        if body.is_empty() {
            return if drive { p.to_string() } else { ".".into() };
        }
        return format!("{}{}", &p[..prefix_len], if body.starts_with("//") && !body.starts_with("///") { "//" } else { "/" });
    }
    match t.bytes().rposition(is_sep) {
        None => {
            if drive {
                p[..prefix_len].to_string()
            } else {
                ".".into()
            }
        }
        Some(i) => {
            let d = t[..i].trim_end_matches(['/', '\\']);
            if d.is_empty() {
                format!("{}{}", &p[..prefix_len], &t[..1])
            } else {
                format!("{}{}", &p[..prefix_len], d)
            }
        }
    }
}

/// `dirname [-z] NAME...`
pub fn dirname(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut zero = false;
    const L: &[LongOpt] = &[lo("zero", HasArg::No, 'z')];
    let mut g = Getopt::new(args, "z", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('z', _)) => zero = true,
            Ok((HELP, _)) => return common::help(ctx.stdout, "Usage: dirname [OPTION] NAME...\nOutput each NAME with its last non-slash component and trailing slashes removed.\n"),
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "dirname"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "dirname", e);
                return 1;
            }
        }
    }
    let ops = g.operands();
    if ops.is_empty() {
        common::usage_err(ctx.stderr, "dirname", "missing operand");
        return 1;
    }
    let mut out = String::new();
    for o in &ops {
        out.push_str(&dir_of(o));
        out.push(if zero { '\0' } else { '\n' });
    }
    finish(ctx.stdout, ctx.stderr, "dirname", out.as_bytes(), 0)
}

// ---------------------------------------------------------------------------
// realpath / readlink
// ---------------------------------------------------------------------------

/// `realpath [-e|-m] [-s] [-q] [-z] [--relative-to=DIR] [--relative-base=DIR] FILE...`
pub fn realpath(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("canonicalize-existing", HasArg::No, 'e'),
        lo("canonicalize-missing", HasArg::No, 'm'),
        lo("logical", HasArg::No, 'L'),
        lo("physical", HasArg::No, 'P'),
        lo("quiet", HasArg::No, 'q'),
        lo("strip", HasArg::No, 's'),
        lo("no-symlinks", HasArg::No, 's'),
        lo("zero", HasArg::No, 'z'),
        lo("relative-to", HasArg::Req, '\u{E001}'),
        lo("relative-base", HasArg::Req, '\u{E002}'),
    ];
    let mut mode = Canon::AllButLast;
    let (mut follow, mut quiet, mut zero) = (true, false, false);
    let (mut rel_to, mut rel_base): (Option<String>, Option<String>) = (None, None);
    let mut g = Getopt::new(args, "eEmLPqsz", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('e', _)) => mode = Canon::Existing,
            Ok(('E', _)) => mode = Canon::AllButLast,
            Ok(('m', _)) => mode = Canon::Missing,
            Ok(('s', _)) | Ok(('L', _)) => follow = false,
            Ok(('P', _)) => follow = true,
            Ok(('q', _)) => quiet = true,
            Ok(('z', _)) => zero = true,
            Ok(('\u{E001}', v)) => rel_to = v,
            Ok(('\u{E002}', v)) => rel_base = v,
            Ok((HELP, _)) => return common::help(ctx.stdout, "Usage: realpath [OPTION]... FILE...\nPrint the resolved absolute file name.\n\n  -e  all components must exist\n  -m  no path components need exist\n  -s, --strip, --no-symlinks  don't expand symlinks\n  -q  suppress most error messages\n  -z  end each output line with NUL\n      --relative-to=DIR\n      --relative-base=DIR\n"),
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "realpath"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "realpath", e);
                return 1;
            }
        }
    }
    let ops = g.operands();
    if ops.is_empty() {
        common::usage_err(ctx.stderr, "realpath", "missing operand");
        return 1;
    }
    let cwd = ctx.cwd;
    let canon_dir = |d: &str| canonicalize(cwd, d, mode, follow);
    let rel_to = match rel_to.as_deref().map(canon_dir) {
        Some(Ok(d)) => Some(d),
        Some(Err(e)) => {
            common::err(ctx.stderr, "realpath", format!("{}: {}", rel_to.unwrap_or_default(), qcore::strerror(&e)));
            return 1;
        }
        None => None,
    };
    let rel_base = match rel_base.as_deref().map(canon_dir) {
        Some(Ok(d)) => Some(d),
        Some(Err(_)) => None,
        None => None,
    };
    let mut out = String::new();
    let mut status = 0;
    for o in &ops {
        match canonicalize(cwd, o, mode, follow) {
            Ok(mut p) => {
                let base = rel_base.clone().or_else(|| rel_to.clone());
                if let Some(b) = &base {
                    let within = |x: &str, d: &str| {
                        let (xl, dl) = (x.to_ascii_lowercase(), d.to_ascii_lowercase());
                        xl == dl || xl.starts_with(&format!("{}/", dl.trim_end_matches('/')))
                    };
                    let target = rel_to.clone().unwrap_or_else(|| b.clone());
                    if rel_base.is_none() || (within(&p, b) && within(&target, b)) {
                        p = relpath(&target, &p);
                    }
                }
                out.push_str(&p);
                out.push(if zero { '\0' } else { '\n' });
            }
            Err(e) => {
                if !quiet {
                    common::err(ctx.stderr, "realpath", format!("{o}: {}", qcore::strerror(&e)));
                }
                status = 1;
            }
        }
    }
    finish(ctx.stdout, ctx.stderr, "realpath", out.as_bytes(), status)
}

/// `readlink [-f|-e|-m] [-n] [-q] [-s] [-v] [-z] FILE...`
pub fn readlink(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("canonicalize", HasArg::No, 'f'),
        lo("canonicalize-existing", HasArg::No, 'e'),
        lo("canonicalize-missing", HasArg::No, 'm'),
        lo("no-newline", HasArg::No, 'n'),
        lo("quiet", HasArg::No, 'q'),
        lo("silent", HasArg::No, 's'),
        lo("verbose", HasArg::No, 'v'),
        lo("zero", HasArg::No, 'z'),
    ];
    let mut mode: Option<Canon> = None;
    let (mut nonl, mut verbose, mut zero) = (false, false, false);
    let mut g = Getopt::new(args, "femnqsvz", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('f', _)) => mode = Some(Canon::AllButLast),
            Ok(('e', _)) => mode = Some(Canon::Existing),
            Ok(('m', _)) => mode = Some(Canon::Missing),
            Ok(('n', _)) => nonl = true,
            Ok(('q' | 's', _)) => verbose = false,
            Ok(('v', _)) => verbose = true,
            Ok(('z', _)) => zero = true,
            Ok((HELP, _)) => return common::help(ctx.stdout, "Usage: readlink [OPTION]... FILE...\nPrint value of a symbolic link or canonical file name.\n\n  -f  canonicalize; all but the last component must exist\n  -e  canonicalize; all components must exist\n  -m  canonicalize without requirements on components existence\n  -n  do not output the trailing delimiter\n  -z  end each output line with NUL\n"),
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "readlink"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "readlink", e);
                return 1;
            }
        }
    }
    let ops = g.operands();
    if ops.is_empty() {
        common::usage_err(ctx.stderr, "readlink", "missing operand");
        return 1;
    }
    let mut out = String::new();
    let mut status = 0;
    let n = ops.len();
    for (i, o) in ops.iter().enumerate() {
        let r = match mode {
            Some(m) => canonicalize(ctx.cwd, o, m, true),
            None => {
                let p = qcore::resolve(ctx.cwd, o);
                match fs::symlink_metadata(&p) {
                    Ok(md) if md.file_type().is_symlink() => {
                        meta::link_target(&p).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid argument"))
                    }
                    Ok(_) => Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid argument")),
                    Err(e) => Err(e),
                }
            }
        };
        match r {
            Ok(s) => {
                out.push_str(&s);
                if !(nonl && i + 1 == n) {
                    out.push(if zero { '\0' } else { '\n' });
                }
            }
            Err(e) => {
                if verbose {
                    common::err(ctx.stderr, "readlink", format!("{o}: {}", qcore::strerror(&e)));
                }
                status = 1;
            }
        }
    }
    finish(ctx.stdout, ctx.stderr, "readlink", out.as_bytes(), status)
}

// ---------------------------------------------------------------------------
// mktemp
// ---------------------------------------------------------------------------

/// `mktemp [-d] [-u] [-q] [-p DIR | -t] [--suffix=SUF] [TEMPLATE]`
pub fn mktemp(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("directory", HasArg::No, 'd'),
        lo("dry-run", HasArg::No, 'u'),
        lo("quiet", HasArg::No, 'q'),
        lo("suffix", HasArg::Req, '\u{E001}'),
        lo("tmpdir", HasArg::Opt, 'p'),
    ];
    let (mut dir, mut dry, mut quiet, mut tflag) = (false, false, false, false);
    let mut suffix = String::new();
    let mut pdir: Option<Option<String>> = None;
    let mut g = Getopt::new(args, "duqp:t", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('d', _)) => dir = true,
            Ok(('u', _)) => dry = true,
            Ok(('q', _)) => quiet = true,
            Ok(('t', _)) => tflag = true,
            Ok(('p', v)) => pdir = Some(v),
            Ok(('\u{E001}', v)) => suffix = v.unwrap_or_default(),
            Ok((HELP, _)) => return common::help(ctx.stdout, "Usage: mktemp [OPTION]... [TEMPLATE]\nCreate a temporary file or directory, safely, and print its name.\nTEMPLATE must contain at least 3 consecutive 'X's in last component.\n\n  -d, --directory  create a directory, not a file\n  -u, --dry-run    do not create anything; merely print a name\n  -q, --quiet      suppress diagnostics about file/dir-creation failure\n      --suffix=SUFF  append SUFF to TEMPLATE\n  -p DIR, --tmpdir[=DIR]  interpret TEMPLATE relative to DIR\n  -t               interpret TEMPLATE as a single file name component relative to a temporary directory\n"),
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "mktemp"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "mktemp", e);
                return 1;
            }
        }
    }
    let ops = g.operands();
    if ops.len() > 1 {
        common::usage_err(ctx.stderr, "mktemp", "too many templates");
        return 1;
    }
    let tmp_default = || -> String {
        match ctx.var("TMPDIR").filter(|s| !s.is_empty()) {
            Some(t) => qcore::display_path(&qcore::resolve(ctx.cwd, t)),
            None => qcore::display_path(&qcore::temp_dir()),
        }
    };
    let have_template = !ops.is_empty();
    let mut template = ops.first().cloned().unwrap_or_else(|| "tmp.XXXXXXXXXX".to_string());
    let base_dir: Option<String> = if let Some(d) = &pdir {
        Some(match d.as_deref().filter(|s| !s.is_empty()) {
            Some(x) => x.to_string(),
            None => tmp_default(),
        })
    } else if tflag || !have_template {
        Some(tmp_default())
    } else {
        None
    };
    if base_dir.is_some() && (template.contains('/') || template.contains('\\')) && (tflag || pdir.is_some()) && have_template && qcore::is_absolute(&template) {
        common::err(ctx.stderr, "mktemp", format!("invalid template, {}; with --tmpdir, it may not be absolute", squote(&template)));
        return 1;
    }
    template.push_str(&suffix);
    let xs_end = template.len() - suffix.len();
    let xs_start = template[..xs_end].trim_end_matches('X').len();
    if xs_end - xs_start < 3 {
        common::err(ctx.stderr, "mktemp", format!("too few X's in template {}", squote(&template)));
        return 1;
    }
    let disp_base = match &base_dir {
        Some(d) => common::join_disp(d, ""),
        None => String::new(),
    };
    const CH: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut seed = common::random_seed();
    for _ in 0..1000 {
        let mut name = template.clone().into_bytes();
        for b in &mut name[xs_start..xs_end] {
            *b = CH[(common::splitmix(&mut seed) % CH.len() as u64) as usize];
        }
        let name = String::from_utf8_lossy(&name).into_owned();
        let disp = format!("{disp_base}{name}");
        let p = qcore::resolve(ctx.cwd, &disp);
        if dry {
            if fs::symlink_metadata(&p).is_ok() {
                continue;
            }
            return finish(ctx.stdout, ctx.stderr, "mktemp", format!("{disp}\n").as_bytes(), 0);
        }
        let r = if dir { fs::create_dir(&p) } else { fs::OpenOptions::new().write(true).create_new(true).open(&p).map(|_| ()) };
        match r {
            Ok(()) => return finish(ctx.stdout, ctx.stderr, "mktemp", format!("{disp}\n").as_bytes(), 0),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                if !quiet {
                    let what = if dir { "directory" } else { "file" };
                    common::err(ctx.stderr, "mktemp", format!("failed to create {what} via template {}: {}", squote(&format!("{disp_base}{template}")), qcore::strerror(&e)));
                }
                return 1;
            }
        }
    }
    if !quiet {
        common::err(ctx.stderr, "mktemp", format!("failed to create file via template {}: File exists", squote(&template)));
    }
    1
}

// ---------------------------------------------------------------------------
// which
// ---------------------------------------------------------------------------

/// Split PATH: `;`-separated (Windows), or `:`-separated POSIX lists
/// (drive letters like `C:/x` are kept together).
pub fn split_path_list(path: &str) -> Vec<String> {
    if path.contains(';') {
        return path.split(';').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
    }
    let mut v = Vec::new();
    let b = path.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i] == b':' {
            // Drive letter: single letter token followed by ':' and a separator.
            let tok_len = i - start;
            if tok_len == 1 && b[start].is_ascii_alphabetic() && (i + 1 < b.len() && (b[i + 1] == b'/' || b[i + 1] == b'\\')) {
                i += 1;
                continue;
            }
            if i > start {
                v.push(path[start..i].to_string());
            }
            start = i + 1;
        }
        i += 1;
    }
    if start < b.len() {
        v.push(path[start..].to_string());
    }
    v
}

/// `which [-a] NAME...`
pub fn which(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut all = false;
    let mut silent = false;
    const L: &[LongOpt] = &[lo("all", HasArg::No, 'a')];
    let mut g = Getopt::new(args, "as", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('a', _)) => all = true,
            Ok(('s', _)) => silent = true,
            Ok((HELP, _)) => return common::help(ctx.stdout, "Usage: which [-a] NAME...\nLocate a command in PATH (PATHEXT extensions are tried).\n"),
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "which"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "which", e);
                return 2;
            }
        }
    }
    let ops = g.operands();
    if ops.is_empty() {
        return 1;
    }
    let path = ctx.var("PATH").unwrap_or("").to_string();
    let exts: Vec<String> = ctx
        .var("PATHEXT")
        .unwrap_or(".COM;.EXE;.BAT;.CMD")
        .split(';')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let dirs = split_path_list(&path);
    let mut out = String::new();
    let mut status = 0;
    let check = |p: &Path| -> bool {
        match fs::metadata(p) {
            Ok(m) => m.is_file() && meta::is_executable(p, &m),
            Err(_) => false,
        }
    };
    for name in &ops {
        let mut found = Vec::new();
        let has_ext = meta::extension(name).is_some();
        let cands = |base: &Path| -> Vec<std::path::PathBuf> {
            let mut v = Vec::new();
            if has_ext {
                v.push(base.to_path_buf());
            }
            for e in &exts {
                let mut s = base.as_os_str().to_os_string();
                s.push(e);
                v.push(s.into());
            }
            if !has_ext {
                v.push(base.to_path_buf());
            }
            v
        };
        if name.contains('/') || name.contains('\\') {
            for c in cands(&qcore::resolve(ctx.cwd, name)) {
                if check(&c) {
                    found.push(qcore::display_path(&c));
                    break;
                }
            }
        } else {
            'dirs: for d in &dirs {
                let base = qcore::resolve(ctx.cwd, d).join(name);
                for c in cands(&base) {
                    if check(&c) {
                        let s = qcore::display_path(&c);
                        if !found.contains(&s) {
                            found.push(s);
                        }
                        if !all {
                            break 'dirs;
                        }
                        break;
                    }
                }
            }
        }
        if found.is_empty() && !name.contains(['/', '\\']) {
            found.extend(ctx.host.locate(name).map(|p| qcore::display_path(&p)));
        }
        if found.is_empty() {
            if !silent {
                common::err(ctx.stderr, "which", format!("no {name} in ({path})"));
            }
            status = 1;
        } else if !silent {
            for f in found {
                out.push_str(&f);
                out.push('\n');
            }
        }
    }
    finish(ctx.stdout, ctx.stderr, "which", out.as_bytes(), status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{TempDir, run, run_full, run_in};

    #[test]
    fn base_dir_names() {
        assert_eq!(run(basename, &["basename", "/a/b/c.txt"], b"").1, "c.txt\n");
        assert_eq!(run(basename, &["basename", "/a/b/c.txt", ".txt"], b"").1, "c\n");
        assert_eq!(run(basename, &["basename", "a/b/"], b"").1, "b\n");
        assert_eq!(run(basename, &["basename", "/"], b"").1, "/\n");
        assert_eq!(run(basename, &["basename", ".txt", ".txt"], b"").1, ".txt\n");
        assert_eq!(run(basename, &["basename", "-a", "x/y", "z"], b"").1, "y\nz\n");
        assert_eq!(run(basename, &["basename", "-s", ".c", "a.c", "b.c"], b"").1, "a\nb\n");
        assert_eq!(run(basename, &["basename", "C:\\dir\\f.rs"], b"").1, "f.rs\n");
        assert_eq!(run(basename, &["basename"], b"").0, 1);
        for (i, o) in [
            ("a/b", "a"),
            ("a", "."),
            ("/a", "/"),
            ("/", "/"),
            ("a/b/", "a"),
            ("a//b//", "a"),
            ("C:/x", "C:/"),
            ("C:/", "C:/"),
            ("C:\\x\\y", "C:\\x"),
            ("//", "//"),
            ("", "."),
            ("../x", ".."),
        ] {
            assert_eq!(dir_of(i), o, "dirname {i}");
        }
        assert_eq!(run(dirname, &["dirname", "a/b", "c"], b"").1, "a\n.\n");
    }

    #[test]
    fn pwd_realpath() {
        let t = TempDir::new("paths");
        t.write("d/f", b"x");
        let r = run_in(pwd, &["pwd"], b"", t.path());
        assert_eq!(r.out(), format!("{}\n", qcore::display_path(t.path())));
        let base = canonicalize(t.path(), ".", Canon::Existing, true).unwrap();
        let r = run_in(realpath, &["realpath", "d/f", "d/../d/./f"], b"", t.path());
        assert_eq!(r.out(), format!("{base}/d/f\n{base}/d/f\n"));
        let r = run_in(realpath, &["realpath", "nope/x"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("No such file or directory"));
        let r = run_in(realpath, &["realpath", "-m", "nope/x"], b"", t.path());
        assert_eq!(r.out(), format!("{base}/nope/x\n"));
        let r = run_in(realpath, &["realpath", "newfile"], b"", t.path());
        assert_eq!(r.out(), format!("{base}/newfile\n"));
        let r = run_in(realpath, &["realpath", "-e", "newfile"], b"", t.path());
        assert_eq!(r.code, 1);
        let r = run_in(realpath, &["realpath", "--relative-to=d", "d/f", "."], b"", t.path());
        assert_eq!(r.out(), "f\n..\n");
        crate::win::create_junction(&t.join("j"), &t.join("d")).unwrap();
        let r = run_in(realpath, &["realpath", "j/f"], b"", t.path());
        assert_eq!(r.out(), format!("{base}/d/f\n"));
        let r = run_in(realpath, &["realpath", "-s", "j/f"], b"", t.path());
        assert!(r.out().ends_with("/j/f\n"));
        let r = run_in(readlink, &["readlink", "j"], b"", t.path());
        assert!(r.out().trim_end().ends_with("/d"), "{}", r.out());
        assert_eq!(run_in(readlink, &["readlink", "d/f"], b"", t.path()).code, 1);
        let r = run_in(readlink, &["readlink", "-f", "j/f"], b"", t.path());
        assert_eq!(r.out(), format!("{base}/d/f\n"));
        let r = run_in(readlink, &["readlink", "-n", "-f", "j"], b"", t.path());
        assert_eq!(r.out(), format!("{base}/d"));
    }

    #[test]
    fn mktemp_cases() {
        let t = TempDir::new("mktemp");
        let r = run_in(mktemp, &["mktemp", "fooXXXXXX"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        let name = r.out().trim_end().to_string();
        assert!(name.starts_with("foo") && name.len() == 9, "{name}");
        assert!(t.join(&name).is_file());
        let r = run_in(mktemp, &["mktemp", "-d", "-p", ".", "dXXX"], b"", t.path());
        let name = r.out().trim_end().to_string();
        assert!(name.starts_with("./d"), "{name}");
        assert!(t.join(&name).is_dir());
        let r = run_in(mktemp, &["mktemp", "--suffix=.txt", "sXXXX"], b"", t.path());
        assert!(r.out().trim_end().ends_with(".txt"));
        let r = run_in(mktemp, &["mktemp", "aXX"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("too few X's"));
        let r = run_full(mktemp, &["mktemp"], b"", t.path(), &[("TMPDIR", &qcore::display_path(t.path()))], &qcore::NullHost);
        let p = r.out().trim_end().to_string();
        assert!(p.contains("/tmp.") && Path::new(&p).is_file(), "{p}");
        let r = run_full(mktemp, &["mktemp", "-u", "-t", "zzXXXXXX"], b"", t.path(), &[("TMPDIR", &qcore::display_path(t.path()))], &qcore::NullHost);
        assert!(!Path::new(r.out().trim_end()).exists());
    }

    #[test]
    fn which_cases() {
        let t = TempDir::new("which");
        t.write("bin1/tool.exe", b"MZ");
        t.write("bin2/tool.exe", b"MZ");
        t.write("bin2/script", b"#!/bin/sh\n");
        t.write("bin2/data", b"plain");
        let p1 = qcore::display_path(&t.join("bin1"));
        let p2 = qcore::display_path(&t.join("bin2"));
        let path = format!("{p1};{p2}");
        let env = [("PATH", path.as_str())];
        let r = run_full(which, &["which", "tool"], b"", t.path(), &env, &qcore::NullHost);
        assert_eq!(r.out(), format!("{p1}/tool.exe\n"));
        let r = run_full(which, &["which", "-a", "tool"], b"", t.path(), &env, &qcore::NullHost);
        assert_eq!(r.out(), format!("{p1}/tool.exe\n{p2}/tool.exe\n"));
        let r = run_full(which, &["which", "script", "data"], b"", t.path(), &env, &qcore::NullHost);
        assert_eq!(r.code, 1);
        assert_eq!(r.out(), format!("{p2}/script\n"));
        assert!(r.err.contains("no data in"));
        assert_eq!(split_path_list("/usr/bin:/c/x:C:/Windows"), vec!["/usr/bin", "/c/x", "C:/Windows"]);
        assert_eq!(split_path_list("C:\\a;D:\\b"), vec!["C:\\a", "D:\\b"]);
    }
}
