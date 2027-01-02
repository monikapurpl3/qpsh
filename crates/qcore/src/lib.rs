//! qcore — shared types and helpers for every qpsh component.
//!
//! Every applet (coreutils, grep, sed, awk, make) receives a [`Ctx`]. The
//! context never relies on process-global state: the working directory and
//! environment are *virtual* (owned by the calling shell instance), so many
//! applets can run concurrently on different threads of one process, each
//! with its own cwd/env. Never call `std::env::set_current_dir`, never read
//! `std::env::current_dir()` / `std::env::var()` from applet code: use
//! `ctx.cwd`, `ctx.path()`, `ctx.var()`.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub mod alloc;
pub mod bytes;
pub mod clipboard;
pub mod crlf;
pub mod deflate;
pub mod glob;
pub mod gzip;
pub mod hash;
pub mod lxmeta;
pub mod page;
pub mod stream;
pub mod term;
pub mod tz;
pub mod width;
pub use glob::{fnmatch, glob, has_glob_meta, FnmatchFlags};

pub mod pool;
pub mod signals;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
    fn GetFullPathNameW(name: *const u16, n: u32, buf: *mut u16, part: *mut *mut u16) -> u32;
    fn GetFileAttributesExW(name: *const u16, level: i32, info: *mut FileAttributeData) -> i32;
    fn GetShortPathNameW(long: *const u16, short: *mut u16, n: u32) -> u32;
    fn GetSystemTimeAsFileTime(time: *mut [u32; 2]);
}

/// The time the file system gives a file that is written now. Its clock
/// advances in steps of up to 16 ms and `SystemTime::now()` reads the exact
/// time: a file touched with that looked newer than what was made from it
/// right after.
pub fn file_time_now() -> std::time::SystemTime {
    let mut t = [0u32; 2];
    // SAFETY: a FILETIME is two 32-bit halves, the low one first.
    unsafe { GetSystemTimeAsFileTime(&mut t) };
    let ticks = u64::from(t[1]) << 32 | u64::from(t[0]);
    // 100 ns steps since 1601.
    let since_1970 = ticks.saturating_sub(116_444_736_000_000_000);
    std::time::UNIX_EPOCH + std::time::Duration::new(since_1970 / 10_000_000, (since_1970 % 10_000_000) as u32 * 100)
}

