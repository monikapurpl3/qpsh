//! Minimal Win32 FFI (std lacks these) plus safe wrappers.
#![allow(non_snake_case, non_camel_case_types, clippy::upper_case_acronyms)]

use std::ffi::{OsStr, c_void};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::OnceLock;

pub type HANDLE = *mut c_void;
pub type BOOL = i32;

pub const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct FILETIME {
    pub lo: u32,
    pub hi: u32,
}

impl FILETIME {
    /// 100 ns ticks since 1601-01-01.
    pub fn ticks(&self) -> u64 {
        ((self.hi as u64) << 32) | self.lo as u64
    }
    pub fn from_ticks(t: u64) -> FILETIME {
        FILETIME { lo: t as u32, hi: (t >> 32) as u32 }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct SYSTEMTIME {
    pub wYear: u16,
    pub wMonth: u16,
    pub wDayOfWeek: u16,
    pub wDay: u16,
    pub wHour: u16,
    pub wMinute: u16,
    pub wSecond: u16,
    pub wMilliseconds: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct BY_HANDLE_FILE_INFORMATION {
    pub dwFileAttributes: u32,
    pub ftCreationTime: FILETIME,
    pub ftLastAccessTime: FILETIME,
    pub ftLastWriteTime: FILETIME,
    pub dwVolumeSerialNumber: u32,
    pub nFileSizeHigh: u32,
    pub nFileSizeLow: u32,
    pub nNumberOfLinks: u32,
    pub nFileIndexHigh: u32,
    pub nFileIndexLow: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct FILE_BASIC_INFO {
    pub CreationTime: i64,
    pub LastAccessTime: i64,
    pub LastWriteTime: i64,
    pub ChangeTime: i64,
    pub FileAttributes: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TIME_ZONE_INFORMATION {
    pub Bias: i32,
    pub StandardName: [u16; 32],
    pub StandardDate: SYSTEMTIME,
    pub StandardBias: i32,
    pub DaylightName: [u16; 32],
    pub DaylightDate: SYSTEMTIME,
    pub DaylightBias: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PROCESSENTRY32W {
    pub dwSize: u32,
    pub cntUsage: u32,
    pub th32ProcessID: u32,
    pub th32DefaultHeapID: usize,
    pub th32ModuleID: u32,
    pub cntThreads: u32,
    pub th32ParentProcessID: u32,
    pub pcPriClassBase: i32,
    pub dwFlags: u32,
    pub szExeFile: [u16; 260],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OSVERSIONINFOW {
    pub dwOSVersionInfoSize: u32,
    pub dwMajorVersion: u32,
    pub dwMinorVersion: u32,
    pub dwBuildNumber: u32,
    pub dwPlatformId: u32,
    pub szCSDVersion: [u16; 128],
}

pub const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
pub const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
pub const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

pub const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
pub const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
pub const GENERIC_WRITE: u32 = 0x4000_0000;

pub const SYMBOLIC_LINK_FLAG_DIRECTORY: u32 = 0x1;
pub const SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE: u32 = 0x2;

pub const TH32CS_SNAPPROCESS: u32 = 0x2;
pub const PROCESS_TERMINATE: u32 = 0x1;
pub const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
pub const SYNCHRONIZE: u32 = 0x0010_0000;

const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn GetFileInformationByHandle(h: HANDLE, info: *mut BY_HANDLE_FILE_INFORMATION) -> BOOL;
    pub fn GetFileInformationByHandleEx(h: HANDLE, class: i32, info: *mut c_void, size: u32) -> BOOL;
    pub fn GetDiskFreeSpaceExW(root: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> BOOL;
    pub fn GetLogicalDrives() -> u32;
    pub fn GetDriveTypeW(root: *const u16) -> u32;
    pub fn GetVolumeInformationW(
        root: *const u16,
        name: *mut u16,
        name_len: u32,
        serial: *mut u32,
        max_comp: *mut u32,
        flags: *mut u32,
        fs_name: *mut u16,
        fs_len: u32,
    ) -> BOOL;
    pub fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
    pub fn Process32FirstW(snap: HANDLE, pe: *mut PROCESSENTRY32W) -> BOOL;
    pub fn Process32NextW(snap: HANDLE, pe: *mut PROCESSENTRY32W) -> BOOL;
    pub fn OpenProcess(access: u32, inherit: BOOL, pid: u32) -> HANDLE;
    pub fn TerminateProcess(h: HANDLE, code: u32) -> BOOL;
    pub fn CloseHandle(h: HANDLE) -> BOOL;
    pub fn GetTimeZoneInformation(tz: *mut TIME_ZONE_INFORMATION) -> u32;
    pub fn SystemTimeToTzSpecificLocalTime(
        tz: *const TIME_ZONE_INFORMATION,
        utc: *const SYSTEMTIME,
        local: *mut SYSTEMTIME,
    ) -> BOOL;
    pub fn TzSpecificLocalTimeToSystemTime(
        tz: *const TIME_ZONE_INFORMATION,
        local: *const SYSTEMTIME,
        utc: *mut SYSTEMTIME,
    ) -> BOOL;
    pub fn GetComputerNameExW(format: i32, buf: *mut u16, size: *mut u32) -> BOOL;
    pub fn CreateSymbolicLinkW(link: *const u16, target: *const u16, flags: u32) -> u8;
    pub fn DeviceIoControl(
        h: HANDLE,
        code: u32,
        inbuf: *const c_void,
        inlen: u32,
        outbuf: *mut c_void,
        outlen: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> BOOL;
    pub fn GetLastError() -> u32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    pub fn GetUserNameW(buf: *mut u16, size: *mut u32) -> BOOL;
}

#[link(name = "ntdll")]
unsafe extern "system" {
    pub fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
}

/// NUL-terminated UTF-16 for an OS string.
pub fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// UTF-16 buffer (NUL-terminated or full) to String.
pub fn from_wide(b: &[u16]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    std::ffi::OsString::from_wide(&b[..n]).to_string_lossy().into_owned()
}

/// Current user's account name (cached).
pub fn user_name() -> &'static str {
    static U: OnceLock<String> = OnceLock::new();
    U.get_or_init(|| {
        let mut buf = [0u16; 257];
        let mut n = buf.len() as u32;
        // SAFETY: buffer and size are valid.
        let ok = unsafe { GetUserNameW(buf.as_mut_ptr(), &mut n) };
        if ok != 0 {
            from_wide(&buf)
        } else {
            std::env::var("USERNAME").unwrap_or_else(|_| "user".into())
        }
    })
}

/// DNS host name (short), like `hostname`.
pub fn computer_name(format: i32) -> String {
    let mut buf = [0u16; 512];
    let mut n = buf.len() as u32;
    // SAFETY: valid buffer/size.
    let ok = unsafe { GetComputerNameExW(format, buf.as_mut_ptr(), &mut n) };
    if ok != 0 { from_wide(&buf[..n as usize]) } else { String::from("localhost") }
}

/// (major, minor, build) of the running Windows.
pub fn os_version() -> (u32, u32, u32) {
    let mut v: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
    v.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;
    // SAFETY: v is a properly sized OSVERSIONINFOW.
    unsafe { RtlGetVersion(&mut v) };
    (v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber)
}

fn open_meta(path: &Path, follow: bool) -> io::Result<std::fs::File> {
    let mut flags = FILE_FLAG_BACKUP_SEMANTICS;
    if !follow {
        flags |= FILE_FLAG_OPEN_REPARSE_POINT;
    }
    std::fs::OpenOptions::new().access_mode(0).custom_flags(flags).open(path)
}

/// Volume serial, file index, link count etc. of a path.
pub fn file_info(path: &Path, follow: bool) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let f = open_meta(path, follow)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: handle is valid for the File's lifetime; info is writable.
    let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle() as HANDLE, &mut info) };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(info) }
}

/// File ids from an open handle.
pub fn file_info_handle(f: &std::fs::File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: as above.
    let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle() as HANDLE, &mut info) };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(info) }
}

