//! File-manipulating applets: cp mv rm mkdir rmdir touch ln chmod chown
//! chgrp install truncate link unlink.

use std::fs::{self, Metadata};
use std::io::{self, BufWriter, Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use crate::common::{self, Ctx, Getopt, HELP, HasArg, LongOpt, VERSION_OPT, lo, squote};
use crate::meta;
use crate::win;

pub const APPLETS: &[(&str, crate::common::Applet)] = &[
    ("cp", cp),
    ("mv", mv),
    ("rm", rm),
    ("mkdir", mkdir),
    ("rmdir", rmdir),
    ("touch", touch),
    ("ln", ln),
    ("chmod", chmod),
    ("chown", chown),
    ("chgrp", chgrp),
    ("install", install),
    ("truncate", truncate),
    ("link", link),
    ("unlink", unlink),
];

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn emsg(e: &io::Error) -> String {
    qcore::strerror(e)
}

/// Ask a yes/no question on stderr, answer from stdin.
fn prompt(stdin: &mut dyn Read, stderr: &mut dyn Write, msg: &str) -> bool {
    let _ = stderr.write_all(msg.as_bytes());
    let _ = stderr.flush();
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    while let Ok(1) = stdin.read(&mut b) {
        if b[0] == b'\n' {
            break;
        }
        line.push(b[0]);
    }
    matches!(line.iter().find(|c| !c.is_ascii_whitespace()), Some(b'y' | b'Y'))
}

/// True for a directory symlink/junction (removed with RemoveDirectory).
fn is_dir_link(md: &Metadata) -> bool {
    md.file_type().is_symlink() && md.file_attributes() & win::FILE_ATTRIBUTE_DIRECTORY != 0
}

/// Real directory (not a link).
fn is_real_dir(md: &Metadata) -> bool {
    md.is_dir() && !md.file_type().is_symlink()
}

/// Delete a non-directory (file or link), clearing READONLY if needed.
fn remove_nondir(p: &Path, md: Option<&Metadata>) -> io::Result<()> {
    let dirlink = md.map(is_dir_link).unwrap_or(false);
    let del = |p: &Path| if dirlink { fs::remove_dir(p) } else { fs::remove_file(p) };
    match del(p) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            if meta::clear_readonly(p).is_ok() {
                del(p)
            } else {
                Err(e)
            }
        }
        r => r,
    }
}

/// Remove an (empty) directory, retrying briefly on transient failures
/// (virus scanners / indexers holding handles) and clearing READONLY.
fn remove_dir_retry(p: &Path) -> io::Result<()> {
    let mut attempt = 0;
    loop {
        match fs::remove_dir(p) {
            Ok(()) => return Ok(()),
            Err(e) if attempt < 4 && matches!(e.kind(), io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::PermissionDenied) => {
                if e.kind() == io::ErrorKind::PermissionDenied {
                    let _ = meta::clear_readonly(p);
                } else if fs::read_dir(p).map(|mut r| r.next().is_some()).unwrap_or(true) {
                    return Err(e);
                }
                std::thread::sleep(std::time::Duration::from_millis(1 + attempt * 3));
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Files up to this size are copied with a single read + write.
const SMALL_COPY: u64 = 4 << 20;

/// Copy a small regular file; with `preserve` the times are set through the
/// same handle. The read-only attribute follows the source (like mode bits).
fn small_copy(src: &Path, dst: &Path, md: &Metadata, preserve: bool) -> io::Result<u64> {
    let data = fs::read(src)?;
    let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).open(dst)?;
    f.write_all(&data)?;
    if preserve {
        let mut t = fs::FileTimes::new();
        if let Ok(a) = md.accessed() {
            t = t.set_accessed(a);
        }
        if let Ok(m) = md.modified() {
            t = t.set_modified(m);
        }
        f.set_times(t)?;
    }
    if md.permissions().readonly() {
        let mut p = f.metadata()?.permissions();
        p.set_readonly(true);
        f.set_permissions(p)?;
    }
    Ok(data.len() as u64)
}

/// Run `f` over `items` on several threads (keeps result order).
fn parallel_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(16);
    if items.len() < 64 || threads < 2 {
        return items.iter().map(&f).collect();
    }
    let next = AtomicUsize::new(0);
    let mut parts: Vec<Vec<(usize, R)>> = Vec::new();
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| {
                    let mut v = Vec::new();
                    loop {
                        let st = next.fetch_add(16, Ordering::Relaxed);
                        if st >= items.len() {
                            break;
                        }
                        for (k, it) in items[st..(st + 16).min(items.len())].iter().enumerate() {
                            v.push((st + k, f(it)));
                        }
                    }
                    v
                })
            })
            .collect();
        for h in hs {
            if let Ok(v) = h.join() {
                parts.push(v);
            }
        }
    });
    let mut all: Vec<(usize, R)> = parts.into_iter().flatten().collect();
    all.sort_by_key(|x| x.0);
    all.into_iter().map(|x| x.1).collect()
}

/// Set access/modification times (works on directories and read-only
/// files).
pub fn set_file_times(p: &Path, atime: Option<SystemTime>, mtime: Option<SystemTime>, follow: bool) -> io::Result<()> {
    let mut flags = win::FILE_FLAG_BACKUP_SEMANTICS;
    if !follow {
        flags |= win::FILE_FLAG_OPEN_REPARSE_POINT;
    }
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    let f = fs::OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(flags).open(p)?;
    let mut t = fs::FileTimes::new();
    if let Some(a) = atime {
        t = t.set_accessed(a);
    }
    if let Some(m) = mtime {
        t = t.set_modified(m);
    }
    f.set_times(t)
}

/// Lexically normalised absolute form (for containment checks).
fn norm_abs(cwd: &Path, s: &str) -> String {
    qcore::normalize(&qcore::display_path(&qcore::resolve(cwd, s))).to_ascii_lowercase()
}

/// Is `inner` equal to or below `outer` (both normalised)?
fn is_within(inner: &str, outer: &str) -> bool {
    inner == outer || (inner.starts_with(outer) && (outer.ends_with('/') || inner.as_bytes().get(outer.len()) == Some(&b'/')))
}

fn is_root_path(norm: &str) -> bool {
    let (root, rest) = qcore::split_root(norm);
    !root.is_empty() && rest.is_empty()
}

fn sys_now() -> SystemTime {
    qcore::file_time_now()
}

/// Windows link-target text for a POSIX-ish target spelling.
/// Create a symbolic link with the Windows fallbacks (junction / copy).
/// Returns an optional warning.
pub fn make_symlink(cwd: &Path, target: &str, link: &Path) -> Result<Option<String>, io::Error> {
    let parent = link.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| cwd.to_path_buf());
    let resolved = if qcore::is_absolute(target) { qcore::resolve(cwd, target) } else { qcore::join_name(&parent, target) };
    let tmd = fs::metadata(&resolved).ok();
    let is_dir = tmd.as_ref().map(|m| m.is_dir()).unwrap_or(false);
    let text = qcore::link_text(target);
    match win::create_symlink(link, std::ffi::OsStr::new(&text), is_dir) {
        Ok(()) => Ok(None),
        Err(e) => {
            let Some(tmd) = tmd else { return Err(e) };
            let why = emsg(&e);
            let disp = qcore::display_path(link);
            if tmd.is_dir() {
                let abs = fs::canonicalize(&resolved).unwrap_or(resolved.clone());
                if win::create_junction(link, &abs).is_ok() {
                    return Ok(Some(format!("warning: cannot create symbolic link '{disp}' ({why}); created a junction instead")));
                }
                if parent.canonicalize().is_ok_and(|p| p.starts_with(&abs)) {
                    return Err(e); // it would be copied into itself
                }
                copy_tree_simple(&resolved, link)?;
                Ok(Some(format!("warning: cannot create symbolic link '{disp}' ({why}); copied the directory instead")))
            } else {
                fs::copy(&resolved, link)?;
                Ok(Some(format!("warning: cannot create symbolic link '{disp}' ({why}); copied the file instead")))
            }
        }
    }
}

/// Plain recursive copy preserving times; links are recreated (or copied).
fn copy_tree_simple(src: &Path, dst: &Path) -> io::Result<()> {
    let md = fs::symlink_metadata(src)?;
    if md.file_type().is_symlink() {
        if let Ok(t) = fs::read_link(src) {
            let ts = t.to_string_lossy().to_string();
            if win::create_symlink(dst, t.as_os_str(), is_dir_link(&md)).is_ok() {
                return Ok(());
            }
            let _ = ts;
        }
        let fmd = fs::metadata(src)?;
        if fmd.is_dir() {
            return copy_tree_simple_dir(src, dst, &fmd);
        }
        fs::copy(src, dst)?;
        return Ok(());
    }
    if md.is_dir() {
        return copy_tree_simple_dir(src, dst, &md);
    }
    fs::copy(src, dst)?;
    Ok(())
}

fn copy_tree_simple_dir(src: &Path, dst: &Path, md: &Metadata) -> io::Result<()> {
    match fs::create_dir(dst) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dst.is_dir() => {}
        Err(e) => return Err(e),
    }
    for e in fs::read_dir(src)? {
        let e = e?;
        copy_tree_simple(&e.path(), &dst.join(e.file_name()))?;
    }
    let _ = set_file_times(dst, md.accessed().ok(), md.modified().ok(), true);
    Ok(())
}

// ---------------------------------------------------------------------------
// rm
// ---------------------------------------------------------------------------

struct RmOpts {
    force: bool,
    interactive: bool,
    recursive: bool,
    dir: bool,
    verbose: bool,
    preserve_root: bool,
}

struct Tree {
    /// (path, display, metadata-is-dirlink)
    leaves: Vec<(PathBuf, String, bool)>,
    /// post-order directories
    dirs: Vec<(PathBuf, String)>,
}

fn collect_tree(p: &Path, disp: &str, t: &mut Tree, errs: &mut Vec<String>) -> bool {
    if qcore::interrupted() {
        return false;
    }
    match fs::read_dir(p) {
        Ok(rd) => {
            for e in rd {
                let e = match e {
                    Ok(e) => e,
                    Err(er) => {
                        errs.push(format!("cannot remove {}: {}", squote(disp), emsg(&er)));
                        continue;
                    }
                };
                let name = e.file_name();
                let name = name.to_string_lossy();
                let cp = e.path();
                let cd = common::join_disp(disp, &name);
                let ft = e.file_type();
                match ft {
                    Ok(ft) if ft.is_symlink() => {
                        let dl = e.metadata().map(|m| is_dir_link(&m)).unwrap_or(false);
                        t.leaves.push((cp, cd, dl));
                    }
                    Ok(ft) if ft.is_dir() => {
                        if !collect_tree(&cp, &cd, t, errs) {
                            return false;
                        }
                    }
                    _ => t.leaves.push((cp, cd, false)),
                }
            }
        }
        Err(e) => errs.push(format!("cannot remove {}: {}", squote(disp), emsg(&e))),
    }
    t.dirs.push((p.to_path_buf(), disp.to_string()));
    true
}

/// Fast recursive delete: collect, delete leaves in parallel, then dirs.
fn rm_tree_fast(p: &Path, disp: &str, errs: &mut Vec<String>) -> bool {
    let mut t = Tree { leaves: Vec::new(), dirs: Vec::new() };
    if !collect_tree(p, disp, &mut t, errs) {
        return false;
    }
    let res = parallel_map(&t.leaves, |(lp, ld, dl)| {
        let r = if *dl {
            fs::remove_dir(lp).or_else(|_| remove_nondir(lp, None))
        } else {
            remove_nondir(lp, None)
        };
        r.err().map(|e| format!("cannot remove {}: {}", squote(ld), emsg(&e)))
    });
    let mut ok = true;
    for r in res.into_iter().flatten() {
        errs.push(r);
        ok = false;
    }
    for (dp, dd) in &t.dirs {
        if let Err(e) = remove_dir_retry(dp) {
            errs.push(format!("cannot remove {}: {}", squote(dd), emsg(&e)));
            ok = false;
        }
    }
    ok
}

struct RmIo<'x> {
    out: &'x mut dyn Write,
    err: &'x mut dyn Write,
    inp: &'x mut dyn Read,
    tty: bool,
}

fn file_kind(md: &Metadata) -> &'static str {
    if md.file_type().is_symlink() {
        "symbolic link"
    } else if md.is_dir() {
        "directory"
    } else if md.len() == 0 {
        "regular empty file"
    } else {
        "regular file"
    }
}

/// Sequential recursive delete with prompts / verbose output.
fn rm_tree_seq(p: &Path, disp: &str, o: &RmOpts, io: &mut RmIo) -> bool {
    if o.interactive && !prompt(io.inp, io.err, &format!("rm: descend into directory {}? ", squote(disp))) {
        return false;
    }
    let mut ok = true;
    match fs::read_dir(p) {
        Ok(rd) => {
            for e in rd.flatten() {
                if qcore::interrupted() {
                    return false;
                }
                let name = e.file_name();
                let cp = e.path();
                let cd = common::join_disp(disp, &name.to_string_lossy());
                let Ok(md) = fs::symlink_metadata(&cp) else { continue };
                if is_real_dir(&md) {
                    ok &= rm_tree_seq(&cp, &cd, o, io);
                } else {
                    ok &= rm_one_nondir(&cp, &cd, &md, o, io);
                }
            }
        }
        Err(e) => {
            common::err(io.err, "rm", format!("cannot remove {}: {}", squote(disp), emsg(&e)));
            return false;
        }
    }
    if o.interactive && !prompt(io.inp, io.err, &format!("rm: remove directory {}? ", squote(disp))) {
        return false;
    }
    match remove_dir_retry(p) {
        Ok(()) => {
            if o.verbose {
                let _ = writeln!(io.out, "removed directory {}", squote(disp));
            }
            ok
        }
        Err(e) => {
            common::err(io.err, "rm", format!("cannot remove {}: {}", squote(disp), emsg(&e)));
            false
        }
    }
}