/// The 8.3 short name of an existing path (itself where the drive has
/// none).
pub fn short_path(p: &Path) -> Option<PathBuf> {
    let long = wide_path(p);
    let mut buf = vec![0u16; long.len() + 260];
    // SAFETY: NUL-terminated input, buffer of the given size.
    let n = unsafe { GetShortPathNameW(long.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    let s = String::from_utf16_lossy(&buf[..n]);
    Some(s.strip_prefix(r"\\?\").unwrap_or(&s).into())
}

/// `p` with 8.3 short names for the parts that have spaces or parentheses:
/// `C:/PROGRA~2/Intel`. None if it has no such part, doesn't exist, or the
/// drive has no short names.
pub fn spaceless_path(p: &str) -> Option<String> {
    let odd = |s: &str| s.contains([' ', '(', ')']);
    if !odd(p) || !Path::new(p).is_absolute() {
        return None;
    }
    let (mut long, mut out) = (PathBuf::new(), PathBuf::new());
    for c in Path::new(p).components() {
        long.push(c);
        let name = c.as_os_str().to_string_lossy();
        if odd(&name) {
            let short = short_path(&long)?.file_name()?.to_string_lossy().into_owned();
            if odd(&short) {
                return None;
            }
            out.push(short);
        } else {
            out.push(c);
        }
    }
    Some(display_path(&out))
}

#[repr(C)]
#[derive(Default)]
struct FileAttributeData {
    attrs: u32,
    // FILETIMEs: low and high halves, 4-byte aligned.
    created: [u32; 2],
    accessed: [u32; 2],
    written: [u32; 2],
    size_high: u32,
    size_low: u32,
}

const ATTR_DIRECTORY: u32 = 0x10;
const ATTR_REPARSE_POINT: u32 = 0x400;

/// A path's attributes and last-write time (FILETIME) without opening it:
/// GetFileAttributesExW is several times cheaper than std's metadata,
/// which opens a handle. A directory's time changes when an entry in it
/// is created, deleted or renamed. None: it doesn't exist.
pub fn file_attrs(p: &std::path::Path) -> Option<(u32, u64)> {
    let w = wide_path(p);
    let mut d = FileAttributeData::default();
    let ok = unsafe { GetFileAttributesExW(w.as_ptr(), 0, &mut d) } != 0;
    ok.then_some((d.attrs, (d.written[1] as u64) << 32 | d.written[0] as u64))
}

/// `p.is_dir()` without opening it (links are followed by std).
pub fn is_dir(p: &std::path::Path) -> bool {
    match file_attrs(p) {
        Some((a, _)) if a & ATTR_REPARSE_POINT != 0 => p.is_dir(),
        Some((a, _)) => a & ATTR_DIRECTORY != 0,
        None => false,
    }
}

/// `p.is_file()` without opening it.
pub fn is_file(p: &std::path::Path) -> bool {
    match file_attrs(p) {
        Some((a, _)) if a & ATTR_REPARSE_POINT != 0 => p.is_file(),
        Some((a, _)) => a & ATTR_DIRECTORY == 0,
        None => false,
    }
}

/// Uppercase of one character as towupper(3) gives it: characters whose
/// uppercase is several characters (ß, ŉ) stay as they are.
pub fn upper_char(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_uppercase();
    }
    let mut u = c.to_uppercase();
    match (u.next(), u.next()) {
        (Some(x), None) => x,
        _ => c,
    }
}

/// Lowercase of one character as towlower(3) gives it (İ becomes i).
pub fn lower_char(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    c.to_lowercase().next().unwrap_or(c)
}

/// [`upper_char`] over a string: what bash's `${x^^}`, awk's toupper and
/// sed's `\U` give, character by character (no ß -> SS, no final sigma).
pub fn upper(s: &str) -> String {
    s.chars().map(upper_char).collect()
}

pub fn lower(s: &str) -> String {
    s.chars().map(lower_char).collect()
}

/// A path as a NUL-terminated UTF-16 string for a Win32 file function.
/// Paths of MAX_PATH or more get the `\\?\` prefix (as Rust's std does),
/// since without it Win32 refuses them unless long paths are enabled for
/// the whole system.
pub fn wide_path(p: &std::path::Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let w: Vec<u16> = p.as_os_str().encode_wide().collect();
    // 248: CreateDirectory's limit (room for an 8.3 name).
    let verbatim = w.starts_with(&[b'\\' as u16, b'\\' as u16, b'?' as u16]) || w.starts_with(&[b'\\' as u16, b'\\' as u16, b'.' as u16]);
    if w.len() < 248 || verbatim {
        let mut w = w;
        w.push(0);
        return w;
    }
    let mut src = w.clone();
    src.push(0);
    let mut buf = vec![0u16; w.len() + 512];
    loop {
        // SAFETY: NUL-terminated input, buffer of the given size.
        let n = unsafe { GetFullPathNameW(src.as_ptr(), buf.len() as u32, buf.as_mut_ptr(), std::ptr::null_mut()) } as usize;
        if n == 0 {
            return src;
        }
        if n > buf.len() {
            buf.resize(n, 0);
            continue;
        }
        buf.truncate(n);
        break;
    }
    let mut out: Vec<u16> = Vec::with_capacity(buf.len() + 8);
    if buf.starts_with(&[b'\\' as u16, b'\\' as u16]) {
        // \\server\share -> \\?\UNC\server\share
        out.extend("\\\\?\\UNC\\".encode_utf16());
        out.extend_from_slice(&buf[2..]);
    } else {
        out.extend("\\\\?\\".encode_utf16());
        out.extend_from_slice(&buf);
    }
    out.push(0);
    out
}

/// Is this thread's stack nearly used up? Recursive code (shell functions,
/// `source`, `eval`, make expansion) checks it to fail with an error
/// instead of overflowing, which would end the whole process with every
/// shell and make job in it. The reserve left for reporting the error and
/// unwinding is a quarter of the stack, at most 2 MB.
#[inline]
pub fn stack_low() -> bool {
    thread_local!(static LIMITS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) });
    let (low, reserve) = LIMITS.with(|l| {
        if l.get().0 == 0 {
            let (mut lo, mut hi) = (0usize, 0usize);
            // SAFETY: two valid out pointers.
            unsafe { GetCurrentThreadStackLimits(&mut lo, &mut hi) };
            l.set((lo.max(1), (hi.saturating_sub(lo) / 4).min(2 << 20)));
        }
        l.get()
    });
    let here = 0u8;
    (&here as *const u8 as usize).saturating_sub(low) < reserve
}

/// Ctrl-C, or this thread's job was killed (see [`signals`]).
#[inline]
pub fn interrupted() -> bool {
    signals::interrupted()
}

/// A child process (or in-process job) whose stdout we read.
pub trait ChildReader: Read + Send {
    /// Close our end and wait for the child; returns its exit status.
    fn wait(self: Box<Self>) -> i32;
}

/// A child process (or in-process job) whose stdin we write.
pub trait ChildWriter: Write + Send {
    /// Close our end (sending EOF) and wait; returns its exit status.
    fn wait(self: Box<Self>) -> i32;
}

/// Options for [`Host::run`].
#[derive(Default, Clone)]
pub struct RunOpts {
    /// Replace the environment entirely (None = inherit the applet's env).
    pub env: Option<Vec<(String, String)>>,
    /// Working directory (None = applet's cwd).
    pub cwd: Option<PathBuf>,
    /// Give the child an empty stdin (NUL) instead of the applet's stdin.
    pub stdin_null: bool,
    /// Send the command `signal` after this long.
    pub timeout: Option<std::time::Duration>,
    /// 0 is SIGTERM.
    pub signal: u32,
    /// Send SIGKILL this long after `signal`.
    pub kill_after: Option<std::time::Duration>,
    /// When time is up, leave alone what the command has started (`--foreground`).
    pub only_it: bool,
    /// Set by `run`: the last signal sent because time was up, else 0.
    pub sent: std::cell::Cell<u32>,
}

/// Services the hosting shell provides to applets. All commands run with
/// the applet's stdin/stdout/stderr unless stated otherwise. The applet
/// MUST flush its own buffered stdout before calling any of these, or the
/// output order will be wrong. Implementations are thread-safe, so an
/// applet may call `run` from several threads at once (e.g. `xargs -P`).
pub trait Host: Sync {
    /// What bash puts before the message of a built-in command, "FILE: line
    /// 12", when this tool runs as one (`[`, `test`, `printf`): then its
    /// messages are bash's and not those of coreutils.
    fn builtin_of(&self) -> Option<String> {
        None
    }
    /// Run `cmd` through the shell (like C `system`). Returns exit status.
    fn system(&self, cmd: &str) -> i32;
    /// Run an argv directly (no shell parsing). Builtins/applets are
    /// resolved first, then PATH. Returns exit status (127 = not found).
    fn run(&self, argv: &[String], opts: &RunOpts) -> i32;
    /// Run `cmd` through the shell, giving us its stdout.
    fn popen_read(&self, cmd: &str) -> io::Result<Box<dyn ChildReader>>;
    /// Run `cmd` through the shell, giving us its stdin; its stdout is the
    /// applet's stdout.
    fn popen_write(&self, cmd: &str) -> io::Result<Box<dyn ChildWriter>>;
    /// Is the shell's descriptor `fd` (2 and up: the first two are in
    /// `Ctx`) a console?
    fn is_tty(&self, _fd: usize) -> bool {
        false
    }
    /// Is the shell's descriptor `fd` a pipe?
    fn is_pipe(&self, _fd: usize) -> bool {
        false
    }
    /// Where the shell would find a program that isn't on PATH, such as a
    /// compiler whose environment it loads when it is needed.
    fn locate(&self, _name: &str) -> Option<std::path::PathBuf> {
        None
    }
    /// Width of the terminal attached to stdout, if any.
    fn term_width(&self) -> Option<usize> {
        None
    }
}

/// A host that cannot run anything (for tests / standalone use).
pub struct NullHost;

impl Host for NullHost {
    fn system(&self, _cmd: &str) -> i32 {
        127
    }
    fn run(&self, _argv: &[String], _opts: &RunOpts) -> i32 {
        127
    }
    fn popen_read(&self, _cmd: &str) -> io::Result<Box<dyn ChildReader>> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "no shell available"))
    }
    fn popen_write(&self, _cmd: &str) -> io::Result<Box<dyn ChildWriter>> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "no shell available"))
    }
}

