//! POSIX-flavoured metadata synthesized from Windows file information:
//! mode bits, file types, link targets, identities.

use std::fs::Metadata;
use std::os::windows::fs::MetadataExt;
use std::path::Path;

use crate::win;

pub const S_IFMT: u32 = 0o170000;
pub const S_IFSOCK: u32 = 0o140000;
pub const S_IFLNK: u32 = 0o120000;
pub const S_IFREG: u32 = 0o100000;
pub const S_IFBLK: u32 = 0o060000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFCHR: u32 = 0o020000;
pub const S_IFIFO: u32 = 0o010000;

/// Extensions that make a file executable (PATHEXT subset).
pub const EXEC_EXTS: [&str; 5] = ["exe", "com", "bat", "cmd", "ps1"];

/// Extension of a file name (without dot), if any.
pub fn extension(name: &str) -> Option<&str> {
    let base = crate::common::base_name(name);
    let i = base.rfind('.')?;
    if i == 0 { None } else { Some(&base[i + 1..]) }
}

/// True if the name has an executable extension.
pub fn is_exec_ext(name: &str) -> bool {
    match extension(name) {
        Some(e) => EXEC_EXTS.iter().any(|x| x.eq_ignore_ascii_case(e)),
        None => false,
    }
}

/// Names worth opening to look for `#!` (no extension, or a script
/// extension). Used by `ls` to avoid opening every file.
pub fn script_candidate(name: &str) -> bool {
    match extension(name) {
        None => true,
        Some(e) => {
            const S: [&str; 14] =
                ["sh", "bash", "zsh", "ksh", "dash", "py", "pl", "rb", "awk", "sed", "tcl", "lua", "php", "js"];
            S.iter().any(|x| x.eq_ignore_ascii_case(e))
        }
    }
}

/// True if the file begins with `#!`.
pub fn has_shebang(path: &Path) -> bool {
    use std::io::Read;
    let mut b = [0u8; 2];
    match std::fs::File::open(path) {
        Ok(mut f) => matches!(f.read(&mut b), Ok(2)) && &b == b"#!",
        Err(_) => false,
    }
}

/// How hard to try when deciding the `x` bit of regular files.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExecCheck {
    /// Extension rule, plus `#!` check for any non-empty file.
    Full,
    /// Extension rule, plus `#!` check only for [`script_candidate`] names.
    Heuristic,
    /// Extension rule only.
    ExtOnly,
}

/// Windows attribute bits.
#[inline]
pub fn attrs(md: &Metadata) -> u32 {
    md.file_attributes()
}

#[inline]
pub fn is_readonly_attr(md: &Metadata) -> bool {
    md.file_attributes() & win::FILE_ATTRIBUTE_READONLY != 0
}

/// HIDDEN+SYSTEM files are hidden from `ls` unless `-a`.
#[inline]
pub fn is_hidden_system(md: &Metadata) -> bool {
    let a = md.file_attributes();
    a & (win::FILE_ATTRIBUTE_HIDDEN | win::FILE_ATTRIBUTE_SYSTEM) == (win::FILE_ATTRIBUTE_HIDDEN | win::FILE_ATTRIBUTE_SYSTEM)
}

/// Synthesize `st_mode` for a path. `md` should come from
/// `symlink_metadata` (to report links) or `metadata` (to follow them).
pub fn mode_of(path: &Path, md: &Metadata, check: ExecCheck) -> u32 {
    let ft = md.file_type();
    if ft.is_symlink() {
        return S_IFLNK | 0o777;
    }
    if ft.is_dir() {
        // The READONLY attribute on directories is mostly meaningless on
        // Windows; keep the conventional mode.
        return S_IFDIR | 0o755;
    }
    if !ft.is_file() {
        return S_IFCHR | 0o666;
    }
    let mut m = S_IFREG | 0o644;
    if is_readonly_attr(md) {
        m &= !0o222;
    }
    let name = path.as_os_str().to_string_lossy();
    let exec = is_exec_ext(&name)
        || (md.len() >= 2
            && match check {
                ExecCheck::Full => has_shebang(path),
                ExecCheck::Heuristic => script_candidate(&name) && has_shebang(path),
                ExecCheck::ExtOnly => false,
            });
    if exec {
        m |= 0o111;
    }
    m
}