fn rm_one_nondir(p: &Path, disp: &str, md: &Metadata, o: &RmOpts, io: &mut RmIo) -> bool {
    let ro = meta::is_readonly_attr(md) && !md.file_type().is_symlink();
    if o.interactive || (ro && !o.force && io.tty) {
        let wp = if ro { "write-protected " } else { "" };
        if !prompt(io.inp, io.err, &format!("rm: remove {wp}{} {}? ", file_kind(md), squote(disp))) {
            return true;
        }
    }
    match remove_nondir(p, Some(md)) {
        Ok(()) => {
            if o.verbose {
                let _ = writeln!(io.out, "removed {}", squote(disp));
            }
            true
        }
        Err(e) => {
            common::err(io.err, "rm", format!("cannot remove {}: {}", squote(disp), emsg(&e)));
            false
        }
    }
}

const RM_HELP: &str = "Usage: rm [OPTION]... [FILE]...\n\
Remove (unlink) the FILE(s).\n\n\
  -f, --force           ignore nonexistent files and arguments, never prompt\n\
  -i                    prompt before every removal\n\
  -I                    prompt once before removing more than three files, or when removing recursively\n\
  -r, -R, --recursive   remove directories and their contents recursively\n\
  -d, --dir             remove empty directories\n\
  -v, --verbose         explain what is being done\n\
      --no-preserve-root  do not treat '/' specially\n";

/// `rm [-rRfivdI] FILE...`
pub fn rm(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("force", HasArg::No, 'f'),
        lo("recursive", HasArg::No, 'r'),
        lo("dir", HasArg::No, 'd'),
        lo("verbose", HasArg::No, 'v'),
        lo("interactive", HasArg::Opt, '\u{E001}'),
        lo("no-preserve-root", HasArg::No, '\u{E002}'),
        lo("preserve-root", HasArg::Opt, '\u{E003}'),
        lo("one-file-system", HasArg::No, '\u{E004}'),
    ];
    let mut o = RmOpts { force: false, interactive: false, recursive: false, dir: false, verbose: false, preserve_root: true };
    let mut once = false;
    let mut g = Getopt::new(args, "fiIrRdv", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('f', _)) => {
                o.force = true;
                o.interactive = false;
                once = false;
            }
            Ok(('i', _)) => {
                o.interactive = true;
                o.force = false;
            }
            Ok(('I', _)) => {
                once = true;
                o.interactive = false;
            }
            Ok(('r' | 'R', _)) => o.recursive = true,
            Ok(('d', _)) => o.dir = true,
            Ok(('v', _)) => o.verbose = true,
            Ok(('\u{E001}', v)) => match v.as_deref() {
                None | Some("always") | Some("yes") => o.interactive = true,
                Some("once") => once = true,
                Some("never") | Some("no") | Some("none") => o.interactive = false,
                Some(x) => {
                    common::usage_err(ctx.stderr, "rm", format!("invalid argument {} for '--interactive'", squote(x)));
                    return 1;
                }
            },
            Ok(('\u{E002}', _)) => o.preserve_root = false,
            Ok(('\u{E003}', _)) => o.preserve_root = true,
            Ok((HELP, _)) => return common::help(ctx.stdout, RM_HELP),
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "rm"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "rm", e);
                return 1;
            }
        }
    }
    let ops = g.operands();
    if ops.is_empty() {
        if o.force {
            return 0;
        }
        common::usage_err(ctx.stderr, "rm", "missing operand");
        return 1;
    }
    if once && (ops.len() > 3 || o.recursive) {
        let msg = if o.recursive {
            format!("rm: remove {} argument{} recursively? ", ops.len(), if ops.len() == 1 { "" } else { "s" })
        } else {
            format!("rm: remove {} arguments? ", ops.len())
        };
        if !prompt(&mut *ctx.stdin, &mut *ctx.stderr, &msg) {
            return 0;
        }
    }
    let cwd = ctx.cwd;
    let tty = ctx.stdin_tty;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(common::BUF), &mut *ctx.stdout);
    let mut io = RmIo { out: &mut out, err: &mut *ctx.stderr, inp: &mut *ctx.stdin, tty };
    let mut status = 0;
    for op in &ops {
        if qcore::interrupted() {
            return 130;
        }
        let base = common::base_name(op);
        if base == "." || base == ".." {
            common::err(io.err, "rm", format!("refusing to remove '.' or '..' directory: skipping {}", squote(op)));
            status = 1;
            continue;
        }
        let p = qcore::resolve(cwd, op);
        let md = match fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) => {
                if !(o.force && qcore::is_not_found(&e)) {
                    common::err(io.err, "rm", format!("cannot remove {}: {}", squote(op), emsg(&e)));
                    status = 1;
                }
                continue;
            }
        };
        if is_real_dir(&md) {
            if o.recursive {
                if o.preserve_root && is_root_path(&qcore::normalize(&qcore::display_path(&p))) {
                    common::err(io.err, "rm", format!("it is dangerous to operate recursively on {}", squote(op)));
                    common::err(io.err, "rm", "use --no-preserve-root to override this failsafe");
                    status = 1;
                    continue;
                }
                let ok = if o.interactive || o.verbose {
                    rm_tree_seq(&p, op, &o, &mut io)
                } else {
                    let mut errs = Vec::new();
                    let ok = rm_tree_fast(&p, op, &mut errs);
                    for e in errs {
                        common::err(io.err, "rm", e);
                    }
                    if qcore::interrupted() {
                        return 130;
                    }
                    ok
                };
                if !ok {
                    status = 1;
                }
            } else if o.dir {
                if o.interactive && !prompt(io.inp, io.err, &format!("rm: remove directory {}? ", squote(op))) {
                    continue;
                }
                match remove_dir_retry(&p) {
                    Ok(()) => {
                        if o.verbose {
                            let _ = writeln!(io.out, "removed directory {}", squote(op));
                        }
                    }
                    Err(e) => {
                        common::err(io.err, "rm", format!("cannot remove {}: {}", squote(op), emsg(&e)));
                        status = 1;
                    }
                }
            } else {
                common::err(io.err, "rm", format!("cannot remove {}: Is a directory", squote(op)));
                status = 1;
            }
        } else if !rm_one_nondir(&p, op, &md, &o, &mut io) {
            status = 1;
        }
    }
    drop(io);
    if let Err(e) = out.flush() {
        return common::write_failed(ctx.stderr, "rm", &e);
    }
    status
}

// ---------------------------------------------------------------------------
// cp engine
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Deref {
    Never,
    Always,
    CmdLine,
}

#[derive(Clone)]
struct CpOpts {
    prog: &'static str,
    recursive: bool,
    deref: Deref,
    preserve: bool,
    force: bool,
    interactive: bool,
    no_clobber: bool,
    update: bool,
    verbose: bool,
    link: bool,
    symlink: bool,
    remove_dest: bool,
    /// install: always replace the destination and set this read-only state.
    /// install: the mode to give each file.
    install_mode: Option<u32>,
}

struct Job {
    src: PathBuf,
    dst: PathBuf,
    sd: String,
    dd: String,
    md: Metadata,
}

struct Copier<'x> {
    o: CpOpts,
    cwd: &'x Path,
    out: &'x mut dyn Write,
    err: &'x mut dyn Write,
    inp: &'x mut dyn Read,
    status: i32,
}