/// Execution context handed to every applet.
pub struct Ctx<'a> {
    /// Unbuffered stdin. Wrap in `BufReader` yourself.
    pub stdin: &'a mut (dyn Read + Send),
    /// Unbuffered stdout (each `write` may be a syscall). Wrap in
    /// `BufWriter` for many small writes and flush before returning.
    pub stdout: &'a mut (dyn Write + Send),
    /// Unbuffered stderr.
    pub stderr: &'a mut dyn Write,
    /// Virtual working directory (absolute).
    pub cwd: &'a Path,
    /// Environment (exported variables), in order; later entries win.
    pub env: &'a [(String, String)],
    /// True if stdout is a console/terminal.
    pub stdout_tty: bool,
    /// True if stdin is a console/terminal.
    pub stdin_tty: bool,
    pub host: &'a dyn Host,
}

impl<'a> Ctx<'a> {
    /// How much a tool collects before it writes to its stdout. Nothing for a
    /// terminal: the shell does it there, and shows it after a moment
    /// (`tail -f log | sed ...`).
    pub fn out_buffer(&self, size: usize) -> usize {
        if self.stdout_tty { 0 } else { size }
    }

    /// Resolve a user-supplied path against the virtual cwd, translating
    /// POSIX-style paths (see [`resolve`]).
    pub fn path(&self, p: &str) -> PathBuf {
        resolve(self.cwd, p)
    }