/// Mode for a special device name (`/dev/null` etc.).
pub fn dev_mode() -> u32 {
    S_IFCHR | 0o666
}

/// `-rwxr-xr-x` style string.
pub fn mode_string(mode: u32) -> String {
    let mut s = String::with_capacity(10);
    s.push(type_char(mode));
    let bits = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    for (b, c) in bits {
        s.push(if mode & b != 0 { c } else { '-' });
    }
    s
}

/// File type letter used by `ls -l`.
pub fn type_char(mode: u32) -> char {
    match mode & S_IFMT {
        S_IFDIR => 'd',
        S_IFLNK => 'l',
        S_IFCHR => 'c',
        S_IFBLK => 'b',
        S_IFIFO => 'p',
        S_IFSOCK => 's',
        _ => '-',
    }
}

/// Seconds + nanoseconds since the Unix epoch for a FILETIME tick count.
pub fn ticks_to_unix(t: u64) -> (i64, u32) {
    const EPOCH_DIFF: i64 = 11_644_473_600; // seconds 1601→1970
    let secs = (t / 10_000_000) as i64 - EPOCH_DIFF;
    let nsec = ((t % 10_000_000) * 100) as u32;
    (secs, nsec)
}

/// Unix time → FILETIME ticks.
pub fn unix_to_ticks(secs: i64, nsec: u32) -> u64 {
    const EPOCH_DIFF: i64 = 11_644_473_600;
    ((secs + EPOCH_DIFF).max(0) as u64) * 10_000_000 + (nsec / 100) as u64
}

/// Modification time (secs, nsecs).
#[inline]
pub fn mtime(md: &Metadata) -> (i64, u32) {
    ticks_to_unix(md.last_write_time())
}

/// Access time.
#[inline]
pub fn atime(md: &Metadata) -> (i64, u32) {
    ticks_to_unix(md.last_access_time())
}

/// Creation (birth) time.
#[inline]
pub fn btime(md: &Metadata) -> (i64, u32) {
    ticks_to_unix(md.creation_time())
}

/// Convert a SystemTime to (secs, nsecs) since the epoch.
pub fn systime_unix(t: std::time::SystemTime) -> (i64, u32) {
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            let mut s = -(d.as_secs() as i64);
            let mut n = d.subsec_nanos();
            if n > 0 {
                s -= 1;
                n = 1_000_000_000 - n;
            }
            (s, n)
        }
    }
}

/// (secs, nsecs) → SystemTime.
pub fn unix_systime(secs: i64, nsec: u32) -> std::time::SystemTime {
    use std::time::{Duration, UNIX_EPOCH};
    if secs >= 0 {
        UNIX_EPOCH + Duration::new(secs as u64, nsec)
    } else {
        UNIX_EPOCH - Duration::new((-secs) as u64, 0) + Duration::new(0, nsec)
    }
}