impl Copier<'_> {
    fn error(&mut self, msg: String) {
        common::err(self.err, self.o.prog, msg);
        self.status = 1;
    }

    /// Copy one regular file (or special source). Returns Err(message).
    fn copy_file(o: &CpOpts, j: &Job) -> Result<Option<String>, String> {
        let dmd = fs::symlink_metadata(&j.dst).ok();
        if let Some(dmd) = &dmd {
            if meta::same_file(&j.src, &j.dst) {
                return Err(format!("{} and {} are the same file", squote(&j.sd), squote(&j.dd)));
            }
            if o.no_clobber {
                return Ok(None);
            }
            if o.update && meta::mtime(dmd) >= meta::mtime(&j.md) {
                return Ok(None);
            }
            if is_real_dir(dmd) {
                return Err(format!("cannot overwrite directory {} with non-directory", squote(&j.dd)));
            }
            if o.remove_dest || o.install_mode.is_some() || o.link || o.symlink || dmd.file_type().is_symlink() {
                if let Err(e) = remove_nondir(&j.dst, Some(dmd)) {
                    return Err(format!("cannot remove {}: {}", squote(&j.dd), emsg(&e)));
                }
            }
        }
        if o.link {
            return match fs::hard_link(&j.src, &j.dst) {
                Ok(()) => Ok(o.verbose.then(|| format!("{} -> {}", squote(&j.sd), squote(&j.dd)))),
                Err(e) => Err(format!("cannot create hard link {} to {}: {}", squote(&j.dd), squote(&j.sd), emsg(&e))),
            };
        }
        if o.symlink {
            return match win::create_symlink(&j.dst, std::ffi::OsStr::new(&qcore::link_text(&j.sd)), false) {
                Ok(()) => Ok(o.verbose.then(|| format!("{} -> {}", squote(&j.sd), squote(&j.dd)))),
                Err(e) => Err(format!("cannot create symbolic link {}: {}", squote(&j.dd), emsg(&e))),
            };
        }
        // Small regular files: plain read/write is much cheaper than
        // CopyFileExW and leaves mtime = now without an extra SetFileTime.
        let small = j.md.is_file() && j.md.len() <= SMALL_COPY;
        let do_copy = || if small { small_copy(&j.src, &j.dst, &j.md, o.preserve) } else { fs::copy(&j.src, &j.dst) };
        let r = do_copy();
        let r = match r {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && dmd.is_some() && o.force => {
                let _ = meta::clear_readonly(&j.dst);
                let _ = fs::remove_file(&j.dst);
                do_copy()
            }
            r => r,
        };
        if let Err(e) = r {
            if e.kind() == io::ErrorKind::NotFound && fs::metadata(&j.src).is_err() {
                return Err(format!("cannot stat {}: {}", squote(&j.sd), emsg(&e)));
            }
            return Err(format!("cannot create regular file {}: {}", squote(&j.dd), emsg(&e)));
        }
        // Modes: install's, else the source's stored mode for a new file
        // (as GNU cp gives a new file the source's mode) or with -p.
        let mode = o.install_mode.or_else(|| if dmd.is_none() || o.preserve { meta::stored_mode(&j.src) } else { None });
        if let Some(m) = mode {
            if let Ok(dm) = fs::metadata(&j.dst) {
                if let Err(e) = meta::set_mode(&j.dst, &dm, m) {
                    return Err(format!("cannot change permissions of {}: {}", squote(&j.dd), emsg(&e)));
                }
            }
        }
        if !small {
            let _ = if o.preserve {
                set_file_times(&j.dst, j.md.accessed().ok(), j.md.modified().ok(), true)
            } else {
                set_file_times(&j.dst, None, Some(sys_now()), true)
            };
        }
        Ok(o.verbose.then(|| format!("{} -> {}", squote(&j.sd), squote(&j.dd))))
    }

    fn run_job(&mut self, j: Job) {
        if self.o.interactive && fs::symlink_metadata(&j.dst).is_ok() {
            let q = format!("{}: overwrite {}? ", self.o.prog, squote(&j.dd));
            if !prompt(self.inp, self.err, &q) {
                return;
            }
        }
        match Self::copy_file(&self.o, &j) {
            Ok(Some(v)) => {
                let _ = writeln!(self.out, "{v}");
            }
            Ok(None) => {}
            Err(m) => self.error(m),
        }
    }

    fn run_jobs(&mut self, jobs: Vec<Job>) {
        if self.o.interactive || self.o.verbose || jobs.len() < 64 {
            for j in jobs {
                if qcore::interrupted() {
                    return;
                }
                self.run_job(j);
            }
            return;
        }
        let o = self.o.clone();
        let res = parallel_map(&jobs, |j| if qcore::interrupted() { Ok(None) } else { Self::copy_file(&o, j) });
        for r in res {
            if let Err(m) = r {
                self.error(m);
            }
        }
    }

    fn copy_symlink(&mut self, src: &Path, dst: &Path, sd: &str, dd: &str, md: &Metadata) {
        if let Ok(dmd) = fs::symlink_metadata(dst) {
            if self.o.no_clobber {
                return;
            }
            if self.o.force || self.o.remove_dest {
                let _ = remove_nondir(dst, Some(&dmd));
            } else {
                self.error(format!("cannot create symbolic link {}: File exists", squote(dd)));
                return;
            }
        }
        let target = match fs::read_link(src) {
            Ok(t) => t,
            Err(e) => {
                self.error(format!("cannot read symbolic link {}: {}", squote(sd), emsg(&e)));
                return;
            }
        };
        if win::create_symlink(dst, target.as_os_str(), is_dir_link(md)).is_err() {
            // Fall back to copying what it points to.
            if let Err(e) = copy_tree_simple(src, dst) {
                self.error(format!("cannot create symbolic link {}: {}", squote(dd), emsg(&e)));
                return;
            }
        }
        if self.o.verbose {
            let _ = writeln!(self.out, "{} -> {}", squote(sd), squote(dd));
        }
    }

    /// Copy `src` to exactly `dst` (any type).
    fn copy_any(&mut self, src: &Path, dst: &Path, sd: &str, dd: &str, top: bool) {
        if qcore::interrupted() {
            return;
        }
        let follow = match self.o.deref {
            Deref::Always => true,
            Deref::CmdLine => top,
            Deref::Never => false,
        };
        let md = if follow { fs::metadata(src) } else { fs::symlink_metadata(src) };
        let md = match md {
            Ok(m) => m,
            Err(e) => {
                self.error(format!("cannot stat {}: {}", squote(sd), emsg(&e)));
                return;
            }
        };
        if md.file_type().is_symlink() {
            self.copy_symlink(src, dst, sd, dd, &md);
            return;
        }
        if !md.is_dir() {
            let j = Job { src: src.to_path_buf(), dst: dst.to_path_buf(), sd: sd.to_string(), dd: dd.to_string(), md };
            self.run_job(j);
            return;
        }
        if !self.o.recursive {
            self.error(format!("-r not specified; omitting directory {}", squote(sd)));
            return;
        }
        let ns = norm_abs(self.cwd, &qcore::display_path(src));
        let nd = norm_abs(self.cwd, &qcore::display_path(dst));
        if is_within(&nd, &ns) {
            self.error(format!("cannot copy a directory, {}, into itself, {}", squote(sd), squote(dd)));
            return;
        }
        let mut jobs = Vec::new();
        let mut dirs = Vec::new();
        self.walk_dir(src, dst, sd, dd, &md, &mut jobs, &mut dirs);
        self.run_jobs(jobs);
        if self.o.preserve {
            for (d, m) in dirs.iter().rev() {
                let _ = set_file_times(d, m.accessed().ok(), m.modified().ok(), true);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_dir(&mut self, src: &Path, dst: &Path, sd: &str, dd: &str, md: &Metadata, jobs: &mut Vec<Job>, dirs: &mut Vec<(PathBuf, Metadata)>) {
        match fs::symlink_metadata(dst) {
            Ok(dmd) if dmd.is_dir() => {}
            Ok(_) => {
                self.error(format!("cannot overwrite non-directory {} with directory {}", squote(dd), squote(sd)));
                return;
            }
            Err(_) => {
                if let Err(e) = fs::create_dir(dst) {
                    self.error(format!("cannot create directory {}: {}", squote(dd), emsg(&e)));
                    return;
                }
                if self.o.verbose {
                    let _ = writeln!(self.out, "{} -> {}", squote(sd), squote(dd));
                }
            }
        }
        dirs.push((dst.to_path_buf(), md.clone()));
        let rd = match fs::read_dir(src) {
            Ok(r) => r,
            Err(e) => {
                self.error(format!("cannot access {}: {}", squote(sd), emsg(&e)));
                return;
            }
        };
        for e in rd.flatten() {
            if qcore::interrupted() {
                return;
            }
            let name = e.file_name();
            let n = name.to_string_lossy();
            let cs = e.path();
            let cdst = dst.join(&name);
            let csd = common::join_disp(sd, &n);
            let cdd = common::join_disp(dd, &n);
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() && self.o.deref != Deref::Always {
                if let Ok(m) = e.metadata() {
                    self.copy_symlink(&cs, &cdst, &csd, &cdd, &m);
                }
                continue;
            }
            let cmd = if ft.is_symlink() { fs::metadata(&cs) } else { e.metadata() };
            let Ok(cmd) = cmd else {
                self.error(format!("cannot stat {}: No such file or directory", squote(&csd)));
                continue;
            };
            if cmd.is_dir() {
                self.walk_dir(&cs, &cdst, &csd, &cdd, &cmd, jobs, dirs);
            } else {
                jobs.push(Job { src: cs, dst: cdst, sd: csd, dd: cdd, md: cmd });
            }
        }
    }
}

/// Resolve the (source, destination) pairs for cp/mv/ln-style operands.
/// Returns None after printing an error.
fn plan_targets(
    prog: &str,
    stderr: &mut dyn Write,
    cwd: &Path,
    ops: &[String],
    target_dir: Option<&str>,
    no_target: bool,
) -> Option<Vec<(String, PathBuf, String)>> {
    let into = |dir: &str, src: &str| -> (PathBuf, String) {
        let b = common::base_name(src);
        (qcore::resolve(cwd, dir).join(b), common::join_disp(dir, b))
    };
    if let Some(t) = target_dir {
        if !qcore::resolve(cwd, t).is_dir() {
            common::err(stderr, prog, format!("target {} is not a directory", squote(t)));
            return None;
        }
        if ops.is_empty() {
            common::usage_err(stderr, prog, "missing file operand");
            return None;
        }
        return Some(ops.iter().map(|s| {
            let (p, d) = into(t, s);
            (s.clone(), p, d)
        }).collect());
    }
    match ops.len() {
        0 => {
            common::usage_err(stderr, prog, "missing file operand");
            None
        }
        1 => {
            common::usage_err(stderr, prog, format!("missing destination file operand after {}", squote(&ops[0])));
            None
        }
        n => {
            let dst = &ops[n - 1];
            let dpath = qcore::resolve(cwd, dst);
            if no_target {
                if n > 2 {
                    common::usage_err(stderr, prog, format!("extra operand {}", squote(&ops[2])));
                    return None;
                }
                return Some(vec![(ops[0].clone(), dpath, dst.clone())]);
            }
            if dpath.is_dir() {
                return Some(ops[..n - 1].iter().map(|s| {
                    let (p, d) = into(dst, s);
                    (s.clone(), p, d)
                }).collect());
            }
            if n > 2 {
                common::err(stderr, prog, format!("target {} is not a directory", squote(dst)));
                return None;
            }
            Some(vec![(ops[0].clone(), dpath, dst.clone())])
        }
    }
}

const CP_HELP: &str = "Usage: cp [OPTION]... [-T] SOURCE DEST\n  or:  cp [OPTION]... SOURCE... DIRECTORY\n  or:  cp [OPTION]... -t DIRECTORY SOURCE...\n\
Copy SOURCE to DEST, or multiple SOURCE(s) to DIRECTORY.\n\n\
  -a, --archive        same as -dR --preserve=all\n\
  -d                   same as --no-dereference --preserve=links\n\
  -f, --force          if an existing destination file cannot be opened, remove it and try again\n\
  -i, --interactive    prompt before overwrite\n\
  -H                   follow command-line symbolic links in SOURCE\n\
  -l, --link           hard link files instead of copying\n\
  -L, --dereference    always follow symbolic links in SOURCE\n\
  -n, --no-clobber     do not overwrite an existing file\n\
  -P, --no-dereference never follow symbolic links in SOURCE\n\
  -p                   same as --preserve=mode,ownership,timestamps\n\
      --parents        use full source file name under DIRECTORY\n\
  -R, -r, --recursive  copy directories recursively\n\
  -s, --symbolic-link  make symbolic links instead of copying\n\
  -t, --target-directory=DIRECTORY  copy all SOURCE arguments into DIRECTORY\n\
  -T, --no-target-directory  treat DEST as a normal file\n\
  -u, --update         copy only when the SOURCE file is newer than the destination\n\
  -v, --verbose        explain what is being done\n";

/// `cp [OPTION]... SOURCE... DEST`
pub fn cp(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("archive", HasArg::No, 'a'),
        lo("force", HasArg::No, 'f'),
        lo("interactive", HasArg::No, 'i'),
        lo("link", HasArg::No, 'l'),
        lo("dereference", HasArg::No, 'L'),
        lo("no-clobber", HasArg::No, 'n'),
        lo("no-dereference", HasArg::No, 'P'),
        lo("recursive", HasArg::No, 'R'),
        lo("symbolic-link", HasArg::No, 's'),
        lo("target-directory", HasArg::Req, 't'),
        lo("no-target-directory", HasArg::No, 'T'),
        lo("update", HasArg::Opt, 'u'),
        lo("verbose", HasArg::No, 'v'),
        lo("parents", HasArg::No, '\u{E001}'),
        lo("preserve", HasArg::Opt, '\u{E002}'),
        lo("no-preserve", HasArg::Req, '\u{E003}'),
        lo("remove-destination", HasArg::No, '\u{E004}'),
        lo("backup", HasArg::Opt, '\u{E005}'),
        lo("sparse", HasArg::Req, '\u{E005}'),
        lo("reflink", HasArg::Opt, '\u{E005}'),
        lo("strip-trailing-slashes", HasArg::No, '\u{E005}'),
        lo("one-file-system", HasArg::No, 'x'),
        lo("suffix", HasArg::Req, 'S'),
        lo("attributes-only", HasArg::No, '\u{E005}'),
    ];
    let mut o = CpOpts {
        prog: "cp",
        recursive: false,
        deref: Deref::Always,
        preserve: false,
        force: false,
        interactive: false,
        no_clobber: false,
        update: false,
        verbose: false,
        link: false,
        symlink: false,
        remove_dest: false,
        install_mode: None,
    };
    let mut deref_set = false;
    let mut target: Option<String> = None;
    let mut no_target = false;
    let mut parents = false;
    let mut g = Getopt::new(args, "adfiHlLnPpRrst:TuvxbS:", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('a', _)) => {
                o.recursive = true;
                o.preserve = true;
                o.deref = Deref::Never;
                deref_set = true;
            }
            Ok(('d', _)) | Ok(('P', _)) => {
                o.deref = Deref::Never;
                deref_set = true;
            }
            Ok(('H', _)) => {
                o.deref = Deref::CmdLine;
                deref_set = true;
            }
            Ok(('L', _)) => {
                o.deref = Deref::Always;
                deref_set = true;
            }
            Ok(('f', _)) => o.force = true,
            Ok(('i', _)) => {
                o.interactive = true;
                o.no_clobber = false;
            }
            Ok(('n', _)) => {
                o.no_clobber = true;
                o.interactive = false;
            }
            Ok(('l', _)) => o.link = true,
            Ok(('s', _)) => o.symlink = true,
            Ok(('p', _)) => o.preserve = true,
            Ok(('R' | 'r', _)) => o.recursive = true,
            Ok(('t', v)) => target = v,
            Ok(('T', _)) => no_target = true,
            Ok(('u', v)) => o.update = !matches!(v.as_deref(), Some("all")),
            Ok(('v', _)) => o.verbose = true,
            Ok(('\u{E001}', _)) => parents = true,
            Ok(('\u{E002}', v)) => {
                if v.as_deref().map(|s| s.contains("timestamps") || s.contains("all")).unwrap_or(true) {
                    o.preserve = true;
                }
            }
            Ok(('\u{E003}', v)) => {
                if v.as_deref().map(|s| s.contains("timestamps") || s.contains("all")).unwrap_or(false) {
                    o.preserve = false;
                }
            }
            Ok(('\u{E004}', _)) => o.remove_dest = true,
            Ok((HELP, _)) => return common::help(ctx.stdout, CP_HELP),
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "cp"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "cp", e);
                return 1;
            }
        }
    }
    if !deref_set && o.recursive {
        o.deref = Deref::Never;
    }
    let ops = g.operands();
    let cwd = ctx.cwd;
    let plan = if parents {
        let (dir, srcs): (String, &[String]) = match &target {
            Some(t) => (t.clone(), &ops[..]),
            None => match ops.split_last() {
                Some((d, s)) if !s.is_empty() => (d.clone(), s),
                _ => {
                    common::usage_err(ctx.stderr, "cp", "missing destination file operand");
                    return 1;
                }
            },
        };
        if !qcore::resolve(cwd, &dir).is_dir() {
            common::err(ctx.stderr, "cp", "with --parents, the destination must be a directory");
            return 1;
        }
        let mut v = Vec::new();
        for s in srcs {
            let rel = s.trim_start_matches(['/', '\\']);
            let rel = if rel.len() >= 2 && rel.as_bytes()[1] == b':' { rel[2..].trim_start_matches(['/', '\\']) } else { rel };
            let dd = common::join_disp(&dir, rel);
            let dp = qcore::resolve(cwd, &dir).join(rel);
            if let Some(par) = dp.parent() {
                let _ = fs::create_dir_all(par);
            }
            v.push((s.clone(), dp, dd));
        }
        Some(v)
    } else {
        plan_targets("cp", ctx.stderr, cwd, &ops, target.as_deref(), no_target)
    };
    let Some(plan) = plan else { return 1 };
    let mut out = BufWriter::with_capacity(ctx.out_buffer(common::BUF), &mut *ctx.stdout);
    let mut c = Copier { o, cwd, out: &mut out, err: &mut *ctx.stderr, inp: &mut *ctx.stdin, status: 0 };
    for (sd, dst, dd) in plan {
        if qcore::interrupted() {
            return 130;
        }
        if qcore::special_dev(&dd) == Some(qcore::Dev::Clipboard) {
            let r = fs::read(qcore::resolve(cwd, &sd)).and_then(|d| qcore::clipboard::set(&String::from_utf8_lossy(&d)));
            if let Err(e) = r {
                c.error(format!("cannot copy {} to the clipboard: {}", squote(&sd), emsg(&e)));
            }
            continue;
        }
        if let Some(dev) = qcore::special_dev(&sd) {
            // e.g. `cp /dev/null file`
            let r = (|| -> io::Result<()> {
                let mut f = fs::File::create(&dst)?;
                if dev == qcore::Dev::Null {
                    return Ok(());
                }
                let mut sin: &[u8] = &[];
                let mut src = common::open_input(&mut sin, cwd, &sd)?;
                io::copy(&mut (&mut src).take(1 << 20), &mut f)?;
                Ok(())
            })();
            if let Err(e) = r {
                c.error(format!("cannot create regular file {}: {}", squote(&dd), emsg(&e)));
            }
            continue;
        }
        let src = qcore::resolve(cwd, &sd);
        c.copy_any(&src, &dst, &sd, &dd, true);
    }
    let st = c.status;
    drop(c);
    if let Err(e) = out.flush() {
        return common::write_failed(ctx.stderr, "cp", &e);
    }
    if qcore::interrupted() { 130 } else { st }
}

// ---------------------------------------------------------------------------
// mv
// ---------------------------------------------------------------------------