    /// Look up an environment variable (case-sensitive; PATH is always
    /// spelled `PATH`).
    pub fn var(&self, name: &str) -> Option<&str> {
        self.env.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// Print `prog: msg` to stderr.
    pub fn err(&mut self, prog: &str, msg: impl std::fmt::Display) {
        let _ = writeln!(self.stderr, "{prog}: {msg}");
    }
}

/// Special device paths recognised everywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dev {
    Null,
    Stdin,
    Stdout,
    Stderr,
    Tty,
    Zero,
    Random,
    Clipboard,
    Fd(u32),
}

/// Recognise `/dev/...` names.
pub fn special_dev(p: &str) -> Option<Dev> {
    let rest = p.strip_prefix("/dev/")?;
    Some(match rest {
        "null" => Dev::Null,
        "stdin" => Dev::Stdin,
        "stdout" => Dev::Stdout,
        "stderr" => Dev::Stderr,
        "tty" | "console" => Dev::Tty,
        "zero" => Dev::Zero,
        "random" | "urandom" => Dev::Random,
        "clipboard" => Dev::Clipboard,
        _ => {
            let n = rest.strip_prefix("fd/")?;
            Dev::Fd(n.parse().ok()?)
        }
    })
}

/// Windows path of the null device.
pub const NULL_DEVICE: &str = r"\\.\NUL";

