//! Unix file modes on Windows, stored as WSL stores them: the extended
//! attribute `$LXMOD` (st_mode, 4 bytes little-endian) on the file itself.
//! WSL and other tools that read WSL metadata see the same modes.
//!
//! Most files never get one: `chmod` stores a mode only when it differs
//! from what qpsh derives anyway (extension, `#!`, read-only attribute).
//!
//! Reading is one call by name, without opening the file:
//! NtQueryInformationByName(FileStatLxInformation) returns the mode only if
//! the file has one (NTFS and ReFS read `$LXMOD` themselves, and a file
//! with no EAs costs what any stat costs). Where that information class is
//! not supported (Windows before 10 1803, other file systems), the
//! fallback opens the file once, checks its EaSize and asks for `$LXMOD`
//! alone into a small buffer.

use std::ffi::c_void;
use std::io;
use std::path::Path;

type Handle = *mut c_void;

#[repr(C)]
struct UnicodeString {
    len: u16,
    max: u16,
    buf: *mut u16,
}

#[repr(C)]
struct ObjectAttributes {
    len: u32,
    root: Handle,
    name: *const UnicodeString,
    attrs: u32,
    sd: *mut c_void,
    sqos: *mut c_void,
}

#[repr(C)]
struct IoStatus {
    status: usize,
    info: usize,
}

/// FILE_STAT_LX_INFORMATION
#[repr(C)]
#[derive(Default)]
struct StatLx {
    file_id: i64,
    creation: i64,
    access: i64,
    write: i64,
    change: i64,
    alloc: i64,
    eof: i64,
    attrs: u32,
    reparse: u32,
    links: u32,
    access_mask: u32,
    lx_flags: u32,
    uid: u32,
    gid: u32,
    mode: u32,
    dev_major: u32,
    dev_minor: u32,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationByName(oa: *const ObjectAttributes, io: *mut IoStatus, buf: *mut c_void, len: u32, class: i32) -> i32;
    fn NtQueryInformationFile(h: Handle, io: *mut IoStatus, buf: *mut c_void, len: u32, class: i32) -> i32;
    fn NtQueryEaFile(h: Handle, io: *mut IoStatus, buf: *mut c_void, len: u32, single: u8, list: *const c_void, list_len: u32, index: *const u32, restart: u8) -> i32;
    fn NtSetEaFile(h: Handle, io: *mut IoStatus, buf: *const c_void, len: u32) -> i32;
    fn NtQueryDirectoryFile(h: Handle, event: Handle, apc: *mut c_void, apc_ctx: *mut c_void, io: *mut IoStatus, buf: *mut c_void, len: u32, class: i32, single: u8, name: *const UnicodeString, restart: u8) -> i32;
    fn RtlDosPathNameToNtPathName_U_WithStatus(dos: *const u16, nt: *mut UnicodeString, part: *mut *mut u16, rel: *mut c_void) -> i32;
    fn RtlFreeUnicodeString(s: *mut UnicodeString);
    fn RtlNtStatusToDosError(st: i32) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *mut c_void, disp: u32, flags: u32, tmpl: Handle) -> Handle;
    fn CloseHandle(h: Handle) -> i32;
}

const FILE_STAT_LX_INFORMATION: i32 = 70;
const FILE_EA_INFORMATION: i32 = 7;
const LX_FILE_METADATA_HAS_MODE: u32 = 0x4;
const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const FILE_READ_EA: u32 = 0x8;
const FILE_WRITE_EA: u32 = 0x10;
const FILE_READ_ATTRIBUTES: u32 = 0x80;
const SHARE_ALL: u32 = 7;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const INVALID_HANDLE: Handle = -1isize as Handle;
const STATUS_INVALID_INFO_CLASS: i32 = 0xC000_0003u32 as i32;
const STATUS_NOT_IMPLEMENTED: i32 = 0xC000_0002u32 as i32;
const STATUS_INVALID_PARAMETER: i32 = 0xC000_000Du32 as i32;
const STATUS_NOT_SUPPORTED: i32 = 0xC000_00BBu32 as i32;
const STATUS_NAME_NOT_FOUND: i32 = 0xC000_0034u32 as i32;
const STATUS_PATH_NOT_FOUND: i32 = 0xC000_003Au32 as i32;
const STATUS_NAME_INVALID: i32 = 0xC000_0033u32 as i32;
const STATUS_NOT_A_DIRECTORY: i32 = 0xC000_0103u32 as i32;
/// The volume has no extended attributes (FAT, exFAT, some shares).
pub const STATUS_EAS_NOT_SUPPORTED: i32 = 0xC000_004Fu32 as i32;