const MV_HELP: &str = "Usage: mv [OPTION]... [-T] SOURCE DEST\n  or:  mv [OPTION]... SOURCE... DIRECTORY\n  or:  mv [OPTION]... -t DIRECTORY SOURCE...\n\
Rename SOURCE to DEST, or move SOURCE(s) to DIRECTORY.\n\n\
  -f, --force            do not prompt before overwriting\n\
  -i, --interactive      prompt before overwrite\n\
  -n, --no-clobber       do not overwrite an existing file\n\
  -t, --target-directory=DIRECTORY  move all SOURCE arguments into DIRECTORY\n\
  -T, --no-target-directory  treat DEST as a normal file\n\
  -u, --update           move only when the SOURCE file is newer than the destination\n\
  -v, --verbose          explain what is being done\n";

fn dir_is_empty(p: &Path) -> bool {
    fs::read_dir(p).map(|mut r| r.next().is_none()).unwrap_or(false)
}

/// `mv [OPTION]... SOURCE... DEST`
pub fn mv(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("force", HasArg::No, 'f'),
        lo("interactive", HasArg::No, 'i'),
        lo("no-clobber", HasArg::No, 'n'),
        lo("target-directory", HasArg::Req, 't'),
        lo("no-target-directory", HasArg::No, 'T'),
        lo("update", HasArg::Opt, 'u'),
        lo("verbose", HasArg::No, 'v'),
        lo("backup", HasArg::Opt, '\u{E005}'),
        lo("strip-trailing-slashes", HasArg::No, '\u{E005}'),
        lo("suffix", HasArg::Req, 'S'),
        lo("no-copy", HasArg::No, '\u{E005}'),
    ];
    let (mut force, mut inter, mut noclob, mut update, mut verbose, mut no_target) = (false, false, false, false, false, false);
    let mut target = None;
    let mut g = Getopt::new(args, "fint:TuvbS:", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('f', _)) => {
                force = true;
                inter = false;
                noclob = false;
            }
            Ok(('i', _)) => {
                inter = true;
                noclob = false;
            }
            Ok(('n', _)) => {
                noclob = true;
                inter = false;
            }
            Ok(('t', v)) => target = v,
            Ok(('T', _)) => no_target = true,
            Ok(('u', _)) => update = true,
            Ok(('v', _)) => verbose = true,
            Ok((HELP, _)) => return common::help(ctx.stdout, MV_HELP),
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "mv"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "mv", e);
                return 1;
            }
        }
    }
    let _ = force;
    let ops = g.operands();
    let cwd = ctx.cwd;
    let Some(plan) = plan_targets("mv", ctx.stderr, cwd, &ops, target.as_deref(), no_target) else { return 1 };
    let mut out = BufWriter::with_capacity(ctx.out_buffer(common::BUF), &mut *ctx.stdout);
    let mut status = 0;
    for (sd, dst, dd) in plan {
        if qcore::interrupted() {
            return 130;
        }
        let src = qcore::resolve(cwd, &sd);
        let smd = match fs::symlink_metadata(&src) {
            Ok(m) => m,
            Err(e) => {
                common::err(ctx.stderr, "mv", format!("cannot stat {}: {}", squote(&sd), emsg(&e)));
                status = 1;
                continue;
            }
        };
        let case_only = sd != dd && norm_abs(cwd, &sd) == norm_abs(cwd, &dd);
        if let Ok(dmd) = fs::symlink_metadata(&dst) {
            if !case_only && meta::same_file(&src, &dst) && !smd.file_type().is_symlink() {
                common::err(ctx.stderr, "mv", format!("{} and {} are the same file", squote(&sd), squote(&dd)));
                status = 1;
                continue;
            }
            if !case_only {
                if noclob {
                    continue;
                }
                if update && meta::mtime(&dmd) >= meta::mtime(&smd) {
                    continue;
                }
                if inter && !prompt(&mut *ctx.stdin, &mut *ctx.stderr, &format!("mv: overwrite {}? ", squote(&dd))) {
                    continue;
                }
                if is_real_dir(&dmd) && !is_real_dir(&smd) {
                    common::err(ctx.stderr, "mv", format!("cannot overwrite directory {} with non-directory", squote(&dd)));
                    status = 1;
                    continue;
                }
                if !is_real_dir(&dmd) && is_real_dir(&smd) {
                    common::err(ctx.stderr, "mv", format!("cannot overwrite non-directory {} with directory {}", squote(&dd), squote(&sd)));
                    status = 1;
                    continue;
                }
            }
        }
        if is_real_dir(&smd) {
            let ns = norm_abs(cwd, &sd);
            let nd = norm_abs(cwd, &qcore::display_path(&dst));
            if nd != ns && is_within(&nd, &ns) {
                common::err(ctx.stderr, "mv", format!("cannot move {} to a subdirectory of itself, {}", squote(&sd), squote(&dd)));
                status = 1;
                continue;
            }
        }
        let mut r = fs::rename(&src, &dst);
        if let Err(e) = &r {
            if let Ok(dmd) = fs::symlink_metadata(&dst) {
                if is_real_dir(&dmd) && is_real_dir(&smd) && !case_only {
                    if dir_is_empty(&dst) {
                        let _ = fs::remove_dir(&dst);
                        r = fs::rename(&src, &dst);
                    } else {
                        r = Err(io::Error::new(io::ErrorKind::DirectoryNotEmpty, "Directory not empty"));
                    }
                } else if e.kind() == io::ErrorKind::PermissionDenied && meta::is_readonly_attr(&dmd) {
                    let _ = meta::clear_readonly(&dst);
                    r = fs::rename(&src, &dst);
                }
            }
        }
        if let Err(e) = &r {
            if e.raw_os_error() == Some(17) {
                // Different volume: copy then delete.
                let res = copy_tree_simple(&src, &dst).and_then(|_| {
                    if is_real_dir(&smd) {
                        let mut errs = Vec::new();
                        if rm_tree_fast(&src, &sd, &mut errs) {
                            Ok(())
                        } else {
                            Err(io::Error::other(errs.join("; ")))
                        }
                    } else {
                        remove_nondir(&src, Some(&smd))
                    }
                });
                r = res;
            }
        }
        match r {
            Ok(()) => {
                if verbose {
                    let _ = writeln!(out, "renamed {} -> {}", squote(&sd), squote(&dd));
                }
            }
            Err(e) => {
                common::err(ctx.stderr, "mv", format!("cannot move {} to {}: {}", squote(&sd), squote(&dd), emsg(&e)));
                status = 1;
            }
        }
    }
    if let Err(e) = out.flush() {
        return common::write_failed(ctx.stderr, "mv", &e);
    }
    status
}

// ---------------------------------------------------------------------------
// mkdir / rmdir
// ---------------------------------------------------------------------------

/// Display prefixes of a path: "a/b/c" → ["a", "a/b", "a/b/c"].
fn prefixes(s: &str) -> Vec<String> {
    let mut v = Vec::new();
    let b = s.as_bytes();
    let slashed = s.replace('\\', "/");
    let root_len = qcore::split_root(&slashed).0.len();
    for i in root_len.max(1)..b.len() {
        if (b[i] == b'/' || b[i] == b'\\') && b[i - 1] != b'/' && b[i - 1] != b'\\' {
            v.push(s[..i].to_string());
        }
    }
    let t = s.trim_end_matches(['/', '\\']);
    if !t.is_empty() && v.last().map(|l| l != t).unwrap_or(true) {
        v.push(t.to_string());
    }
    v
}

/// An octal mode: any number of digits (leading zeros: `00755`) up to 07777.
fn parse_octal_mode(m: &str) -> Option<u32> {
    if m.is_empty() || !m.bytes().all(|c| (b'0'..=b'7').contains(&c)) {
        return None;
    }
    u32::from_str_radix(m.trim_start_matches('0'), 8).ok().or(Some(0)).filter(|&v| v <= 0o7777)
}

/// `mkdir [-p] [-v] [-m MODE] DIR...`
pub fn mkdir(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[lo("parents", HasArg::No, 'p'), lo("verbose", HasArg::No, 'v'), lo("mode", HasArg::Req, 'm'), lo("context", HasArg::Opt, 'Z')];
    let (mut parents, mut verbose) = (false, false);
    let mut mode: Option<u32> = None;
    let mut g = Getopt::new(args, "pvm:Z", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('p', _)) => parents = true,
            Ok(('v', _)) => verbose = true,
            Ok(('m', Some(v))) => match parse_octal_mode(&v).or_else(|| apply_mode(&v, 0o777, true)) {
                Some(m) => mode = Some(m),
                None => {
                    common::err(ctx.stderr, "mkdir", format!("invalid mode {}", squote(&v)));
                    return 1;
                }
            },
            Ok((HELP, _)) => {
                return common::help(ctx.stdout, "Usage: mkdir [OPTION]... DIRECTORY...\nCreate the DIRECTORY(ies), if they do not already exist.\n\n  -m, --mode=MODE   set file mode\n  -p, --parents     no error if existing, make parent directories as needed\n  -v, --verbose     print a message for each created directory\n");
            }
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "mkdir"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "mkdir", e);
                return 1;
            }
        }
    }
    let ops = g.operands();
    if ops.is_empty() {
        common::usage_err(ctx.stderr, "mkdir", "missing operand");
        return 1;
    }
    let mut status = 0;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(8192), &mut *ctx.stdout);
    for op in &ops {
        if parents {
            for pre in prefixes(op) {
                let p = qcore::resolve(ctx.cwd, &pre);
                match fs::metadata(&p) {
                    Ok(m) if m.is_dir() => continue,
                    Ok(_) => {
                        common::err(ctx.stderr, "mkdir", format!("cannot create directory {}: File exists", squote(&pre)));
                        status = 1;
                        break;
                    }
                    Err(_) => {}
                }
                match fs::create_dir(&p) {
                    Ok(()) => {
                        if verbose {
                            let _ = writeln!(out, "mkdir: created directory {}", squote(&pre));
                        }
                        // -m applies to the directory named, not its parents.
                        if let (Some(m), true, Ok(md)) = (mode, pre.trim_end_matches(['/', '\\']) == op.trim_end_matches(['/', '\\']), fs::metadata(&p)) {
                            let _ = meta::set_mode(&p, &md, m);
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists && p.is_dir() => {}
                    Err(e) => {
                        common::err(ctx.stderr, "mkdir", format!("cannot create directory {}: {}", squote(&pre), emsg(&e)));
                        status = 1;
                        break;
                    }
                }
            }
        } else {
            let p = qcore::resolve(ctx.cwd, op);
            match fs::create_dir(&p) {
                Ok(()) => {
                    if verbose {
                        let _ = writeln!(out, "mkdir: created directory {}", squote(op));
                    }
                    if let (Some(m), Ok(md)) = (mode, fs::metadata(&p)) {
                        if let Err(e) = meta::set_mode(&p, &md, m) {
                            common::err(ctx.stderr, "mkdir", format!("cannot set permissions of {}: {}", squote(op), emsg(&e)));
                            status = 1;
                        }
                    }
                }
                Err(e) => {
                    common::err(ctx.stderr, "mkdir", format!("cannot create directory {}: {}", squote(op), emsg(&e)));
                    status = 1;
                }
            }
        }
    }
    let _ = out.flush();
    status
}

/// `rmdir [-p] [-v] [--ignore-fail-on-non-empty] DIR...`
pub fn rmdir(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("parents", HasArg::No, 'p'),
        lo("verbose", HasArg::No, 'v'),
        lo("ignore-fail-on-non-empty", HasArg::No, '\u{E001}'),
    ];
    let (mut parents, mut verbose, mut ignore) = (false, false, false);
    let mut g = Getopt::new(args, "pv", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('p', _)) => parents = true,
            Ok(('v', _)) => verbose = true,
            Ok(('\u{E001}', _)) => ignore = true,
            Ok((HELP, _)) => {
                return common::help(ctx.stdout, "Usage: rmdir [OPTION]... DIRECTORY...\nRemove the DIRECTORY(ies), if they are empty.\n\n      --ignore-fail-on-non-empty  ignore each failure caused by a non-empty directory\n  -p, --parents   remove DIRECTORY and its ancestors\n  -v, --verbose   output a diagnostic for every directory processed\n");
            }
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "rmdir"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "rmdir", e);
                return 1;
            }
        }
    }
    let ops = g.operands();
    if ops.is_empty() {
        common::usage_err(ctx.stderr, "rmdir", "missing operand");
        return 1;
    }
    let mut status = 0;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(8192), &mut *ctx.stdout);
    for op in &ops {
        let mut cur = op.trim_end_matches(['/', '\\']).to_string();
        if cur.is_empty() {
            cur = op.clone();
        }
        loop {
            if verbose {
                let _ = writeln!(out, "rmdir: removing directory, {}", squote(&cur));
            }
            let p = qcore::resolve(ctx.cwd, &cur);
            let r = match fs::symlink_metadata(&p) {
                Ok(m) if !m.is_dir() && !is_dir_link(&m) => Err(io::Error::new(io::ErrorKind::NotADirectory, "Not a directory")),
                Ok(_) => fs::remove_dir(&p),
                Err(e) => Err(e),
            };
            if let Err(e) = r {
                let nonempty = e.kind() == io::ErrorKind::DirectoryNotEmpty || e.raw_os_error() == Some(145);
                if !(ignore && nonempty) {
                    let m = if nonempty { "Directory not empty".to_string() } else { emsg(&e) };
                    common::err(ctx.stderr, "rmdir", format!("failed to remove {}: {m}", squote(&cur)));
                    status = 1;
                }
                break;
            }
            if !parents {
                break;
            }
            match cur.rfind(['/', '\\']) {
                Some(i) if i > 0 => {
                    cur = cur[..i].trim_end_matches(['/', '\\']).to_string();
                    if cur.is_empty() || cur.ends_with(':') {
                        break;
                    }
                }
                _ => break,
            }
        }
    }
    let _ = out.flush();
    status
}