/// The directory `/tmp` maps to.
/// A new file in the temporary folder, `PREFIX` and 16 random digits and
/// `SUFFIX`: never one that is there, or a link that somebody put there.
pub fn temp_file(prefix: &str, suffix: &str) -> std::io::Result<(PathBuf, std::fs::File)> {
    loop {
        let mut r = [0u8; 8];
        hash::random(&mut r);
        let path = temp_dir().join(format!("{prefix}{}{suffix}", hash::hex(&r)));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

pub fn temp_dir() -> PathBuf {
    static TMP: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    TMP.get_or_init(|| {
        let t = std::env::var_os("QPSH_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        PathBuf::from(to_slash(&t.to_string_lossy()).trim_end_matches('/'))
    })
    .clone()
}

/// True for `C:/...`, `C:\...`, `\\server\...`, `//server/...`.
pub fn is_windows_absolute(p: &str) -> bool {
    let b = p.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\'))
        || (b.len() >= 2 && (b[0] == b'/' || b[0] == b'\\') && (b[1] == b'/' || b[1] == b'\\'))
}

/// True if a path is absolute in either POSIX or Windows sense.
pub fn is_absolute(p: &str) -> bool {
    p.starts_with('/') || p.starts_with('\\') || is_windows_absolute(p)
}

/// Translate a POSIX-flavoured absolute path into a Windows one, if it is
/// one of the forms we understand. Returns None when no translation applies.
///
/// * `/c`, `/c/x`, `/cygdrive/c/x`, `/mnt/c/x` → `C:/x`
/// * `/tmp`, `/tmp/x`                         → `%TEMP%/x`
/// * `/dev/null`                              → `\\.\NUL`
pub fn posix_to_windows(p: &str) -> Option<String> {
    if !p.starts_with('/') || p.starts_with("//") {
        return None;
    }
    if special_dev(p) == Some(Dev::Null) {
        return Some(NULL_DEVICE.to_string());
    }
    let drive_form = |rest: &str| -> Option<String> {
        let b = rest.as_bytes();
        if !b.is_empty() && b[0].is_ascii_alphabetic() && (b.len() == 1 || b[1] == b'/') {
            let d = (b[0] as char).to_ascii_uppercase();
            let tail = &rest[1..];
            return Some(if tail.is_empty() { format!("{d}:/") } else { format!("{d}:{tail}") });
        }
        None
    };
    if let Some(r) = p.strip_prefix("/cygdrive/").or_else(|| p.strip_prefix("/mnt/")) {
        if let Some(s) = drive_form(r) {
            return Some(s);
        }
    }
    if p == "/tmp" || p.starts_with("/tmp/") {
        let t = temp_dir();
        return Some(format!("{}{}", t.to_string_lossy(), &p[4..]));
    }
    drive_form(&p[1..])
}

/// Resolve a path supplied by a user/script against `cwd`.
///
/// Rules (in order): POSIX translations from [`posix_to_windows`]; Windows
/// absolute paths unchanged; other rooted paths (`/etc/x`) are taken on the
/// drive of `cwd` (native Windows semantics); relative paths join `cwd`.
pub fn resolve(cwd: &Path, p: &str) -> PathBuf {
    to_fs_path(resolve_plain(cwd, p))
}

/// Characters Windows doesn't allow in file names. As Cygwin and MSYS2
/// do, they are stored as U+F000 plus the character (`a:b` is `a\u{F03A}b`
/// on disk), so scripts can still make and use such files, and files
/// made by Git Bash/MSYS2 read back the same. So is a blank or a dot at the
/// end of a name, which Windows drops: `a.txt ` would be `a.txt`, and ` ` the
/// folder it is in.
fn fs_special(b: &[u8], i: usize) -> bool {
    let sep = |c: u8| c == b'/' || c == b'\\';
    let starts = |i: usize| i == 0 || sep(b[i - 1]);
    match b[i] {
        b'"' | b'*' | b':' | b'<' | b'>' | b'?' | b'|' => true,
        b' ' => b.get(i + 1).is_none_or(|&c| sep(c)),
        // (Not `.` and `..`.)
        b'.' => b.get(i + 1).is_none_or(|&c| sep(c)) && !starts(i) && !(b[i - 1] == b'.' && starts(i - 1)),
        _ => false,
    }
}

/// Map those in the components after the root (drive, UNC share).
pub fn to_fs_path(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    let b = s.as_bytes();
    // \\?\ and \\.\ paths are for Windows as they are.
    if s.starts_with(r"\\?\") || s.starts_with(r"\\.\") || s.starts_with("//?/") || s.starts_with("//./") {
        return p;
    }
    let root = if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        2
    } else if b.len() >= 2 && matches!(b[0], b'/' | b'\\') && matches!(b[1], b'/' | b'\\') {
        // //server/share
        let mut seps = 0;
        let mut end = b.len();
        for (i, &c) in b.iter().enumerate().skip(2) {
            if c == b'/' || c == b'\\' {
                seps += 1;
                if seps == 2 {
                    end = i;
                    break;
                }
            }
        }
        end
    } else {
        0
    };
    let b = &b[root..];
    if !(0..b.len()).any(|i| fs_special(b, i)) {
        return p;
    }
    let mut out = String::with_capacity(s.len() + 8);
    out.push_str(&s[..root]);
    for (i, c) in s[root..].char_indices() {
        if fs_special(b, i) {
            out.push(char::from_u32(0xF000 + c as u32).unwrap_or(c));
        } else {
            out.push(c);
        }
    }
    PathBuf::from(out)
}

/// `base` joined with a relative name as it is on disk: `a:b` is a name
/// (Path::join would take it for drive A:), reserved characters mapped.
pub fn join_name(base: &Path, rel: &str) -> PathBuf {
    let b = rel.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        let mut s = base.as_os_str().to_os_string();
        if !s.is_empty() && !s.to_string_lossy().ends_with(['/', '\\']) {
            s.push("\\");
        }
        s.push(rel);
        return to_fs_path(PathBuf::from(s));
    }
    to_fs_path(base.join(rel))
}

/// What a symbolic link to `target` has to hold: a Windows path, with the
/// stand-ins of [`to_fs_path`].
pub fn link_text(target: &str) -> String {
    let t = posix_to_windows(target).unwrap_or_else(|| target.to_string());
    let t = if is_windows_absolute(&t) {
        to_fs_path(PathBuf::from(t)).to_string_lossy().into_owned()
    } else {
        // `a:b` is a name, not a drive.
        to_fs_path(PathBuf::from(format!("./{t}"))).to_string_lossy()[2..].to_string()
    };
    t.replace('/', "\\")
}

/// A file name as read from disk, with the private-use stand-ins (see
/// [`to_fs_path`]) turned back into `:`, `*`, ...
pub fn from_fs_name(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.chars().any(|c| matches!(c as u32, 0xF020 | 0xF022 | 0xF02A | 0xF02E | 0xF03A | 0xF03C | 0xF03E | 0xF03F | 0xF07C)) {
        return std::borrow::Cow::Borrowed(s);
    }
    std::borrow::Cow::Owned(
        s.chars()
            .map(|c| match c as u32 {
                v @ (0xF020 | 0xF022 | 0xF02A | 0xF02E | 0xF03A | 0xF03C | 0xF03E | 0xF03F | 0xF07C) => char::from_u32(v - 0xF000).unwrap_or(c),
                _ => c,
            })
            .collect(),
    )
}

fn resolve_plain(cwd: &Path, p: &str) -> PathBuf {
    if p.is_empty() {
        return cwd.to_path_buf();
    }
    if let Some(w) = posix_to_windows(p) {
        return PathBuf::from(w);
    }
    if is_windows_absolute(p) {
        return PathBuf::from(p);
    }
    if p.starts_with('/') || p.starts_with('\\') {
        let c = cwd.to_string_lossy();
        let b = c.as_bytes();
        if b.len() >= 2 && b[1] == b':' {
            return PathBuf::from(format!("{}{}", &c[..2], p));
        }
        return PathBuf::from(p);
    }
    let b = p.as_bytes();
    if b.len() == 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        // A bare drive ("D:"): that drive's current directory.
        return PathBuf::from(p);
    }
    // Anything else is a name: "a:b" is a file (stored as a\u{F03A}b), not
    // Windows' drive-relative "b on drive A:", which scripts never mean
    // (Path::join would take it as one, so join the text).
    if b.len() > 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return join_name(cwd, p);
    }
    cwd.join(p)
}