/// Creation / access / write / change times (FILETIME ticks).
pub fn file_basic_info(path: &Path, follow: bool) -> io::Result<FILE_BASIC_INFO> {
    let f = open_meta(path, follow)?;
    let mut info = FILE_BASIC_INFO::default();
    // SAFETY: FileBasicInfo (class 0) fills a FILE_BASIC_INFO.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            f.as_raw_handle() as HANDLE,
            0,
            &mut info as *mut _ as *mut c_void,
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(info) }
}

/// Create a symbolic link (unprivileged create allowed in developer mode).
/// `target` is stored as given (caller converts separators).
pub fn create_symlink(link: &Path, target: &OsStr, dir: bool) -> io::Result<()> {
    let l = qcore::wide_path(link);
    let t = wide(target);
    let mut flags = SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE;
    if dir {
        flags |= SYMBOLIC_LINK_FLAG_DIRECTORY;
    }
    // SAFETY: valid NUL-terminated strings.
    let ok = unsafe { CreateSymbolicLinkW(l.as_ptr(), t.as_ptr(), flags) };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Let the file have holes that take no space, where the disk can do that.
pub fn set_sparse(f: &std::fs::File) {
    use std::os::windows::io::AsRawHandle;
    const FSCTL_SET_SPARSE: u32 = 0x900C4;
    let (none, mut n) = (std::ptr::null_mut(), 0);
    // SAFETY: the handle is open; this call takes and returns no data.
    unsafe { DeviceIoControl(f.as_raw_handle(), FSCTL_SET_SPARSE, none, 0, none, 0, &mut n, std::ptr::null_mut()) };
}

/// Create a directory junction at `link` pointing to absolute `target`.
pub fn create_junction(link: &Path, target: &Path) -> io::Result<()> {
    let mut t = target.to_string_lossy().replace('/', "\\");
    if let Some(r) = t.strip_prefix(r"\\?\") {
        t = r.to_string();
    }
    let subst: Vec<u16> = OsStr::new(&format!(r"\??\{t}")).encode_wide().collect();
    let print: Vec<u16> = OsStr::new(&t).encode_wide().collect();
    std::fs::create_dir(link)?;
    let res = (|| {
        let f = std::fs::OpenOptions::new()
            .access_mode(GENERIC_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(link)?;
        let path_bytes = (subst.len() + 1 + print.len() + 1) * 2;
        let data_len = 8 + path_bytes;
        let mut buf: Vec<u8> = Vec::with_capacity(8 + data_len);
        buf.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        buf.extend_from_slice(&(data_len as u16).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&((subst.len() * 2) as u16).to_le_bytes());
        buf.extend_from_slice(&(((subst.len() + 1) * 2) as u16).to_le_bytes());
        buf.extend_from_slice(&((print.len() * 2) as u16).to_le_bytes());
        for c in subst.iter().chain([0u16].iter()).chain(print.iter()).chain([0u16].iter()) {
            buf.extend_from_slice(&c.to_le_bytes());
        }
        let mut ret = 0u32;
        // SAFETY: buf holds a valid REPARSE_DATA_BUFFER; handle valid.
        let ok = unsafe {
            DeviceIoControl(
                f.as_raw_handle() as HANDLE,
                FSCTL_SET_REPARSE_POINT,
                buf.as_ptr() as *const c_void,
                buf.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut ret,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    })();
    if res.is_err() {
        let _ = std::fs::remove_dir(link);
    }
    res
}

/// A process from the Toolhelp snapshot.
#[derive(Clone, Debug)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: u32,
    pub threads: u32,
    pub exe: String,
}

/// All running processes.
pub fn processes() -> Vec<ProcInfo> {
    let mut v = Vec::new();
    // SAFETY: standard Toolhelp32 enumeration; handle closed at the end.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return v;
        }
        let mut pe: PROCESSENTRY32W = std::mem::zeroed();
        pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut pe) != 0 {
            loop {
                v.push(ProcInfo {
                    pid: pe.th32ProcessID,
                    ppid: pe.th32ParentProcessID,
                    threads: pe.cntThreads,
                    exe: from_wide(&pe.szExeFile),
                });
                if Process32NextW(snap, &mut pe) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    v
}

/// Terminate (or with `probe`, just check access to) a process.
pub fn kill_process(pid: u32, code: u32, probe: bool) -> io::Result<()> {
    let access = if probe { PROCESS_QUERY_LIMITED_INFORMATION } else { PROCESS_TERMINATE };
    // SAFETY: OpenProcess/TerminateProcess/CloseHandle with checked handle.
    unsafe {
        let h = OpenProcess(access, 0, pid);
        if h.is_null() {
            let e = io::Error::last_os_error();
            // ERROR_INVALID_PARAMETER means no such process.
            if e.raw_os_error() == Some(87) {
                return Err(io::Error::new(io::ErrorKind::NotFound, "No such process"));
            }
            return Err(e);
        }
        let r = if probe {
            Ok(())
        } else if TerminateProcess(h, code) == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        };
        CloseHandle(h);
        r
    }
}

/// Root paths of all logical drives (`C:/`, `D:/`, ...).
pub fn drives() -> Vec<String> {
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    (0..26).filter(|i| mask & (1 << i) != 0).map(|i| format!("{}:/", (b'A' + i as u8) as char)).collect()
}

/// (total, free, available-to-caller) bytes for a volume root or path.
pub fn disk_space(root: &Path) -> Option<(u64, u64, u64)> {
    let w = wide(root.as_os_str());
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: valid string and out pointers.
    let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) };
    if ok != 0 { Some((total, free, avail)) } else { None }
}