// ---------------------------------------------------------------------------
// touch
// ---------------------------------------------------------------------------

/// Parse `[[CC]YY]MMDDhhmm[.ss]`.
fn parse_touch_stamp(s: &str, zone: &crate::time::Zone, now_year: i64) -> Option<i64> {
    let (main, secs) = match s.split_once('.') {
        Some((m, ss)) => (m, Some(ss)),
        None => (s, None),
    };
    if !main.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n = |a: &str| a.parse::<i64>().ok();
    let (y, rest) = match main.len() {
        8 => (now_year, main),
        10 => {
            let yy = n(&main[..2])?;
            (if yy < 69 { 2000 + yy } else { 1900 + yy }, &main[2..])
        }
        12 => (n(&main[..4])?, &main[4..]),
        _ => return None,
    };
    let (mo, d, h, mi) = (n(&rest[..2])?, n(&rest[2..4])?, n(&rest[4..6])?, n(&rest[6..8])?);
    let ss = match secs {
        Some(x) if x.len() == 2 => n(x)?,
        Some(_) => return None,
        None => 0,
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || ss > 61 {
        return None;
    }
    Some(crate::time::local_to_epoch(y, mo, d, h, mi, ss, zone))
}

/// `touch [-acm] [-d DATE | -r FILE | -t STAMP] FILE...`
pub fn touch(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("no-create", HasArg::No, 'c'),
        lo("date", HasArg::Req, 'd'),
        lo("reference", HasArg::Req, 'r'),
        lo("time", HasArg::Req, '\u{E001}'),
        lo("no-dereference", HasArg::No, 'h'),
    ];
    let (mut a_only, mut m_only, mut nocreate, mut nofollow) = (false, false, false, false);
    let zone = crate::time::zone_from_env(ctx.env);
    let now = crate::time::now();
    let mut stamp: Option<(SystemTime, SystemTime)> = None;
    let mut g = Getopt::new(args, "acd:fhmr:t:", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('a', _)) => a_only = true,
            Ok(('m', _)) => m_only = true,
            Ok(('c', _)) => nocreate = true,
            Ok(('h', _)) => nofollow = true,
            Ok(('d', Some(v))) => match crate::date::parse_datetime(&v, now, &zone) {
                Some((s, ns)) => {
                    let t = meta::unix_systime(s, ns);
                    stamp = Some((t, t));
                }
                None => {
                    common::err(ctx.stderr, "touch", format!("invalid date format {}", squote(&v)));
                    return 1;
                }
            },
            Ok(('t', Some(v))) => {
                let year = crate::time::to_tm(now.0, 0, &zone).year;
                match parse_touch_stamp(&v, &zone, year) {
                    Some(s) => {
                        let t = meta::unix_systime(s, 0);
                        stamp = Some((t, t));
                    }
                    None => {
                        common::err(ctx.stderr, "touch", format!("invalid date format {}", squote(&v)));
                        return 1;
                    }
                }
            }
            Ok(('r', Some(v))) => match fs::metadata(qcore::resolve(ctx.cwd, &v)) {
                Ok(m) => {
                    stamp = Some((m.accessed().unwrap_or(SystemTime::now()), m.modified().unwrap_or(SystemTime::now())));
                }
                Err(e) => {
                    common::err(ctx.stderr, "touch", format!("failed to get attributes of {}: {}", squote(&v), emsg(&e)));
                    return 1;
                }
            },
            Ok(('\u{E001}', Some(v))) => match v.as_str() {
                "atime" | "access" | "use" => a_only = true,
                "mtime" | "modify" => m_only = true,
                _ => {
                    common::usage_err(ctx.stderr, "touch", format!("invalid argument {} for '--time'", squote(&v)));
                    return 1;
                }
            },
            Ok((HELP, _)) => {
                return common::help(ctx.stdout, "Usage: touch [OPTION]... FILE...\nUpdate the access and modification times of each FILE to the current time.\n\n  -a   change only the access time\n  -c, --no-create   do not create any files\n  -d, --date=STRING   parse STRING and use it instead of current time\n  -h, --no-dereference   affect each symbolic link instead of any referenced file\n  -m   change only the modification time\n  -r, --reference=FILE   use this file's times instead of current time\n  -t STAMP   use [[CC]YY]MMDDhhmm[.ss] instead of current time\n      --time=WORD   change the specified time: access/atime/use or modify/mtime\n");
            }
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "touch"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "touch", e);
                return 1;
            }
        }
    }
    let ops = g.operands();
    if ops.is_empty() {
        common::usage_err(ctx.stderr, "touch", "missing file operand");
        return 1;
    }
    let (at, mt) = stamp.unwrap_or_else(|| {
        let t = sys_now();
        (t, t)
    });
    let (both_a, both_m) = if !a_only && !m_only { (true, true) } else { (a_only, m_only) };
    let mut status = 0;
    for op in &ops {
        if op == "-" || qcore::special_dev(op).is_some() {
            continue;
        }
        let p = qcore::resolve(ctx.cwd, op);
        let exists = if nofollow { fs::symlink_metadata(&p).is_ok() } else { fs::metadata(&p).is_ok() };
        if !exists {
            if nocreate {
                continue;
            }
            if let Err(e) = fs::OpenOptions::new().write(true).create(true).truncate(false).open(&p) {
                common::err(ctx.stderr, "touch", format!("cannot touch {}: {}", squote(op), emsg(&e)));
                status = 1;
                continue;
            }
            if stamp.is_none() {
                continue;
            }
        }
        if let Err(e) = set_file_times(&p, both_a.then_some(at), both_m.then_some(mt), !nofollow) {
            common::err(ctx.stderr, "touch", format!("setting times of {}: {}", squote(op), emsg(&e)));
            status = 1;
        }
    }
    status
}

// ---------------------------------------------------------------------------
// ln / link / unlink
// ---------------------------------------------------------------------------

/// Relative path from directory `from` to `to` (both absolute, '/'-form).
fn relative_path(from_dir: &str, to: &str) -> String {
    let f: Vec<&str> = from_dir.split('/').filter(|c| !c.is_empty()).collect();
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

const LN_HELP: &str = "Usage: ln [OPTION]... [-T] TARGET LINK_NAME\n  or:  ln [OPTION]... TARGET\n  or:  ln [OPTION]... TARGET... DIRECTORY\n  or:  ln [OPTION]... -t DIRECTORY TARGET...\n\
Create links (hard links by default, symbolic links with --symbolic).\n\n\
  -f, --force             remove existing destination files\n\
  -i, --interactive       prompt whether to remove destinations\n\
  -n, --no-dereference    treat LINK_NAME as a normal file if it is a symbolic link to a directory\n\
  -r, --relative          with -s, create links relative to link location\n\
  -s, --symbolic          make symbolic links instead of hard links\n\
  -t, --target-directory=DIRECTORY  specify the DIRECTORY in which to create the links\n\
  -T, --no-target-directory  treat LINK_NAME as a normal file always\n\
  -v, --verbose           print name of each linked file\n\
On Windows, symbolic links fall back to junctions (directories) or copies when they cannot be created.\n";

/// `ln [-sfnvrT] TARGET... [LINK|DIR]`
pub fn ln(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("force", HasArg::No, 'f'),
        lo("interactive", HasArg::No, 'i'),
        lo("no-dereference", HasArg::No, 'n'),
        lo("relative", HasArg::No, 'r'),
        lo("symbolic", HasArg::No, 's'),
        lo("target-directory", HasArg::Req, 't'),
        lo("no-target-directory", HasArg::No, 'T'),
        lo("verbose", HasArg::No, 'v'),
        lo("logical", HasArg::No, 'L'),
        lo("physical", HasArg::No, 'P'),
        lo("backup", HasArg::Opt, 'b'),
        lo("suffix", HasArg::Req, 'S'),
    ];
    let (mut force, mut inter, mut nodir, mut rel, mut sym, mut no_target, mut verbose) = (false, false, false, false, false, false, false);
    let mut target_dir: Option<String> = None;
    let mut g = Getopt::new(args, "finrst:TvLPbS:d", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('f', _)) => {
                force = true;
                inter = false;
            }
            Ok(('i', _)) => {
                inter = true;
                force = false;
            }
            Ok(('n', _)) => nodir = true,
            Ok(('r', _)) => rel = true,
            Ok(('s', _)) => sym = true,
            Ok(('t', v)) => target_dir = v,
            Ok(('T', _)) => no_target = true,
            Ok(('v', _)) => verbose = true,
            Ok((HELP, _)) => return common::help(ctx.stdout, LN_HELP),
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "ln"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "ln", e);
                return 1;
            }
        }
    }
    let ops = g.operands();
    let cwd = ctx.cwd;
    if ops.is_empty() {
        common::usage_err(ctx.stderr, "ln", "missing file operand");
        return 1;
    }
    let link_is_dir = |s: &str| -> bool {
        let p = qcore::resolve(cwd, s);
        if nodir {
            fs::symlink_metadata(&p).map(|m| is_real_dir(&m)).unwrap_or(false)
        } else {
            p.is_dir()
        }
    };
    let mut plan: Vec<(String, PathBuf, String)> = Vec::new();
    let into = |dir: &str, t: &str| {
        let b = common::base_name(t);
        (t.to_string(), qcore::resolve(cwd, dir).join(b), common::join_disp(dir, b))
    };
    if let Some(d) = &target_dir {
        if !qcore::resolve(cwd, d).is_dir() {
            common::err(ctx.stderr, "ln", format!("target {} is not a directory", squote(d)));
            return 1;
        }
        plan = ops.iter().map(|t| into(d, t)).collect();
    } else if ops.len() == 1 {
        plan.push(into(".", &ops[0]));
        plan[0].2 = common::base_name(&ops[0]).to_string();
    } else {
        let last = &ops[ops.len() - 1];
        if !no_target && link_is_dir(last) {
            plan = ops[..ops.len() - 1].iter().map(|t| into(last, t)).collect();
        } else if ops.len() > 2 {
            common::err(ctx.stderr, "ln", format!("target {} is not a directory", squote(last)));
            return 1;
        } else {
            plan.push((ops[0].clone(), qcore::resolve(cwd, last), last.clone()));
        }
    }
    let mut status = 0;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(8192), &mut *ctx.stdout);
    for (target, link, ld) in plan {
        let kind = if sym { "symbolic link" } else { "hard link" };
        if let Ok(lmd) = fs::symlink_metadata(&link) {
            if inter && !prompt(&mut *ctx.stdin, &mut *ctx.stderr, &format!("ln: replace {}? ", squote(&ld))) {
                continue;
            }
            if force || inter {
                if !sym && meta::same_file(&qcore::resolve(cwd, &target), &link) {
                    common::err(ctx.stderr, "ln", format!("{} and {} are the same file", squote(&target), squote(&ld)));
                    status = 1;
                    continue;
                }
                let r = if is_real_dir(&lmd) {
                    Err(io::Error::new(io::ErrorKind::IsADirectory, "Is a directory"))
                } else {
                    remove_nondir(&link, Some(&lmd))
                };
                if let Err(e) = r {
                    common::err(ctx.stderr, "ln", format!("cannot remove {}: {}", squote(&ld), emsg(&e)));
                    status = 1;
                    continue;
                }
            } else {
                common::err(ctx.stderr, "ln", format!("failed to create {kind} {}: File exists", squote(&ld)));
                status = 1;
                continue;
            }
        }
        if sym {
            let tgt = if rel {
                let abs_t = qcore::normalize(&qcore::display_path(&qcore::resolve(cwd, &target)));
                let abs_l = qcore::normalize(&qcore::display_path(&link));
                let dir = match abs_l.rfind('/') {
                    Some(i) => &abs_l[..i.max(1)],
                    None => ".",
                };
                relative_path(dir, &abs_t)
            } else {
                target.clone()
            };
            match make_symlink(cwd, &tgt, &link) {
                Ok(w) => {
                    if let Some(w) = w {
                        common::err(ctx.stderr, "ln", w);
                    }
                    if verbose {
                        let _ = writeln!(out, "{} -> {}", squote(&ld), squote(&tgt));
                    }
                }
                Err(e) => {
                    common::err(ctx.stderr, "ln", format!("failed to create symbolic link {}: {}", squote(&ld), emsg(&e)));
                    status = 1;
                }
            }
        } else {
            let tp = qcore::resolve(cwd, &target);
            match fs::metadata(&tp) {
                Err(e) => {
                    common::err(ctx.stderr, "ln", format!("failed to access {}: {}", squote(&target), emsg(&e)));
                    status = 1;
                    continue;
                }
                Ok(m) if m.is_dir() => {
                    common::err(ctx.stderr, "ln", format!("{}: hard link not allowed for directory", target));
                    status = 1;
                    continue;
                }
                Ok(_) => {}
            }
            match fs::hard_link(&tp, &link) {
                Ok(()) => {
                    if verbose {
                        let _ = writeln!(out, "{} => {}", squote(&ld), squote(&target));
                    }
                }
                Err(e) => {
                    common::err(ctx.stderr, "ln", format!("failed to create hard link {} => {}: {}", squote(&ld), squote(&target), emsg(&e)));
                    status = 1;
                }
            }
        }
    }
    let _ = out.flush();
    status
}