const EA_NAME: &[u8] = b"$LXMOD";

fn wide(p: &Path) -> Vec<u16> {
    crate::wide_path(p)
}

/// What one by-name query tells about a file (links followed).
#[derive(Clone, Copy, Debug)]
pub struct Stat {
    pub attrs: u32,
    pub size: u64,
    pub links: u32,
    /// The stored mode, if any.
    pub mode: Option<u32>,
}

const REPARSE_POINT: u32 = 0x400;

pub enum StatError {
    NotFound,
    /// This file system (or Windows version) can't answer by name: use
    /// another way.
    Unsupported,
    Other,
}

/// Attributes, size and stored mode of `path` (absolute) in one call,
/// without opening the file: cheaper than CreateFile + query + close. Not
/// for symbolic links: Windows answers for the link itself.
pub fn stat(path: &Path) -> Result<Stat, StatError> {
    if !path.is_absolute() {
        return Err(StatError::Unsupported);
    }
    let (status, st) = query_by_name(&wide(path));
    match status {
        0 if st.attrs & REPARSE_POINT != 0 => Err(StatError::Unsupported),
        0 => Ok(Stat { attrs: st.attrs, size: st.eof.max(0) as u64, links: st.links, mode: (st.lx_flags & LX_FILE_METADATA_HAS_MODE != 0).then_some(st.mode) }),
        STATUS_INVALID_INFO_CLASS | STATUS_NOT_IMPLEMENTED | STATUS_INVALID_PARAMETER | STATUS_NOT_SUPPORTED => Err(StatError::Unsupported),
        // Object name not found / path not found / invalid name / not a directory.
        STATUS_NAME_NOT_FOUND | STATUS_PATH_NOT_FOUND | STATUS_NAME_INVALID | STATUS_NOT_A_DIRECTORY => Err(StatError::NotFound),
        _ => Err(StatError::Other),
    }
}

fn query_by_name(w: &[u16]) -> (i32, StatLx) {
    let mut st = StatLx::default();
    let mut nt = UnicodeString { len: 0, max: 0, buf: std::ptr::null_mut() };
    // SAFETY: NUL-terminated input; `nt` is freed below.
    if unsafe { RtlDosPathNameToNtPathName_U_WithStatus(w.as_ptr(), &mut nt, std::ptr::null_mut(), std::ptr::null_mut()) } < 0 {
        return (STATUS_INVALID_PARAMETER, st);
    }
    let oa = ObjectAttributes { len: std::mem::size_of::<ObjectAttributes>() as u32, root: std::ptr::null_mut(), name: &nt, attrs: OBJ_CASE_INSENSITIVE, sd: std::ptr::null_mut(), sqos: std::ptr::null_mut() };
    let mut io = IoStatus { status: 0, info: 0 };
    // SAFETY: valid attributes and an output buffer of the class's size.
    let status = unsafe { NtQueryInformationByName(&oa, &mut io, &mut st as *mut StatLx as *mut c_void, std::mem::size_of::<StatLx>() as u32, FILE_STAT_LX_INFORMATION) };
    // SAFETY: allocated by RtlDosPathNameToNtPathName_U_WithStatus.
    unsafe { RtlFreeUnicodeString(&mut nt) };
    (status, st)
}