/// Drive type code (2 removable, 3 fixed, 4 remote, 5 cdrom, 6 ramdisk).
pub fn drive_type(root: &str) -> u32 {
    let w = wide(OsStr::new(root));
    // SAFETY: valid string.
    unsafe { GetDriveTypeW(w.as_ptr()) }
}

/// File system name of a volume root ("NTFS", "ReFS", ...).
pub fn volume_fs(root: &str) -> Option<String> {
    let w = wide(OsStr::new(root));
    let mut fs = [0u16; 64];
    let mut serial = 0u32;
    let mut maxc = 0u32;
    let mut flags = 0u32;
    // SAFETY: valid buffers.
    let ok = unsafe {
        GetVolumeInformationW(
            w.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            &mut maxc,
            &mut flags,
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    };
    if ok != 0 { Some(from_wide(&fs)) } else { None }
}

/// Current time zone information (and whether DST is in effect now:
/// return code 2 = TIME_ZONE_ID_DAYLIGHT).
pub fn time_zone() -> (TIME_ZONE_INFORMATION, u32) {
    let mut tz: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: valid out struct.
    let r = unsafe { GetTimeZoneInformation(&mut tz) };
    (tz, r)
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct ConsoleScreenBufferInfo {
    pub size_x: i16,
    pub size_y: i16,
    pub cursor_x: i16,
    pub cursor_y: i16,
    pub attrs: u16,
    pub left: i16,
    pub top: i16,
    pub right: i16,
    pub bottom: i16,
    pub max_x: i16,
    pub max_y: i16,
}

unsafe extern "system" {
    fn GetStdHandle(n: u32) -> *mut core::ffi::c_void;
    pub(crate) fn GetConsoleScreenBufferInfo(h: *mut core::ffi::c_void, info: *mut ConsoleScreenBufferInfo) -> i32;
}

/// Visible width of the console window behind stdout (or stderr).
pub fn console_width() -> Option<usize> {
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        let mut info = ConsoleScreenBufferInfo::default();
        // SAFETY: GetStdHandle returns a handle or null/INVALID; the call
        // fails cleanly for non-console handles; info is writable.
        let ok = unsafe { GetConsoleScreenBufferInfo(GetStdHandle(which), &mut info) };
        if ok != 0 {
            let w = info.right as i64 - info.left as i64 + 1;
            if w > 0 {
                return Some(w as usize);
            }
        }
    }
    None
}