/// `link FILE1 FILE2`
pub fn link(args: &[String], ctx: &mut Ctx) -> i32 {
    match args.get(1).map(|s| s.as_str()) {
        Some("--help") => return common::help(ctx.stdout, "Usage: link FILE1 FILE2\nCall the link function to create a link named FILE2 to an existing FILE1.\n"),
        Some("--version") => return common::version(ctx.stdout, "link"),
        _ => {}
    }
    let ops: Vec<&String> = args[1..].iter().filter(|a| a.as_str() != "--").collect();
    if ops.len() != 2 {
        let m = if ops.len() < 2 { "missing operand".to_string() } else { format!("extra operand {}", squote(ops[2])) };
        common::usage_err(ctx.stderr, "link", m);
        return 1;
    }
    match fs::hard_link(qcore::resolve(ctx.cwd, ops[0]), qcore::resolve(ctx.cwd, ops[1])) {
        Ok(()) => 0,
        Err(e) => {
            common::err(ctx.stderr, "link", format!("cannot create link {} to {}: {}", squote(ops[1]), squote(ops[0]), emsg(&e)));
            1
        }
    }
}

/// `unlink FILE`
pub fn unlink(args: &[String], ctx: &mut Ctx) -> i32 {
    match args.get(1).map(|s| s.as_str()) {
        Some("--help") => return common::help(ctx.stdout, "Usage: unlink FILE\nCall the unlink function to remove the specified FILE.\n"),
        Some("--version") => return common::version(ctx.stdout, "unlink"),
        _ => {}
    }
    let ops: Vec<&String> = args[1..].iter().filter(|a| a.as_str() != "--").collect();
    if ops.len() != 1 {
        let m = if ops.is_empty() { "missing operand".to_string() } else { format!("extra operand {}", squote(ops[1])) };
        common::usage_err(ctx.stderr, "unlink", m);
        return 1;
    }
    let p = qcore::resolve(ctx.cwd, ops[0]);
    let r = match fs::symlink_metadata(&p) {
        Ok(m) if is_real_dir(&m) => Err(io::Error::new(io::ErrorKind::IsADirectory, "Is a directory")),
        Ok(m) => remove_nondir(&p, Some(&m)),
        Err(e) => Err(e),
    };
    match r {
        Ok(()) => 0,
        Err(e) => {
            common::err(ctx.stderr, "unlink", format!("cannot unlink {}: {}", squote(ops[0]), emsg(&e)));
            1
        }
    }
}

// ---------------------------------------------------------------------------
// chmod / chown / chgrp
// ---------------------------------------------------------------------------

/// Apply an octal or symbolic mode to `cur` (permission bits only).
pub fn apply_mode(spec: &str, cur: u32, is_dir: bool) -> Option<u32> {
    if let Some(m) = parse_octal_mode(spec) {
        // GNU: a directory keeps its setuid/setgid bits unless the number
        // has five or more digits (00755) or sets them.
        let keep = if is_dir && spec.trim_start_matches('+').len() < 5 { cur & 0o6000 } else { 0 };
        return Some((m & 0o7777) | keep);
    }
    let mut mode = cur & 0o7777;
    for clause in spec.split(',') {
        let b = clause.as_bytes();
        if b.is_empty() {
            return None;
        }
        let mut i = 0;
        let mut who = 0u32;
        while i < b.len() && matches!(b[i], b'u' | b'g' | b'o' | b'a') {
            who |= match b[i] {
                b'u' => 0o4700,
                b'g' => 0o2070,
                b'o' => 0o1007,
                _ => 0o7777,
            };
            i += 1;
        }
        let implicit = who == 0;
        if implicit {
            who = 0o7777;
        }
        if i >= b.len() {
            return None;
        }
        while i < b.len() {
            let op = b[i];
            if !matches!(op, b'+' | b'-' | b'=') {
                return None;
            }
            i += 1;
            let mut perm = 0u32;
            if i < b.len() && matches!(b[i], b'u' | b'g' | b'o') {
                let src = match b[i] {
                    b'u' => (mode >> 6) & 7,
                    b'g' => (mode >> 3) & 7,
                    _ => mode & 7,
                };
                perm = src * 0o111;
                i += 1;
            } else {
                while i < b.len() && matches!(b[i], b'r' | b'w' | b'x' | b'X' | b's' | b't') {
                    perm |= match b[i] {
                        b'r' => 0o444,
                        b'w' => 0o222,
                        b'x' => 0o111,
                        b'X' => {
                            if is_dir || mode & 0o111 != 0 {
                                0o111
                            } else {
                                0
                            }
                        }
                        b's' => 0o6000,
                        _ => 0o1000,
                    };
                    i += 1;
                }
            }
            // Without an explicit "who", the (assumed 022) umask applies.
            let mask = if implicit && op != b'-' { who & !0o022 } else { who };
            match op {
                b'+' => mode |= perm & mask,
                b'-' => mode &= !(perm & mask),
                _ => mode = (mode & !who) | (perm & mask),
            }
        }
    }
    Some(mode)
}

fn mode_is_arg(a: &str) -> bool {
    a.len() > 1 && a.starts_with('-') && a[1..].bytes().all(|c| b"rwxXstugoa=+-,0123456789".contains(&c)) && !a[1..].bytes().all(|c| c.is_ascii_digit()) || (a.len() > 1 && a.starts_with('-') && a[1..].bytes().all(|c| b"rwxXst".contains(&c)))
}

fn chmod_one(p: &Path, disp: &str, spec: &str, verbose: bool, changes: bool, quiet: bool, out: &mut dyn Write, err: &mut dyn Write) -> bool {
    let md = match fs::metadata(p) {
        Ok(m) => m,
        Err(e) => {
            if !quiet {
                common::err(err, "chmod", format!("cannot access {}: {}", squote(disp), emsg(&e)));
            }
            return false;
        }
    };
    // Whether a file is a script (`#!`) takes reading it: only when the new
    // mode depends on the old x bits (755 doesn't, go-w does).
    let mut old = meta::mode_of(p, &md, meta::ExecCheck::ExtOnly) & 0o7777;
    if verbose || changes || apply_mode(spec, old, md.is_dir()) != apply_mode(spec, old | 0o111, md.is_dir()) {
        old = meta::mode_of(p, &md, meta::ExecCheck::Full) & 0o7777;
    }
    let Some(new) = apply_mode(spec, old, md.is_dir()) else { return false };
    if let Err(e) = meta::set_mode(p, &md, new) {
        if !quiet {
            common::err(err, "chmod", format!("changing permissions of {}: {}", squote(disp), emsg(&e)));
        }
        return false;
    }
    let s = |m: u32| format!("{:04o} ({})", m, &meta::mode_string(m)[1..]);
    if old != new && (verbose || changes) {
        let _ = writeln!(out, "mode of {} changed from {} to {}", squote(disp), s(old), s(new));
    } else if old == new && verbose {
        let _ = writeln!(out, "mode of {} retained as {}", squote(disp), s(old));
    }
    true
}

/// Everything `chmod -R` changes below `p`: links found on the way are
/// left alone (GNU).
fn chmod_tree(p: &Path, disp: &str, list: &mut Vec<(PathBuf, String)>) {
    list.push((p.to_path_buf(), disp.to_string()));
    let Ok(md) = fs::symlink_metadata(p) else { return };
    if !is_real_dir(&md) {
        return;
    }
    let Ok(rd) = fs::read_dir(p) else { return };
    for e in rd.flatten() {
        let d = common::join_disp(disp, &qcore::from_fs_name(&e.file_name().to_string_lossy()));
        match e.file_type() {
            Ok(t) if t.is_symlink() => {}
            Ok(t) if t.is_dir() => chmod_tree(&e.path(), &d, list),
            _ => list.push((e.path(), d)),
        }
    }
}

/// `chmod [-Rvcf] MODE[,MODE]... FILE...` (only the owner-write bit has
/// an effect: it maps to the READONLY attribute).
pub fn chmod(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("recursive", HasArg::No, 'R'),
        lo("verbose", HasArg::No, 'v'),
        lo("changes", HasArg::No, 'c'),
        lo("silent", HasArg::No, 'f'),
        lo("quiet", HasArg::No, 'f'),
        lo("reference", HasArg::Req, '\u{E001}'),
        lo("preserve-root", HasArg::No, '\u{E002}'),
        lo("no-preserve-root", HasArg::No, '\u{E002}'),
    ];
    let mut mode: Option<String> = None;
    let mut rest: Vec<String> = vec![args[0].clone()];
    for a in &args[1..] {
        if mode.is_none() && mode_is_arg(a) {
            mode = Some(a.clone());
        } else {
            rest.push(a.clone());
        }
    }
    let (mut rec, mut verbose, mut changes, mut quiet) = (false, false, false, false);
    let mut reference: Option<String> = None;
    let mut g = Getopt::new(&rest, "Rvcf", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('R', _)) => rec = true,
            Ok(('v', _)) => verbose = true,
            Ok(('c', _)) => changes = true,
            Ok(('f', _)) => quiet = true,
            Ok(('\u{E001}', v)) => reference = v,
            Ok((HELP, _)) => {
                return common::help(ctx.stdout, "Usage: chmod [OPTION]... MODE[,MODE]... FILE...\n  or:  chmod [OPTION]... OCTAL-MODE FILE...\n  or:  chmod [OPTION]... --reference=RFILE FILE...\nChange the mode of each FILE to MODE. On Windows only the owner write bit\nhas an effect (it maps to the read-only attribute).\n\n  -c, --changes   like verbose but report only when a change is made\n  -f, --silent    suppress most error messages\n  -v, --verbose   output a diagnostic for every file processed\n  -R, --recursive change files and directories recursively\n");
            }
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "chmod"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "chmod", e);
                return 1;
            }
        }
    }
    let mut ops = g.operands();
    let spec = if let Some(r) = reference {
        match fs::metadata(qcore::resolve(ctx.cwd, &r)) {
            Ok(m) => format!("{:o}", meta::mode_of(&qcore::resolve(ctx.cwd, &r), &m, meta::ExecCheck::Full) & 0o7777),
            Err(e) => {
                common::err(ctx.stderr, "chmod", format!("failed to get attributes of {}: {}", squote(&r), emsg(&e)));
                return 1;
            }
        }
    } else if let Some(m) = mode {
        m
    } else if !ops.is_empty() {
        ops.remove(0)
    } else {
        common::usage_err(ctx.stderr, "chmod", "missing operand");
        return 1;
    };
    if apply_mode(&spec, 0o644, false).is_none() {
        common::usage_err(ctx.stderr, "chmod", format!("invalid mode: {}", squote(&spec)));
        return 1;
    }
    if ops.is_empty() {
        common::usage_err(ctx.stderr, "chmod", format!("missing operand after {}", squote(&spec)));
        return 1;
    }
    let mut status = 0;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(8192), &mut *ctx.stdout);
    let err = &mut *ctx.stderr;
    for op in &ops {
        let p = qcore::resolve(ctx.cwd, op);
        let ok = if rec {
            let mut list = Vec::new();
            chmod_tree(&p, op, &mut list);
            let done = parallel_map(&list, |(pp, dd)| {
                let (mut o, mut e) = (Vec::new(), Vec::new());
                let ok = qcore::interrupted() || chmod_one(pp, dd, &spec, verbose, changes, quiet, &mut o, &mut e);
                (ok, o, e)
            });
            let mut all = true;
            for (ok, o, e) in done {
                all &= ok;
                let _ = out.write_all(&o);
                let _ = err.write_all(&e);
            }
            all
        } else {
            chmod_one(&p, op, &spec, verbose, changes, quiet, &mut out, err)
        };
        if !ok {
            status = 1;
        }
    }
    let _ = out.flush();
    status
}

fn chown_like(args: &[String], ctx: &mut Ctx, prog: &str) -> i32 {
    const L: &[LongOpt] = &[
        lo("recursive", HasArg::No, 'R'),
        lo("verbose", HasArg::No, 'v'),
        lo("changes", HasArg::No, 'c'),
        lo("silent", HasArg::No, 'f'),
        lo("quiet", HasArg::No, 'f'),
        lo("reference", HasArg::Req, '\u{E001}'),
        lo("from", HasArg::Req, '\u{E002}'),
        lo("dereference", HasArg::No, '\u{E002}'),
        lo("no-dereference", HasArg::No, 'h'),
        lo("preserve-root", HasArg::No, '\u{E002}'),
        lo("no-preserve-root", HasArg::No, '\u{E002}'),
    ];
    let mut reference = false;
    let mut quiet = false;
    let mut g = Getopt::new(args, "RvcfhHLP", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('\u{E001}', _)) => reference = true,
            Ok(('f', _)) => quiet = true,
            Ok((HELP, _)) => {
                return common::help(ctx.stdout, &format!("Usage: {prog} [OPTION]... {}[:GROUP] FILE...\nOwnership is not changed on Windows; files are checked and success is reported.\n", if prog == "chgrp" { "GROUP" } else { "OWNER" }));
            }
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, prog),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, prog, e);
                return 1;
            }
        }
    }
    let ops = g.operands();
    let files = if reference { &ops[..] } else { ops.get(1..).unwrap_or(&[]) };
    if ops.is_empty() || files.is_empty() {
        let m = if ops.is_empty() { "missing operand".to_string() } else { format!("missing operand after {}", squote(&ops[0])) };
        common::usage_err(ctx.stderr, prog, m);
        return 1;
    }
    let mut status = 0;
    for f in files {
        if let Err(e) = fs::symlink_metadata(qcore::resolve(ctx.cwd, f)) {
            if !quiet {
                common::err(ctx.stderr, prog, format!("cannot access {}: {}", squote(f), emsg(&e)));
            }
            status = 1;
        }
    }
    status
}

/// `chown OWNER[:GROUP] FILE...` (no-op on Windows).
pub fn chown(args: &[String], ctx: &mut Ctx) -> i32 {
    chown_like(args, ctx, "chown")
}

/// `chgrp GROUP FILE...` (no-op on Windows).
pub fn chgrp(args: &[String], ctx: &mut Ctx) -> i32 {
    chown_like(args, ctx, "chgrp")
}