/// The mode stored on `path` (an absolute path; links are followed), if it
/// has one.
pub fn get_mode(path: &Path) -> Option<u32> {
    if !path.is_absolute() {
        return None;
    }
    let w = wide(path);
    let (status, st) = query_by_name(&w);
    match status {
        0 if st.attrs & REPARSE_POINT != 0 => get_mode_by_handle(&w),
        0 => (st.lx_flags & LX_FILE_METADATA_HAS_MODE != 0).then_some(st.mode),
        STATUS_INVALID_INFO_CLASS | STATUS_NOT_IMPLEMENTED | STATUS_INVALID_PARAMETER | STATUS_NOT_SUPPORTED => get_mode_by_handle(&w),
        _ => None,
    }
}

/// Fallback: EaSize first (no EAs, no query), then `$LXMOD` alone.
fn get_mode_by_handle(w: &[u16]) -> Option<u32> {
    // SAFETY: NUL-terminated name; the handle is closed below.
    let h = unsafe { CreateFileW(w.as_ptr(), FILE_READ_EA | FILE_READ_ATTRIBUTES, SHARE_ALL, std::ptr::null_mut(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, std::ptr::null_mut()) };
    if h == INVALID_HANDLE {
        return None;
    }
    let r = (|| {
        let mut io = IoStatus { status: 0, info: 0 };
        let mut ea_size: u32 = 0;
        // SAFETY: FILE_EA_INFORMATION is one ULONG.
        if unsafe { NtQueryInformationFile(h, &mut io, &mut ea_size as *mut u32 as *mut c_void, 4, FILE_EA_INFORMATION) } < 0 || ea_size == 0 {
            return None;
        }
        // FILE_GET_EA_INFORMATION { NextEntryOffset, EaNameLength, EaName }
        let mut list = [0u32; 4];
        let lb = bytes_of(&mut list);
        lb[4] = EA_NAME.len() as u8;
        lb[5..5 + EA_NAME.len()].copy_from_slice(EA_NAME);
        let mut out = [0u32; 16];
        // SAFETY: aligned buffers of the given sizes.
        let st = unsafe { NtQueryEaFile(h, &mut io, out.as_mut_ptr() as *mut c_void, 64, 1, list.as_ptr() as *const c_void, 12, std::ptr::null(), 1) };
        if st < 0 {
            return None;
        }
        // FILE_FULL_EA_INFORMATION { Next, Flags, NameLength, ValueLength, Name\0, Value }
        let ob = bytes_of(&mut out);
        let (name_len, value_len) = (ob[5] as usize, u16::from_le_bytes([ob[6], ob[7]]) as usize);
        let v = 8 + name_len + 1;
        (value_len == 4 && v + 4 <= ob.len()).then(|| u32::from_le_bytes([ob[v], ob[v + 1], ob[v + 2], ob[v + 3]]))
    })();
    // SAFETY: a handle we opened.
    unsafe { CloseHandle(h) };
    r
}

fn bytes_of(a: &mut [u32]) -> &mut [u8] {
    // SAFETY: u32 has no padding; the byte view covers the same memory.
    unsafe { std::slice::from_raw_parts_mut(a.as_mut_ptr() as *mut u8, a.len() * 4) }
}

/// Store `mode` (st_mode: type and permission bits) on `path`, or remove
/// the stored mode (`None`). A volume without extended attributes gives
/// an error with raw OS code `STATUS_EAS_NOT_SUPPORTED` mapped to
/// ERROR_EAS_NOT_SUPPORTED (282).
pub fn set_mode(path: &Path, mode: Option<u32>) -> io::Result<()> {
    let w = wide(path);
    // SAFETY: NUL-terminated name; the handle is closed below.
    let h = unsafe { CreateFileW(w.as_ptr(), FILE_WRITE_EA, SHARE_ALL, std::ptr::null_mut(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, std::ptr::null_mut()) };
    if h == INVALID_HANDLE {
        return Err(io::Error::last_os_error());
    }
    let mut buf = [0u32; 5];
    let b = bytes_of(&mut buf);
    b[5] = EA_NAME.len() as u8;
    let value_len: u16 = if mode.is_some() { 4 } else { 0 };
    b[6..8].copy_from_slice(&value_len.to_le_bytes());
    b[8..8 + EA_NAME.len()].copy_from_slice(EA_NAME);
    if let Some(m) = mode {
        b[15..19].copy_from_slice(&m.to_le_bytes());
    }
    let len = 8 + EA_NAME.len() as u32 + 1 + value_len as u32;
    let mut io = IoStatus { status: 0, info: 0 };
    // SAFETY: an aligned FILE_FULL_EA_INFORMATION of `len` bytes.
    let st = unsafe { NtSetEaFile(h, &mut io, buf.as_ptr() as *const c_void, len) };
    // SAFETY: a handle we opened.
    unsafe { CloseHandle(h) };
    if st < 0 {
        // SAFETY: plain status conversion.
        return Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(st) } as i32));
    }
    Ok(())
}