/// Replace backslashes with forward slashes.
pub fn to_slash(s: &str) -> String {
    s.replace('\\', "/")
}

/// A named pipe path such as process substitution hands out
/// (`//./pipe/...`, `\\.\pipe\...`).
pub fn is_pipe_path(p: &Path) -> bool {
    let s = p.to_string_lossy();
    let s = s.replace('\\', "/").to_ascii_lowercase();
    s.starts_with("//./pipe/") || s.starts_with("//?/pipe/")
}

/// Open an output file: create/truncate it (or append). A named pipe is
/// opened as it is (it can be neither created nor truncated).
pub fn create_file(p: &Path, append: bool) -> io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    if is_pipe_path(p) {
        o.write(true);
    } else if append {
        o.append(true).create(true);
    } else {
        o.write(true).create(true).truncate(true);
    }
    o.open(p)
}

/// Display form of a path: forward slashes, no `\\?\` prefix.
pub fn display_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    let s = from_fs_name(&s);
    let s = s.strip_prefix(r"\\?\UNC\").map(|r| format!(r"\\{r}")).unwrap_or_else(|| {
        s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
    });
    to_slash(&s)
}

/// Lexically normalise a path: resolve `.` and `..`, collapse separators,
/// use `/`. Does not touch the filesystem.
pub fn normalize(p: &str) -> String {
    let s = to_slash(p);
    let (prefix, rest) = split_root(&s);
    let mut parts: Vec<&str> = Vec::new();
    for comp in rest.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                if matches!(parts.last(), Some(l) if *l != "..") {
                    parts.pop();
                } else if prefix.is_empty() {
                    parts.push("..");
                }
            }
            c => parts.push(c),
        }
    }
    let joined = parts.join("/");
    if prefix.is_empty() {
        if joined.is_empty() { ".".to_string() } else { joined }
    } else {
        format!("{prefix}{joined}")
    }
}