/// Clean up a raw link target for display: strip `\\?\` / `\??\`
/// prefixes, use forward slashes.
pub fn clean_target(t: &Path) -> String {
    let s = t.to_string_lossy();
    let s = s
        .strip_prefix(r"\??\UNC\")
        .map(|r| format!(r"\\{r}"))
        .or_else(|| s.strip_prefix(r"\??\").map(|r| r.to_string()))
        .unwrap_or_else(|| s.to_string());
    qcore::display_path(Path::new(&s))
}

/// Target of a symlink or junction, cleaned for display.
pub fn link_target(path: &Path) -> Option<String> {
    std::fs::read_link(path).ok().map(|t| clean_target(&t))
}

/// (volume serial, file index) identity of a path.
pub fn file_id(path: &Path, follow: bool) -> Option<(u64, u64)> {
    let i = win::file_info(path, follow).ok()?;
    Some((i.dwVolumeSerialNumber as u64, ((i.nFileIndexHigh as u64) << 32) | i.nFileIndexLow as u64))
}

/// Same underlying file?
pub fn same_file(a: &Path, b: &Path) -> bool {
    match (file_id(a, true), file_id(b, true)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// Executable by the `test -x` rule: directories, PATHEXT extensions,
/// `#!` scripts.
pub fn is_executable(path: &Path, md: &Metadata) -> bool {
    if md.is_dir() {
        return true;
    }
    let name = path.as_os_str().to_string_lossy();
    is_exec_ext(&name) || (md.is_file() && md.len() >= 2 && has_shebang(path))
}

/// Writable by the `test -w` rule: not READONLY (directories always).
pub fn is_writable(md: &Metadata) -> bool {
    md.is_dir() || !is_readonly_attr(md)
}

/// Readable: we can open it (directories always).
pub fn is_readable(path: &Path, md: &Metadata) -> bool {
    md.is_dir() || std::fs::File::open(path).is_ok()
}

/// Clear the READONLY attribute on a path (best effort).
pub fn clear_readonly(path: &Path) -> std::io::Result<()> {
    let md = std::fs::symlink_metadata(path)?;
    let mut p = md.permissions();
    if p.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        std::fs::set_permissions(path, p)?;
    }
    Ok(())
}

/// Set or clear the READONLY attribute.
pub fn set_readonly(path: &Path, ro: bool) -> std::io::Result<()> {
    let md = std::fs::metadata(path)?;
    let mut p = md.permissions();
    if p.readonly() != ro {
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(ro);
        std::fs::set_permissions(path, p)?;
    }
    Ok(())
}

/// Number of hard links (opens the file; use sparingly).
pub fn nlink(path: &Path) -> u64 {
    win::file_info(path, false).map(|i| i.nNumberOfLinks as u64).unwrap_or(1)
}

/// File index ("inode") of a path.
pub fn inode(path: &Path) -> u64 {
    file_id(path, false).map(|x| x.1).unwrap_or(0)
}

/// Allocated size estimate in bytes (rounded up to 4 KiB clusters).
pub fn alloc_size(len: u64) -> u64 {
    len.div_ceil(4096) * 4096
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::TempDir;

    #[test]
    fn modes() {
        let t = TempDir::new("meta");
        let f = t.write("a.txt", b"hello");
        let md = std::fs::symlink_metadata(&f).unwrap();
        assert_eq!(mode_string(mode_of(&f, &md, ExecCheck::Full)), "-rw-r--r--");
        let s = t.write("script", b"#!/bin/sh\necho");
        let md = std::fs::symlink_metadata(&s).unwrap();
        assert_eq!(mode_string(mode_of(&s, &md, ExecCheck::Heuristic)), "-rwxr-xr-x");
        let e = t.write("x.EXE", b"MZ");
        let md = std::fs::symlink_metadata(&e).unwrap();
        assert_eq!(mode_string(mode_of(&e, &md, ExecCheck::ExtOnly)), "-rwxr-xr-x");
        set_readonly(&f, true).unwrap();
        let md = std::fs::symlink_metadata(&f).unwrap();
        assert_eq!(mode_string(mode_of(&f, &md, ExecCheck::Full)), "-r--r--r--");
        let md = std::fs::symlink_metadata(t.path()).unwrap();
        assert_eq!(mode_string(mode_of(t.path(), &md, ExecCheck::Full)), "drwxr-xr-x");
        assert!(same_file(&f, &t.path().join("./a.txt")));
        assert!(!same_file(&f, &s));
    }

    #[test]
    fn ticks() {
        let t = unix_to_ticks(1_700_000_000, 500);
        assert_eq!(ticks_to_unix(t), (1_700_000_000, 500));
    }
}