/// The entries of `dir` that have extended attributes (lowercase names),
/// from one pass over the directory: FILE_FULL_DIR_INFORMATION carries
/// each entry's EaSize, so a listing needs no per-file query for files
/// without EAs (nearly all). Reparse points (where that field holds the
/// tag) count as having EAs. None if the directory can't be read.
pub fn names_with_eas(dir: &Path) -> Option<std::collections::HashSet<String>> {
    const FILE_LIST_DIRECTORY: u32 = 1;
    const FILE_FULL_DIRECTORY_INFORMATION: i32 = 2;
    const STATUS_NO_MORE_FILES: i32 = 0x8000_0006u32 as i32;
    const REPARSE: u32 = 0x400;
    let w = wide(dir);
    // SAFETY: NUL-terminated name; the handle is closed below.
    let h = unsafe { CreateFileW(w.as_ptr(), FILE_LIST_DIRECTORY, SHARE_ALL, std::ptr::null_mut(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, std::ptr::null_mut()) };
    if h == INVALID_HANDLE {
        return None;
    }
    let mut set = std::collections::HashSet::new();
    let mut buf = vec![0u64; 8192];
    let mut first = true;
    let ok = loop {
        let mut io = IoStatus { status: 0, info: 0 };
        // SAFETY: an aligned buffer of the given size.
        let st = unsafe { NtQueryDirectoryFile(h, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), &mut io, buf.as_mut_ptr() as *mut c_void, (buf.len() * 8) as u32, FILE_FULL_DIRECTORY_INFORMATION, 0, std::ptr::null(), first as u8) };
        first = false;
        if st == STATUS_NO_MORE_FILES {
            break true;
        }
        if st < 0 {
            break false;
        }
        // SAFETY: the byte view of our own buffer.
        let b = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, buf.len() * 8) };
        let mut off = 0usize;
        loop {
            let rd = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
            let next = rd(off) as usize;
            let (attrs, name_len, ea) = (rd(off + 56), rd(off + 60) as usize, rd(off + 64));
            if (ea != 0 || attrs & REPARSE != 0) && off + 68 + name_len <= b.len() {
                let name: Vec<u16> = b[off + 68..off + 68 + name_len].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                set.insert(String::from_utf16_lossy(&name).to_lowercase());
            }
            if next == 0 {
                break;
            }
            off += next;
        }
    };
    // SAFETY: a handle we opened.
    unsafe { CloseHandle(h) };
    ok.then_some(set)
}

/// ERROR_EAS_NOT_SUPPORTED: the volume can't store modes.
pub fn is_unsupported(e: &io::Error) -> bool {
    e.raw_os_error() == Some(282)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_read_remove_and_scan() {
        let d = std::env::temp_dir().join(format!("qcore-lxmeta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for n in ["plain.txt", "Moded.txt", "other"] {
            std::fs::write(d.join(n), b"x").unwrap();
        }
        assert_eq!(get_mode(&d.join("plain.txt")), None);
        set_mode(&d.join("Moded.txt"), Some(0o100750)).unwrap();
        assert_eq!(get_mode(&d.join("Moded.txt")), Some(0o100750));
        let names = names_with_eas(&d).unwrap();
        assert_eq!(names.into_iter().collect::<Vec<_>>(), vec!["moded.txt".to_string()]);
        set_mode(&d.join("Moded.txt"), None).unwrap();
        assert_eq!(get_mode(&d.join("Moded.txt")), None);
        assert!(names_with_eas(&d).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