// ---------------------------------------------------------------------------
// install
// ---------------------------------------------------------------------------

/// `install [-dDpvsC] [-m MODE] [-t DIR] SRC... DEST`
pub fn install(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("directory", HasArg::No, 'd'),
        lo("mode", HasArg::Req, 'm'),
        lo("target-directory", HasArg::Req, 't'),
        lo("no-target-directory", HasArg::No, 'T'),
        lo("verbose", HasArg::No, 'v'),
        lo("preserve-timestamps", HasArg::No, 'p'),
        lo("strip", HasArg::No, 's'),
        lo("compare", HasArg::No, 'C'),
        lo("owner", HasArg::Req, 'o'),
        lo("group", HasArg::Req, 'g'),
        lo("strip-program", HasArg::Req, '\u{E001}'),
        lo("backup", HasArg::Opt, 'b'),
        lo("suffix", HasArg::Req, 'S'),
        lo("preserve-context", HasArg::No, '\u{E001}'),
        lo("context", HasArg::Opt, 'Z'),
    ];
    let (mut dirs, mut lead, mut verbose, mut preserve, mut compare, mut no_target) = (false, false, false, false, false, false);
    let mut mode = 0o755u32;
    let mut target: Option<String> = None;
    let mut g = Getopt::new(args, "cdDm:t:TvpsCo:g:bS:Z", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('d', _)) => dirs = true,
            Ok(('D', _)) => lead = true,
            Ok(('m', Some(v))) => match apply_mode(&v, 0o755, false) {
                Some(m) => mode = m,
                None => {
                    common::err(ctx.stderr, "install", format!("invalid mode {}", squote(&v)));
                    return 1;
                }
            },
            Ok(('t', v)) => target = v,
            Ok(('T', _)) => no_target = true,
            Ok(('v', _)) => verbose = true,
            Ok(('p', _)) => preserve = true,
            Ok(('C', _)) => compare = true,
            Ok((HELP, _)) => {
                return common::help(ctx.stdout, "Usage: install [OPTION]... [-T] SOURCE DEST\n  or:  install [OPTION]... SOURCE... DIRECTORY\n  or:  install [OPTION]... -t DIRECTORY SOURCE...\n  or:  install [OPTION]... -d DIRECTORY...\n\n  -C, --compare   do not copy if source and destination are identical\n  -d, --directory treat all arguments as directory names\n  -D              create all leading components of DEST\n  -m, --mode=MODE set permission mode\n  -p, --preserve-timestamps\n  -s, --strip     (ignored)\n  -t, --target-directory=DIRECTORY\n  -T, --no-target-directory\n  -v, --verbose\n");
            }
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "install"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "install", e);
                return 1;
            }
        }
    }
    let ops = g.operands();
    let cwd = ctx.cwd;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(8192), &mut *ctx.stdout);
    let mut status = 0;
    let mkdirs = |s: &str, out: &mut dyn Write, err: &mut dyn Write| -> bool {
        for pre in prefixes(s) {
            let p = qcore::resolve(cwd, &pre);
            if p.is_dir() {
                continue;
            }
            match fs::create_dir(&p) {
                Ok(()) => {
                    if verbose {
                        let _ = writeln!(out, "install: creating directory {}", squote(&pre));
                    }
                }
                Err(e) if p.is_dir() => {
                    let _ = e;
                }
                Err(e) => {
                    common::err(err, "install", format!("cannot create directory {}: {}", squote(&pre), emsg(&e)));
                    return false;
                }
            }
        }
        true
    };
    if dirs {
        if ops.is_empty() {
            common::usage_err(ctx.stderr, "install", "missing operand");
            return 1;
        }
        for op in &ops {
            if !mkdirs(op, &mut out, ctx.stderr) {
                status = 1;
                continue;
            }
            let p = qcore::resolve(cwd, op);
            if let Ok(md) = fs::metadata(&p) {
                if let Err(e) = meta::set_mode(&p, &md, mode) {
                    common::err(ctx.stderr, "install", format!("cannot change permissions of {}: {}", squote(op), emsg(&e)));
                    status = 1;
                }
            }
        }
        let _ = out.flush();
        return status;
    }
    if lead {
        if let Some(t) = &target {
            if !mkdirs(t, &mut out, ctx.stderr) {
                return 1;
            }
        } else if ops.len() >= 2 {
            let d = &ops[ops.len() - 1];
            let parent = match d.trim_end_matches(['/', '\\']).rfind(['/', '\\']) {
                Some(i) => Some(&d[..i]),
                None => None,
            };
            if let Some(par) = parent {
                if !par.is_empty() && !mkdirs(par, &mut out, ctx.stderr) {
                    return 1;
                }
            }
        }
    }
    let Some(plan) = plan_targets("install", ctx.stderr, cwd, &ops, target.as_deref(), no_target) else { return 1 };
    let o = CpOpts {
        prog: "install",
        recursive: false,
        deref: Deref::Always,
        preserve,
        force: true,
        interactive: false,
        no_clobber: false,
        update: false,
        verbose,
        link: false,
        symlink: false,
        remove_dest: true,
        install_mode: Some(mode),
    };
    for (sd, dst, dd) in plan {
        let src = qcore::resolve(cwd, &sd);
        let md = match fs::metadata(&src) {
            Ok(m) => m,
            Err(e) => {
                common::err(ctx.stderr, "install", format!("cannot stat {}: {}", squote(&sd), emsg(&e)));
                status = 1;
                continue;
            }
        };
        if md.is_dir() {
            common::err(ctx.stderr, "install", format!("omitting directory {}", squote(&sd)));
            status = 1;
            continue;
        }
        if compare {
            if let (Ok(a), Ok(b)) = (fs::read(&src), fs::read(&dst)) {
                if a == b {
                    continue;
                }
            }
        }
        let j = Job { src, dst, sd, dd, md };
        match Copier::copy_file(&o, &j) {
            Ok(Some(v)) => {
                let _ = writeln!(out, "{v}");
            }
            Ok(None) => {}
            Err(m) => {
                common::err(ctx.stderr, "install", m);
                status = 1;
            }
        }
    }
    let _ = out.flush();
    status
}

// ---------------------------------------------------------------------------
// truncate
// ---------------------------------------------------------------------------