/// Split `C:/a/b` into (`C:/`, `a/b`), `//srv/share/x` into (`//srv/share/`, `x`),
/// `/x` into (`/`, `x`), `a/b` into (``, `a/b`).
pub fn split_root(s: &str) -> (&str, &str) {
    let b = s.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        if b.len() >= 3 && b[2] == b'/' {
            return (&s[..3], &s[3..]);
        }
        return (&s[..2], &s[2..]);
    }
    if s.starts_with("//") {
        // //server/share/
        let mut idx = 2;
        let mut seen = 0;
        while idx < b.len() {
            if b[idx] == b'/' {
                seen += 1;
                if seen == 2 {
                    return (&s[..=idx], &s[idx + 1..]);
                }
            }
            idx += 1;
        }
        return (s, "");
    }
    if s.starts_with('/') {
        return (&s[..1], &s[1..]);
    }
    ("", s)
}

/// Format an io::Error the way coreutils do ("No such file or directory").
pub fn strerror(e: &io::Error) -> String {
    use io::ErrorKind::*;
    if is_not_found(e) {
        return "No such file or directory".into();
    }
    match e.kind() {
        NotFound => "No such file or directory".into(),
        PermissionDenied => "Permission denied".into(),
        AlreadyExists => "File exists".into(),
        IsADirectory => "Is a directory".into(),
        NotADirectory => "Not a directory".into(),
        DirectoryNotEmpty => "Directory not empty".into(),
        BrokenPipe => "Broken pipe".into(),
        ArgumentListTooLong => "Argument list too long".into(),
        InvalidInput => "Invalid argument".into(),
        _ => {
            let s = e.to_string();
            // Strip " (os error N)" noise.
            match s.find(" (os error") {
                Some(i) => s[..i].to_string(),
                None => s,
            }
        }
    }
}

/// "No such file": also a name Windows cannot have (`*`, `?`, `<`...,
/// ERROR_INVALID_NAME), which therefore does not exist.
pub fn is_not_found(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(123)
}

/// True if this error means the reader went away (e.g. `cmd | head`).
pub fn is_broken_pipe(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::BrokenPipe || e.raw_os_error() == Some(232) || e.raw_os_error() == Some(109)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translate() {
        assert_eq!(posix_to_windows("/c/Users/x").unwrap(), "C:/Users/x");
        assert_eq!(posix_to_windows("/d").unwrap(), "D:/");
        assert_eq!(posix_to_windows("/cygdrive/e/foo").unwrap(), "E:/foo");
        assert_eq!(posix_to_windows("/usr/bin"), None);
        assert_eq!(posix_to_windows("/dev/null").unwrap(), NULL_DEVICE);
        assert!(posix_to_windows("/tmp/a").unwrap().ends_with("/a"));
    }

    #[test]
    fn resolving() {
        let cwd = Path::new("M:/work");
        assert_eq!(resolve(cwd, "a/b"), Path::new("M:/work").join("a/b"));
        assert_eq!(resolve(cwd, "/etc/x"), PathBuf::from("M:/etc/x"));
        assert_eq!(resolve(cwd, "C:/x"), PathBuf::from("C:/x"));
    }

    #[test]
    fn normalizing() {
        assert_eq!(normalize("C:\\a\\..\\b\\.\\c"), "C:/b/c");
        assert_eq!(normalize("a/../../b"), "../b");
        assert_eq!(normalize("/a//b/"), "/a/b");
        assert_eq!(normalize("//srv/sh/a/../b"), "//srv/sh/b");
        assert_eq!(normalize("./"), ".");
    }
}