/// `truncate -s [+-<>/%]SIZE [-c] [-r RFILE] FILE...`
pub fn truncate(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("size", HasArg::Req, 's'),
        lo("no-create", HasArg::No, 'c'),
        lo("io-blocks", HasArg::No, 'o'),
        lo("reference", HasArg::Req, 'r'),
    ];
    let (mut nocreate, mut blocks) = (false, false);
    let mut size: Option<String> = None;
    let mut reference: Option<String> = None;
    let mut g = Getopt::new(args, "s:cor:", L);
    while let Some(r) = g.next() {
        match r {
            Ok(('s', v)) => size = v,
            Ok(('c', _)) => nocreate = true,
            Ok(('o', _)) => blocks = true,
            Ok(('r', v)) => reference = v,
            Ok((HELP, _)) => {
                return common::help(ctx.stdout, "Usage: truncate OPTION... FILE...\nShrink or extend the size of each FILE to the specified size.\n\n  -c, --no-create    do not create any files\n  -o, --io-blocks    treat SIZE as number of IO blocks instead of bytes\n  -r, --reference=RFILE  base size on RFILE\n  -s, --size=SIZE    set or adjust the file size by SIZE bytes\n\nSIZE may be prefixed by '+' extend, '-' reduce, '<' at most, '>' at least, '/' round down, '%' round up.\n");
            }
            Ok((VERSION_OPT, _)) => return common::version(ctx.stdout, "truncate"),
            Ok(_) => {}
            Err(e) => {
                common::usage_err(ctx.stderr, "truncate", e);
                return 1;
            }
        }
    }
    let ops = g.operands();
    if size.is_none() && reference.is_none() {
        common::usage_err(ctx.stderr, "truncate", "you must specify either '--size' or '--reference'");
        return 1;
    }
    if ops.is_empty() {
        common::usage_err(ctx.stderr, "truncate", "missing file operand");
        return 1;
    }
    let ref_size = match &reference {
        Some(r) => match fs::metadata(qcore::resolve(ctx.cwd, r)) {
            Ok(m) => Some(m.len()),
            Err(e) => {
                common::err(ctx.stderr, "truncate", format!("cannot stat {}: {}", squote(r), emsg(&e)));
                return 1;
            }
        },
        None => None,
    };
    let (op, amount) = match &size {
        Some(s) => {
            let (op, num) = match s.as_bytes().first() {
                Some(c @ (b'+' | b'-' | b'<' | b'>' | b'/' | b'%')) => (*c, &s[1..]),
                _ => (b'=', &s[..]),
            };
            match common::parse_size(num) {
                Some(n) => (op, if blocks { n.saturating_mul(4096) } else { n }),
                None => {
                    common::err(ctx.stderr, "truncate", format!("Invalid number: {}", squote(s)));
                    return 1;
                }
            }
        }
        None => (b'=', ref_size.unwrap_or(0)),
    };
    if (op == b'/' || op == b'%') && amount == 0 {
        common::err(ctx.stderr, "truncate", "division by zero");
        return 1;
    }
    let mut status = 0;
    for f in &ops {
        let p = qcore::resolve(ctx.cwd, f);
        let file = fs::OpenOptions::new().write(true).create(!nocreate).truncate(false).open(&p);
        let file = match file {
            Ok(fh) => fh,
            Err(e) if nocreate && e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                common::err(ctx.stderr, "truncate", format!("cannot open {} for writing: {}", squote(f), emsg(&e)));
                status = 1;
                continue;
            }
        };
        let cur = if size.is_some() && reference.is_some() { ref_size.unwrap_or(0) } else { file.metadata().map(|m| m.len()).unwrap_or(0) };
        let new = match op {
            b'+' => cur.saturating_add(amount),
            b'-' => cur.saturating_sub(amount),
            b'<' => cur.min(amount),
            b'>' => cur.max(amount),
            b'/' => cur / amount * amount,
            b'%' => cur.div_ceil(amount) * amount,
            _ => amount,
        };
        if let Err(e) = file.set_len(new) {
            common::err(ctx.stderr, "truncate", format!("failed to truncate {} at {new} bytes: {}", squote(f), emsg(&e)));
            status = 1;
        }
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{TempDir, run_full, run_in};

    #[test]
    fn mkdir_rmdir() {
        let t = TempDir::new("mkdir");
        let r = run_in(mkdir, &["mkdir", "-pv", "a/b/c"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(r.out(), "mkdir: created directory 'a'\nmkdir: created directory 'a/b'\nmkdir: created directory 'a/b/c'\n");
        assert_eq!(run_in(mkdir, &["mkdir", "-p", "a/b"], b"", t.path()).code, 0);
        let r = run_in(mkdir, &["mkdir", "a"], b"", t.path());
        assert_eq!(r.code, 1);
        assert_eq!(r.err, "mkdir: cannot create directory 'a': File exists\n");
        let r = run_in(mkdir, &["mkdir", "x/y"], b"", t.path());
        assert!(r.err.contains("No such file or directory"));
        t.write("a/b/c/f", b"x");
        let r = run_in(rmdir, &["rmdir", "a/b/c"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("failed to remove 'a/b/c': Directory not empty"), "{}", r.err);
        assert_eq!(run_in(rmdir, &["rmdir", "--ignore-fail-on-non-empty", "a/b/c"], b"", t.path()).code, 0);
        fs::remove_file(t.join("a/b/c/f")).unwrap();
        let r = run_in(rmdir, &["rmdir", "-pv", "a/b/c"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(!t.exists("a"));
        assert_eq!(r.out(), "rmdir: removing directory, 'a/b/c'\nrmdir: removing directory, 'a/b'\nrmdir: removing directory, 'a'\n");
    }

    #[test]
    fn rm_cases() {
        let t = TempDir::new("rm");
        t.write("f", b"1");
        let ro = t.write("ro", b"1");
        meta::set_readonly(&ro, true).unwrap();
        std::fs::create_dir(t.join("d")).unwrap();
        let r = run_in(rm, &["rm", "d"], b"", t.path());
        assert_eq!((r.code, r.err.as_str()), (1, "rm: cannot remove 'd': Is a directory\n"));
        assert_eq!(run_in(rm, &["rm", "-d", "d"], b"", t.path()).code, 0);
        let r = run_in(rm, &["rm", "nope"], b"", t.path());
        assert_eq!((r.code, r.err.as_str()), (1, "rm: cannot remove 'nope': No such file or directory\n"));
        assert_eq!(run_in(rm, &["rm", "-f", "nope"], b"", t.path()).code, 0);
        let r = run_in(rm, &["rm", "-v", "f", "ro"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(r.out(), "removed 'f'\nremoved 'ro'\n");
        let r = run_in(rm, &["rm", "-r", "."], b"", t.path());
        assert!(r.err.contains("refusing to remove '.' or '..'"));
        let r = run_in(rm, &["rm", "-r", "/"], b"", t.path());
        assert!(r.err.contains("dangerous to operate recursively on '/'"), "{}", r.err);
        assert_eq!(run_in(rm, &["rm"], b"", t.path()).code, 1);
    }

    #[test]
    fn rm_recursive_readonly_and_links() {
        let t = TempDir::new("rmr");
        for i in 0..300 {
            let p = t.write(&format!("tree/d{}/sub/f{i}.txt", i % 7), b"data");
            if i % 3 == 0 {
                meta::set_readonly(&p, true).unwrap();
            }
        }
        // A junction inside the tree pointing outside must not be followed.
        t.write("keep/precious", b"x");
        win::create_junction(&t.join("tree/j"), &t.join("keep")).unwrap();
        let r = run_in(rm, &["rm", "-rf", "tree"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(!t.exists("tree"));
        assert!(t.exists("keep/precious"));
        // verbose sequential path
        t.write("v/a/b", b"1");
        let r = run_in(rm, &["rm", "-rv", "v"], b"", t.path());
        assert_eq!(r.code, 0);
        assert_eq!(r.out(), "removed 'v/a/b'\nremoved directory 'v/a'\nremoved directory 'v'\n");
        // interactive: answer no
        t.write("i/x", b"1");
        let r = run_in(rm, &["rm", "-i", "i/x"], b"n\n", t.path());
        assert_eq!(r.code, 0);
        assert!(t.exists("i/x"));
        assert!(r.err.contains("rm: remove regular file 'i/x'? "));
        run_in(rm, &["rm", "-i", "i/x"], b"y\n", t.path());
        assert!(!t.exists("i/x"));
    }

    #[test]
    fn cp_cases() {
        let t = TempDir::new("cp");
        t.write("a", b"hello");
        let r = run_in(cp, &["cp", "a", "b"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(t.read("b"), b"hello");
        std::fs::create_dir(t.join("dir")).unwrap();
        let r = run_in(cp, &["cp", "-v", "a", "b", "dir"], b"", t.path());
        assert_eq!(r.out(), "'a' -> 'dir/a'\n'b' -> 'dir/b'\n");
        let r = run_in(cp, &["cp", "a", "a"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("'a' and 'a' are the same file"));
        let r = run_in(cp, &["cp", "dir", "x"], b"", t.path());
        assert!(r.err.contains("-r not specified; omitting directory 'dir'"));
        let r = run_in(cp, &["cp", "a", "b", "c"], b"", t.path());
        assert!(r.err.contains("target 'c' is not a directory"));
        let r = run_in(cp, &["cp", "a"], b"", t.path());
        assert!(r.err.contains("missing destination file operand after 'a'"));
        // -n and -u
        t.write("n", b"old");
        run_in(cp, &["cp", "-n", "a", "n"], b"", t.path());
        assert_eq!(t.read("n"), b"old");
        // read-only destination: fails without -f, works with -f
        let ro = t.write("ro", b"ro");
        meta::set_readonly(&ro, true).unwrap();
        let r = run_in(cp, &["cp", "a", "ro"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("cannot create regular file 'ro'"), "{}", r.err);
        let r = run_in(cp, &["cp", "-f", "a", "ro"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(t.read("ro"), b"hello");
        // -p preserves mtime; default sets now
        let old = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
        set_file_times(&t.join("a"), Some(old), Some(old), true).unwrap();
        run_in(cp, &["cp", "-p", "a", "p1"], b"", t.path());
        run_in(cp, &["cp", "a", "p2"], b"", t.path());
        assert_eq!(fs::metadata(t.join("p1")).unwrap().modified().unwrap(), old);
        assert!(fs::metadata(t.join("p2")).unwrap().modified().unwrap() > old);
        // /dev/null source
        run_in(cp, &["cp", "/dev/null", "empty"], b"", t.path());
        assert_eq!(t.read("empty"), b"");
        // --parents
        t.write("s/t/u.txt", b"u");
        std::fs::create_dir(t.join("pd")).unwrap();
        let r = run_in(cp, &["cp", "--parents", "s/t/u.txt", "pd"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(t.read("pd/s/t/u.txt"), b"u");
    }

    #[test]
    fn cp_recursive() {
        let t = TempDir::new("cpr");
        for i in 0..200 {
            let p = t.write(&format!("src/d{}/f{i}", i % 5), format!("{i}").as_bytes());
            if i % 4 == 0 {
                meta::set_readonly(&p, true).unwrap();
            }
        }
        t.write("src/top", b"top");
        let r = run_in(cp, &["cp", "-r", "src", "dst"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(t.read("dst/d3/f8"), b"8");
        assert!(fs::metadata(t.join("dst/d0/f0")).unwrap().permissions().readonly());
        // into existing dir → dst/src
        let r = run_in(cp, &["cp", "-a", "src", "dst"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(t.read("dst/src/top"), b"top");
        let r = run_in(cp, &["cp", "-r", "src", "src/d1"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("into itself"), "{}", r.err);
        // overwrite read-only files on second copy with -f
        let r = run_in(cp, &["cp", "-rf", "src/.", "dst"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
    }

    #[test]
    fn mv_cases() {
        let t = TempDir::new("mv");
        t.write("a", b"A");
        let r = run_in(mv, &["mv", "-v", "a", "b"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(r.out(), "renamed 'a' -> 'b'\n");
        assert!(!t.exists("a"));
        let ro = t.write("ro", b"R");
        meta::set_readonly(&ro, true).unwrap();
        let r = run_in(mv, &["mv", "b", "ro"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(t.read("ro"), b"A");
        t.write("d/x", b"x");
        std::fs::create_dir(t.join("e")).unwrap();
        let r = run_in(mv, &["mv", "d", "e"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(t.read("e/d/x"), b"x");
        let r = run_in(mv, &["mv", "e", "e/d"], b"", t.path());
        assert!(r.err.contains("subdirectory of itself"), "{}", r.err);
        t.write("n1", b"1");
        t.write("n2", b"2");
        run_in(mv, &["mv", "-n", "n1", "n2"], b"", t.path());
        assert_eq!(t.read("n2"), b"2");
        // case-only rename
        t.write("Case", b"c");
        let r = run_in(mv, &["mv", "Case", "case"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        let names: Vec<String> = fs::read_dir(t.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(names.contains(&"case".to_string()), "{names:?}");
        let r = run_in(mv, &["mv", "nope", "x"], b"", t.path());
        assert!(r.err.contains("cannot stat 'nope'"));
    }

    #[test]
    fn touch_cases() {
        let t = TempDir::new("touch");
        let r = run_in(touch, &["touch", "new"], b"", t.path());
        assert_eq!(r.code, 0);
        assert!(t.exists("new"));
        assert_eq!(run_in(touch, &["touch", "-c", "none"], b"", t.path()).code, 0);
        assert!(!t.exists("none"));
        let r = run_in(touch, &["touch", "-d", "@1600000000", "new"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        let m = fs::metadata(t.join("new")).unwrap();
        assert_eq!(meta::mtime(&m).0, 1_600_000_000);
        let r = run_in(touch, &["touch", "-t", "202001021530.45", "new"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        let m = fs::metadata(t.join("new")).unwrap();
        assert_eq!(meta::mtime(&m).0, crate::time::days_from_civil(2020, 1, 2) * 86400 + 15 * 3600 + 30 * 60 + 45);
        run_in(touch, &["touch", "-r", "new", "other"], b"", t.path());
        assert_eq!(meta::mtime(&fs::metadata(t.join("other")).unwrap()), meta::mtime(&m));
        let ro = t.write("ro", b"");
        meta::set_readonly(&ro, true).unwrap();
        assert_eq!(run_in(touch, &["touch", "-m", "-d", "@1000", "ro"], b"", t.path()).code, 0);
        assert_eq!(meta::mtime(&fs::metadata(&ro).unwrap()).0, 1000);
        let r = run_in(touch, &["touch", "nodir/x"], b"", t.path());
        assert!(r.err.contains("cannot touch 'nodir/x'"));
        assert_eq!(run_in(touch, &["touch", "-d", "garbage!", "x"], b"", t.path()).code, 1);
    }

    #[test]
    fn ln_cases() {
        let t = TempDir::new("ln");
        t.write("f", b"F");
        let r = run_in(ln, &["ln", "f", "h"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(meta::same_file(&t.join("f"), &t.join("h")));
        let r = run_in(ln, &["ln", "f", "h"], b"", t.path());
        assert_eq!(r.err, "ln: failed to create hard link 'h': File exists\n");
        assert!(run_in(ln, &["ln", "-f", "f", "h"], b"", t.path()).err.contains("are the same file"));
        std::fs::create_dir(t.join("d")).unwrap();
        let r = run_in(ln, &["ln", "d", "dl"], b"", t.path());
        assert!(r.err.contains("hard link not allowed for directory"));
        // symlink (or fallback) to file and dir
        let r = run_in(ln, &["ln", "-sv", "f", "s"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(r.out(), "'s' -> 'f'\n");
        assert_eq!(fs::read(t.join("s")).unwrap(), b"F");
        t.write("d/inner", b"I");
        let r = run_in(ln, &["ln", "-s", "d", "sd"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(fs::read(t.join("sd/inner")).unwrap(), b"I");
        // link into directory, relative
        std::fs::create_dir(t.join("sub")).unwrap();
        let r = run_in(ln, &["ln", "-sr", "f", "sub"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        if fs::symlink_metadata(t.join("sub/f")).unwrap().file_type().is_symlink() {
            assert_eq!(meta::link_target(&t.join("sub/f")).unwrap(), "../f");
        }
        assert_eq!(fs::read(t.join("sub/f")).unwrap(), b"F");
        // junction fallback helper
        win::create_junction(&t.join("j"), &t.join("d")).unwrap();
        assert_eq!(fs::read(t.join("j/inner")).unwrap(), b"I");
        assert!(fs::symlink_metadata(t.join("j")).unwrap().file_type().is_symlink());
        assert_eq!(run_in(unlink, &["unlink", "h"], b"", t.path()).code, 0);
        assert!(!t.exists("h"));
        assert_eq!(run_in(link, &["link", "f", "h2"], b"", t.path()).code, 0);
        assert!(t.exists("h2"));
        assert_eq!(relative_path("C:/a/b", "C:/a/c/d"), "../c/d");
        assert_eq!(relative_path("C:/a", "D:/x"), "D:/x");
    }

    #[test]
    fn chmod_cases() {
        assert_eq!(apply_mode("644", 0o755, false), Some(0o644));
        assert_eq!(apply_mode("u-w", 0o644, false), Some(0o444));
        assert_eq!(apply_mode("a-w", 0o644, false), Some(0o444));
        assert_eq!(apply_mode("+x", 0o644, false), Some(0o755));
        assert_eq!(apply_mode("go=", 0o755, false), Some(0o700));
        assert_eq!(apply_mode("u=rwx,g=rx,o=r", 0, false), Some(0o754));
        assert_eq!(apply_mode("g=u", 0o640, false), Some(0o660));
        assert_eq!(apply_mode("a+X", 0o644, true), Some(0o755));
        assert_eq!(apply_mode("bogus", 0o644, false), None);
        let t = TempDir::new("chmod");
        let f = t.write("f", b"x");
        let r = run_in(chmod, &["chmod", "-w", "f"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(fs::metadata(&f).unwrap().permissions().readonly());
        let r = run_in(chmod, &["chmod", "-v", "644", "f"], b"", t.path());
        assert_eq!(r.out(), "mode of 'f' changed from 0444 (r--r--r--) to 0644 (rw-r--r--)\n");
        assert!(!fs::metadata(&f).unwrap().permissions().readonly());
        assert_eq!(run_in(chmod, &["chmod", "+x", "f"], b"", t.path()).code, 0);
        assert_eq!(run_in(chmod, &["chmod", "-R", "a-w", "."], b"", t.path()).code, 0);
        assert!(fs::metadata(&f).unwrap().permissions().readonly());
        let r = run_in(chmod, &["chmod", "xyz", "f"], b"", t.path());
        assert!(r.err.contains("invalid mode: 'xyz'"));
        let r = run_in(chmod, &["chmod", "644", "nope"], b"", t.path());
        assert!(r.err.contains("cannot access 'nope'"));
        assert_eq!(run_in(chown, &["chown", "root:root", "f"], b"", t.path()).code, 0);
        assert_eq!(run_in(chgrp, &["chgrp", "wheel", "nope"], b"", t.path()).code, 1);
        assert_eq!(run_in(chown, &["chown", "x"], b"", t.path()).code, 1);
    }

    #[test]
    fn install_truncate() {
        let t = TempDir::new("inst");
        t.write("src", b"bin");
        let r = run_in(install, &["install", "-D", "-v", "src", "a/b/dst"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(t.read("a/b/dst"), b"bin");
        assert!(r.out().contains("'src' -> 'a/b/dst'"), "{}", r.out());
        assert_eq!(run_in(install, &["install", "-d", "x/y/z"], b"", t.path()).code, 0);
        assert!(t.join("x/y/z").is_dir());
        assert_eq!(run_in(install, &["install", "-m", "444", "src", "x/ro"], b"", t.path()).code, 0);
        assert!(fs::metadata(t.join("x/ro")).unwrap().permissions().readonly());
        // install replaces read-only destinations
        assert_eq!(run_in(install, &["install", "src", "x/ro"], b"", t.path()).code, 0);
        assert!(!fs::metadata(t.join("x/ro")).unwrap().permissions().readonly());
        assert_eq!(run_in(install, &["install", "-t", "x", "src"], b"", t.path()).code, 0);
        assert_eq!(t.read("x/src"), b"bin");
        // truncate
        assert_eq!(run_in(truncate, &["truncate", "-s", "10", "tf"], b"", t.path()).code, 0);
        assert_eq!(t.read("tf").len(), 10);
        run_in(truncate, &["truncate", "-s", "+5", "tf"], b"", t.path());
        assert_eq!(t.read("tf").len(), 15);
        run_in(truncate, &["truncate", "-s", "%8", "tf"], b"", t.path());
        assert_eq!(t.read("tf").len(), 16);
        run_in(truncate, &["truncate", "-s", "<4", "tf"], b"", t.path());
        assert_eq!(t.read("tf").len(), 4);
        assert_eq!(run_in(truncate, &["truncate", "-c", "-s", "1", "none"], b"", t.path()).code, 0);
        assert!(!t.exists("none"));
        assert_eq!(run_in(truncate, &["truncate", "tf"], b"", t.path()).code, 1);
        let _ = run_full;
    }
}
