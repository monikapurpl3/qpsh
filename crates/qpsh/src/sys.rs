//! Thin Win32 layer: handles, pipes, console, and process creation.
//!
//! Process creation uses `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` so that each
//! child inherits *exactly* its three std handles. Without this, parallel
//! spawns (make -j32) leak pipe handles into each other's children and pipes
//! never see EOF — one of the classic reasons Windows build tools hang.

#![allow(non_snake_case, non_camel_case_types, clippy::upper_case_acronyms, dead_code)]

use std::ffi::{c_void, OsStr};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::sync::OnceLock;

pub type HANDLE = *mut c_void;
pub type BOOL = i32;

pub const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;
pub const STD_INPUT_HANDLE: u32 = -10i32 as u32;
pub const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
pub const STD_ERROR_HANDLE: u32 = -12i32 as u32;

pub const ENABLE_PROCESSED_INPUT: u32 = 0x1;
pub const ENABLE_LINE_INPUT: u32 = 0x2;
pub const ENABLE_ECHO_INPUT: u32 = 0x4;
pub const ENABLE_WINDOW_INPUT: u32 = 0x8;
pub const ENABLE_MOUSE_INPUT: u32 = 0x10;
pub const ENABLE_INSERT_MODE: u32 = 0x20;
pub const ENABLE_QUICK_EDIT_MODE: u32 = 0x40;
pub const ENABLE_EXTENDED_FLAGS: u32 = 0x80;
pub const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x200;
pub const ENABLE_PROCESSED_OUTPUT: u32 = 0x1;
pub const ENABLE_WRAP_AT_EOL_OUTPUT: u32 = 0x2;
pub const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x4;

const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x20002;
const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x80000;
const CREATE_UNICODE_ENVIRONMENT: u32 = 0x400;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
const STARTF_USESTDHANDLES: u32 = 0x100;
const DUPLICATE_SAME_ACCESS: u32 = 2;
pub const INFINITE: u32 = 0xFFFF_FFFF;
pub const WAIT_OBJECT_0: u32 = 0;
pub const WAIT_TIMEOUT: u32 = 258;
const FILE_TYPE_CHAR: u32 = 2;
const FILE_TYPE_PIPE: u32 = 3;
pub const KEY_EVENT: u16 = 1;
pub const WINDOW_BUFFER_SIZE_EVENT: u16 = 4;

#[repr(C)]
struct SECURITY_ATTRIBUTES {
    nLength: u32,
    lpSecurityDescriptor: *mut c_void,
    bInheritHandle: BOOL,
}

#[repr(C)]
struct STARTUPINFOW {
    cb: u32,
    lpReserved: *mut u16,
    lpDesktop: *mut u16,
    lpTitle: *mut u16,
    dwX: u32,
    dwY: u32,
    dwXSize: u32,
    dwYSize: u32,
    dwXCountChars: u32,
    dwYCountChars: u32,
    dwFillAttribute: u32,
    dwFlags: u32,
    wShowWindow: u16,
    cbReserved2: u16,
    lpReserved2: *mut u8,
    hStdInput: HANDLE,
    hStdOutput: HANDLE,
    hStdError: HANDLE,
}

#[repr(C)]
struct STARTUPINFOEXW {
    StartupInfo: STARTUPINFOW,
    lpAttributeList: *mut c_void,
}

#[repr(C)]
struct PROCESS_INFORMATION {
    hProcess: HANDLE,
    hThread: HANDLE,
    dwProcessId: u32,
    dwThreadId: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct COORD {
    pub X: i16,
    pub Y: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SMALL_RECT {
    pub Left: i16,
    pub Top: i16,
    pub Right: i16,
    pub Bottom: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CONSOLE_SCREEN_BUFFER_INFO {
    pub dwSize: COORD,
    pub dwCursorPosition: COORD,
    pub wAttributes: u16,
    pub srWindow: SMALL_RECT,
    pub dwMaximumWindowSize: COORD,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct INPUT_RECORD {
    pub EventType: u16,
    pub _pad: u16,
    pub Event: [u32; 4],
}

#[derive(Debug, Clone, Copy)]
pub struct KeyEvent {
    pub down: bool,
    pub repeat: u16,
    pub vk: u16,
    pub ch: u16,
    pub ctrl_state: u32,
}

impl INPUT_RECORD {
    pub fn key(&self) -> Option<KeyEvent> {
        if self.EventType != KEY_EVENT {
            return None;
        }
        let e = &self.Event;
        Some(KeyEvent {
            down: e[0] != 0,
            repeat: (e[1] & 0xFFFF) as u16,
            vk: (e[1] >> 16) as u16,
            ch: (e[2] >> 16) as u16,
            ctrl_state: e[3],
        })
    }

    /// WINDOW_BUFFER_SIZE_EVENT.
    pub fn is_resize(&self) -> bool {
        self.EventType == 4
    }
}

pub const RIGHT_ALT_PRESSED: u32 = 0x1;
pub const LEFT_ALT_PRESSED: u32 = 0x2;
pub const RIGHT_CTRL_PRESSED: u32 = 0x4;
pub const LEFT_CTRL_PRESSED: u32 = 0x8;
pub const SHIFT_PRESSED: u32 = 0x10;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FILETIME {
    pub lo: u32,
    pub hi: u32,
}

impl FILETIME {
    pub fn as_u64(&self) -> u64 {
        ((self.hi as u64) << 32) | self.lo as u64
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateProcessW(
        app: *const u16,
        cmd: *mut u16,
        pa: *const SECURITY_ATTRIBUTES,
        ta: *const SECURITY_ATTRIBUTES,
        inherit: BOOL,
        flags: u32,
        env: *const c_void,
        cwd: *const u16,
        si: *const STARTUPINFOW,
        pi: *mut PROCESS_INFORMATION,
    ) -> BOOL;
    fn InitializeProcThreadAttributeList(list: *mut c_void, count: u32, flags: u32, size: *mut usize) -> BOOL;
    fn UpdateProcThreadAttribute(
        list: *mut c_void,
        flags: u32,
        attr: usize,
        value: *const c_void,
        size: usize,
        prev: *mut c_void,
        retsize: *mut usize,
    ) -> BOOL;
    fn DeleteProcThreadAttributeList(list: *mut c_void);
    fn DuplicateHandle(sp: HANDLE, src: HANDLE, dp: HANDLE, dst: *mut HANDLE, access: u32, inherit: BOOL, opts: u32) -> BOOL;
    fn GetCurrentProcess() -> HANDLE;
    fn CloseHandle(h: HANDLE) -> BOOL;
    fn WaitForSingleObject(h: HANDLE, ms: u32) -> u32;
    fn WaitForMultipleObjects(n: u32, hs: *const HANDLE, all: BOOL, ms: u32) -> u32;
    fn GetExitCodeProcess(h: HANDLE, code: *mut u32) -> BOOL;
    fn TerminateProcess(h: HANDLE, code: u32) -> BOOL;
    fn CreatePipe(r: *mut HANDLE, w: *mut HANDLE, sa: *const SECURITY_ATTRIBUTES, size: u32) -> BOOL;
    fn ReadFile(h: HANDLE, buf: *mut u8, n: u32, read: *mut u32, ov: *mut c_void) -> BOOL;
    fn WriteFile(h: HANDLE, buf: *const u8, n: u32, written: *mut u32, ov: *mut c_void) -> BOOL;
    fn GetStdHandle(n: u32) -> HANDLE;
    fn GetShortPathNameW(long: *const u16, short: *mut u16, n: u32) -> u32;
    fn MultiByteToWideChar(cp: u32, flags: u32, s: *const u8, n: i32, w: *mut u16, wn: i32) -> i32;
    fn SetStdHandle(n: u32, h: HANDLE) -> BOOL;
    fn CreateEventW(sa: *const SECURITY_ATTRIBUTES, manual: BOOL, initial: BOOL, name: *const u16) -> HANDLE;
    fn SetEvent(h: HANDLE) -> BOOL;
    fn GetConsoleMode(h: HANDLE, mode: *mut u32) -> BOOL;
    fn SetConsoleMode(h: HANDLE, mode: u32) -> BOOL;
    fn GetFileType(h: HANDLE) -> u32;
    fn SetConsoleCtrlHandler(f: Option<unsafe extern "system" fn(u32) -> BOOL>, add: BOOL) -> BOOL;
    fn SetConsoleOutputCP(cp: u32) -> BOOL;
    fn SetConsoleCP(cp: u32) -> BOOL;
    fn GetConsoleOutputCP() -> u32;
    fn GetConsoleCP() -> u32;
    fn GenerateConsoleCtrlEvent(event: u32, group: u32) -> BOOL;
    fn WriteConsoleW(h: HANDLE, buf: *const u16, n: u32, written: *mut u32, res: *mut c_void) -> BOOL;
    fn ReadConsoleW(h: HANDLE, buf: *mut u16, n: u32, read: *mut u32, ctl: *mut c_void) -> BOOL;
    fn ReadConsoleInputW(h: HANDLE, buf: *mut INPUT_RECORD, n: u32, read: *mut u32) -> BOOL;
    fn GetNumberOfConsoleInputEvents(h: HANDLE, n: *mut u32) -> BOOL;
    fn PeekConsoleInputW(h: HANDLE, buf: *mut INPUT_RECORD, n: u32, read: *mut u32) -> BOOL;
    fn GetConsoleScreenBufferInfo(h: HANDLE, info: *mut CONSOLE_SCREEN_BUFFER_INFO) -> BOOL;
    fn GetProcessTimes(h: HANDLE, c: *mut FILETIME, e: *mut FILETIME, k: *mut FILETIME, u: *mut FILETIME) -> BOOL;
    fn GetCurrentProcessId() -> u32;
    fn OpenProcess(access: u32, inherit: BOOL, pid: u32) -> HANDLE;
    fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> HANDLE;
    fn SetInformationJobObject(job: HANDLE, class: i32, info: *const c_void, len: u32) -> BOOL;
    fn QueryInformationJobObject(job: HANDLE, class: i32, info: *mut c_void, len: u32, got: *mut u32) -> BOOL;
    fn SetConsoleTitleW(t: *const u16) -> BOOL;
    fn GetConsoleTitleW(t: *mut u16, n: u32) -> u32;
    fn GetFileAttributesW(p: *const u16) -> u32;
    fn FlushConsoleInputBuffer(h: HANDLE) -> BOOL;
    fn SetHandleInformation(h: HANDLE, mask: u32, flags: u32) -> BOOL;
    fn PeekNamedPipe(h: HANDLE, buf: *mut u8, n: u32, read: *mut u32, avail: *mut u32, left: *mut u32) -> BOOL;
    fn GetModuleFileNameW(m: HANDLE, buf: *mut u16, n: u32) -> u32;
    fn CreateNamedPipeW(name: *const u16, open: u32, mode: u32, max: u32, outb: u32, inb: u32, timeout: u32, sa: *const SECURITY_ATTRIBUTES) -> HANDLE;
    fn ConnectNamedPipe(h: HANDLE, ov: *mut c_void) -> BOOL;
    fn GetSystemTimePreciseAsFileTime(ft: *mut FILETIME);
    fn GetEnvironmentStringsW() -> *mut u16;
    fn FreeEnvironmentStringsW(p: *mut u16) -> BOOL;
    fn GetTickCount64() -> u64;
    fn GetCommandLineW() -> *const u16;
}

pub fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

pub fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn last_err() -> io::Error {
    io::Error::last_os_error()
}

pub fn raw(h: &OwnedHandle) -> HANDLE {
    h.as_raw_handle() as HANDLE
}

/// Duplicate a handle (non-inheritable).
pub fn dup(h: HANDLE) -> io::Result<OwnedHandle> {
    dup_inherit(h, false)
}

fn dup_inherit(h: HANDLE, inherit: bool) -> io::Result<OwnedHandle> {
    let mut out: HANDLE = std::ptr::null_mut();
    let ok = unsafe {
        DuplicateHandle(GetCurrentProcess(), h, GetCurrentProcess(), &mut out, 0, inherit as BOOL, DUPLICATE_SAME_ACCESS)
    };
    if ok == 0 {
        return Err(last_err());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(out as RawHandle) })
}

/// Get a duplicate of a standard handle, or None if there is none.
pub fn std_handle(which: u32) -> Option<OwnedHandle> {
    let h = unsafe { GetStdHandle(which) };
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return None;
    }
    dup(h).ok()
}

pub fn raw_std_handle(which: u32) -> HANDLE {
    unsafe { GetStdHandle(which) }
}

pub use qcore::short_path;

/// A new process's working directory, NUL-terminated. Windows keeps it
/// in a MAX_PATH buffer, so a longer directory is given by its 8.3 short
/// name when the drive has them, else refused with an error saying so.
fn child_cwd(dir: &str) -> io::Result<Vec<u16>> {
    let w = wide_str(dir);
    // Room for the trailing backslash Windows adds.
    if w.len() < 259 {
        return Ok(w);
    }
    let long = qcore::wide_path(Path::new(dir));
    let mut buf = vec![0u16; long.len() + 1];
    // SAFETY: NUL-terminated input, buffer of the given size.
    let n = unsafe { GetShortPathNameW(long.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let len = dir.chars().count();
    let mut why = "and this drive has no 8.3 short names".to_string();
    if n > 0 && n < buf.len() {
        buf.truncate(n);
        let s = String::from_utf16_lossy(&buf);
        let s = s.strip_prefix(r"\\?\UNC\").map(|r| format!(r"\\{r}")).unwrap_or_else(|| s.strip_prefix(r"\\?\").unwrap_or(&s).to_string());
        let short = s.encode_utf16().count();
        if short < 258 {
            return Ok(wide_str(&s));
        }
        if short < len {
            why = format!("even its 8.3 short name has {short}");
        }
    }
    Err(io::Error::other(format!("can't start a program in this directory: it has {len} characters, Windows allows a program's working directory 258 ({why})")))
}

pub fn set_std_handle(which: u32, h: HANDLE) {
    // SAFETY: plain value; a stale handle is the caller's concern.
    unsafe { SetStdHandle(which, h) };
}

/// Duplicate a handle into another process; the value is valid there.
pub fn dup_to(process: HANDLE, h: HANDLE) -> io::Result<usize> {
    let mut out: HANDLE = std::ptr::null_mut();
    // SAFETY: valid handles and out pointer.
    let ok = unsafe { DuplicateHandle(GetCurrentProcess(), h, process, &mut out, 0, 0, DUPLICATE_SAME_ACCESS) };
    if ok == 0 {
        return Err(last_err());
    }
    Ok(out as usize)
}

/// An unnamed auto-reset event.
pub fn event() -> io::Result<OwnedHandle> {
    // SAFETY: no attributes, no name.
    let h = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if h.is_null() {
        return Err(last_err());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(h as RawHandle) })
}

pub fn set_event(h: HANDLE) {
    // SAFETY: a handle value; failure is harmless.
    unsafe { SetEvent(h) };
}


/// The file of `h`, which can only append, for writing from its end on.
pub fn writable_at_end(h: HANDLE) -> io::Result<OwnedHandle> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ReOpenFile(h: HANDLE, access: u32, share: u32, flags: u32) -> HANDLE;
        fn SetFilePointerEx(h: HANDLE, dist: i64, at: *mut i64, method: u32) -> i32;
    }
    const FILE_GENERIC_WRITE: u32 = 0x120116;
    const FILE_END: u32 = 2;
    // SAFETY: `h` is an open file; the new handle is checked and then owned.
    unsafe {
        let n = ReOpenFile(h, FILE_GENERIC_WRITE, 7, 0);
        if n as isize == -1 || n.is_null() {
            return Err(io::Error::last_os_error());
        }
        let n = OwnedHandle::from_raw_handle(n as _);
        if SetFilePointerEx(raw(&n), 0, std::ptr::null_mut(), FILE_END) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n)
    }
}

/// Anonymous pipe (read end, write end), both non-inheritable.
pub fn pipe(size: u32) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut r: HANDLE = std::ptr::null_mut();
    let mut w: HANDLE = std::ptr::null_mut();
    if unsafe { CreatePipe(&mut r, &mut w, std::ptr::null(), size) } == 0 {
        return Err(last_err());
    }
    unsafe { Ok((OwnedHandle::from_raw_handle(r as RawHandle), OwnedHandle::from_raw_handle(w as RawHandle))) }
}

/// Read; a thread that gets killed while it waits is told the input ended.
pub fn read(h: HANDLE, buf: &mut [u8]) -> io::Result<usize> {
    let r = qcore::signals::waiting(|| pipe_available(h) != Some(0), || read_now(h, buf));
    Ok(r?.unwrap_or(0))
}

fn read_now(h: HANDLE, buf: &mut [u8]) -> io::Result<usize> {
    let mut n: u32 = 0;
    let len = buf.len().min(u32::MAX as usize) as u32;
    if unsafe { ReadFile(h, buf.as_mut_ptr(), len, &mut n, std::ptr::null_mut()) } == 0 {
        let e = last_err();
        // Broken pipe on read == EOF.
        if e.raw_os_error() == Some(109) {
            return Ok(0);
        }
        return Err(e);
    }
    Ok(n as usize)
}

/// Write; for a thread that gets killed while it waits, the pipe is broken.
pub fn write(h: HANDLE, buf: &[u8]) -> io::Result<usize> {
    let r = qcore::signals::waiting(|| pipe_space(h).is_none_or(|n| n as usize >= buf.len()), || write_now(h, buf));
    r?.ok_or_else(|| io::ErrorKind::BrokenPipe.into())
}

/// How much fits into a pipe now; None: not a pipe.
fn pipe_space(h: HANDLE) -> Option<u32> {
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationFile(h: HANDLE, status: *mut [usize; 2], info: *mut [u32; 10], len: u32, class: i32) -> i32;
    }
    const FILE_PIPE_LOCAL_INFORMATION: i32 = 24;
    const WRITE_QUOTA_AVAILABLE: usize = 7;
    let (mut status, mut info) = ([0usize; 2], [0u32; 10]);
    // SAFETY: the buffers have the sizes this class of information needs.
    let r = unsafe { NtQueryInformationFile(h, &mut status, &mut info, 40, FILE_PIPE_LOCAL_INFORMATION) };
    (r >= 0).then_some(info[WRITE_QUOTA_AVAILABLE])
}

fn write_now(h: HANDLE, buf: &[u8]) -> io::Result<usize> {
    let mut n: u32 = 0;
    let len = buf.len().min(u32::MAX as usize) as u32;
    if unsafe { WriteFile(h, buf.as_ptr(), len, &mut n, std::ptr::null_mut()) } == 0 {
        let e = last_err();
        if e.raw_os_error() == Some(232) || e.raw_os_error() == Some(109) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "Broken pipe"));
        }
        return Err(e);
    }
    Ok(n as usize)
}

pub fn is_console(h: HANDLE) -> bool {
    let mut m = 0u32;
    unsafe { GetFileType(h) == FILE_TYPE_CHAR && GetConsoleMode(h, &mut m) != 0 }
}

pub fn is_pipe(h: HANDLE) -> bool {
    unsafe { GetFileType(h) == FILE_TYPE_PIPE }
}

pub fn console_mode(h: HANDLE) -> Option<u32> {
    let mut m = 0u32;
    if unsafe { GetConsoleMode(h, &mut m) } != 0 { Some(m) } else { None }
}

pub fn set_console_mode(h: HANDLE, m: u32) -> bool {
    unsafe { SetConsoleMode(h, m) != 0 }
}

/// Write UTF-16 text to a console handle.
pub fn write_console_w(h: HANDLE, w: &[u16]) -> io::Result<()> {
    let mut off = 0;
    while off < w.len() {
        let chunk = (w.len() - off).min(8192);
        let mut n = 0u32;
        if unsafe { WriteConsoleW(h, w[off..].as_ptr(), chunk as u32, &mut n, std::ptr::null_mut()) } == 0 {
            return Err(last_err());
        }
        if n == 0 {
            break;
        }
        off += n as usize;
    }
    Ok(())
}

/// Read UTF-16 from a console in cooked mode.
pub fn read_console_w(h: HANDLE, buf: &mut [u16]) -> io::Result<usize> {
    let mut n = 0u32;
    let before = qcore::signals::CONSOLE.count();
    if unsafe { ReadConsoleW(h, buf.as_mut_ptr(), buf.len() as u32, &mut n, std::ptr::null_mut()) } == 0 {
        return Err(last_err());
    }
    // Nothing read means Ctrl-C (Ctrl-Z comes as a character). The handler
    // runs on its own thread: let it say so before this looks like the end
    // of the input.
    if n == 0 {
        for _ in 0..100 {
            if qcore::signals::CONSOLE.count() != before {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    Ok(n as usize)
}

pub fn read_console_input(h: HANDLE, recs: &mut [INPUT_RECORD]) -> io::Result<usize> {
    let mut n = 0u32;
    if unsafe { ReadConsoleInputW(h, recs.as_mut_ptr(), recs.len() as u32, &mut n) } == 0 {
        return Err(last_err());
    }
    Ok(n as usize)
}

/// What waits to be read, without taking it.
pub fn peek_console_input(h: HANDLE, recs: &mut [INPUT_RECORD]) -> usize {
    let mut n = 0u32;
    if unsafe { PeekConsoleInputW(h, recs.as_mut_ptr(), recs.len() as u32, &mut n) } == 0 { 0 } else { n as usize }
}

pub fn pending_console_input(h: HANDLE) -> u32 {
    let mut n = 0u32;
    unsafe { GetNumberOfConsoleInputEvents(h, &mut n) };
    n
}

pub fn flush_console_input(h: HANDLE) {
    unsafe { FlushConsoleInputBuffer(h) };
}

pub fn screen_info(h: HANDLE) -> Option<CONSOLE_SCREEN_BUFFER_INFO> {
    let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
    if unsafe { GetConsoleScreenBufferInfo(h, &mut info) } != 0 { Some(info) } else { None }
}

/// The cursor's column on a console, from 0.
pub fn cursor_column(h: HANDLE) -> Option<i16> {
    screen_info(h).map(|i| i.dwCursorPosition.X)
}

/// Whether a process has ended.
pub fn has_ended(process: HANDLE) -> bool {
    unsafe { WaitForSingleObject(process, 0) == 0 }
}

/// Terminal width of the console attached to `h` (window width).
pub fn console_width(h: HANDLE) -> Option<usize> {
    let i = screen_info(h)?;
    let w = (i.srWindow.Right - i.srWindow.Left + 1) as isize;
    if w > 0 { Some(w as usize) } else { None }
}

pub fn console_size(h: HANDLE) -> Option<(usize, usize)> {
    let i = screen_info(h)?;
    let w = (i.srWindow.Right - i.srWindow.Left + 1).max(1) as usize;
    let r = (i.srWindow.Bottom - i.srWindow.Top + 1).max(1) as usize;
    Some((r, w))
}

/// Bytes in the ANSI code page as UTF-16.
pub fn ansi_to_wide(b: &[u8]) -> Vec<u16> {
    let mut w = vec![0u16; b.len()];
    // SAFETY: valid buffers; CP_ACP (0) maps every byte to one UTF-16 unit
    // or fails (then each byte is shown as U+FFFD).
    let n = unsafe { MultiByteToWideChar(0, 0, b.as_ptr(), b.len() as i32, w.as_mut_ptr(), w.len() as i32) };
    if n <= 0 {
        return vec![0xFFFD; b.len()];
    }
    w.truncate(n as usize);
    w
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateMutexW(sa: *const c_void, owner: BOOL, name: *const u16) -> HANDLE;
    fn ReleaseMutex(h: HANDLE) -> BOOL;
    fn CreateFileMappingW(file: HANDLE, sa: *const c_void, protect: u32, high: u32, low: u32, name: *const u16) -> HANDLE;
    fn OpenFileMappingW(access: u32, inherit: BOOL, name: *const u16) -> HANDLE;
    fn MapViewOfFile(h: HANDLE, access: u32, high: u32, low: u32, n: usize) -> *mut c_void;
    fn UnmapViewOfFile(p: *const c_void) -> BOOL;
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(h: HANDLE, class: i32, buf: *mut c_void, len: u32, got: *mut u32) -> i32;
}

const FILE_MAP_WRITE: u32 = 2;
const FILE_MAP_READ: u32 = 4;
const PAGE_READWRITE: u32 = 4;
const ERROR_ALREADY_EXISTS: i32 = 183;

/// This process's part in its console's code page: the shared record of
/// the code pages the console had (input << 32 | output). The record lives
/// as long as a qpsh in the console holds it, so the last one to exit
/// finds that out by failing to open it again.
struct ConsoleCp {
    section: HANDLE,
    view: *mut u64,
    key: usize,
}
unsafe impl Send for ConsoleCp {}

static CONSOLE_CP: std::sync::Mutex<Option<ConsoleCp>> = std::sync::Mutex::new(None);

fn console_name(key: usize, what: &str) -> Vec<u16> {
    wide_str(&format!("Local\\qpsh-console-{key:x}-{what}"))
}

/// Run `f` while no other qpsh sets or restores this console's code page.
/// A lock that can't be had soon (a suspended process) is not waited for.
fn with_console_lock<T>(key: usize, f: impl FnOnce() -> T) -> T {
    // SAFETY: a named mutex we wait for, release and close.
    unsafe {
        let m = CreateMutexW(std::ptr::null(), 0, console_name(key, "lock").as_ptr());
        // 0: acquired; 0x80: acquired from a process that died with it.
        let held = !m.is_null() && matches!(WaitForSingleObject(m, 500), 0 | 0x80);
        let r = f();
        if held {
            ReleaseMutex(m);
        }
        if !m.is_null() {
            CloseHandle(m);
        }
        r
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn AddConsoleAliasW(source: *const u16, target: *const u16, exe: *const u16) -> BOOL;
    fn GetConsoleAliasW(source: *const u16, target: *mut u16, bytes: u32, exe: *const u16) -> u32;
}

/// Note the code pages to go back to in the console itself (as an alias
/// for a program that doesn't exist): the note is still there when every
/// qpsh in the console has been killed, and the next one can put them back.
fn set_console_note(cp: Option<(u32, u32)>) {
    let text = cp.map(|(i, o)| wide_str(&format!("{i} {o}")));
    // SAFETY: NUL-terminated strings; no target removes the alias.
    unsafe { AddConsoleAliasW(wide_str("code-pages").as_ptr(), text.as_ref().map_or(std::ptr::null(), |t| t.as_ptr()), wide_str("qpsh:").as_ptr()) };
}

fn console_note() -> Option<(u32, u32)> {
    let mut b = [0u16; 32];
    // SAFETY: the size is the buffer's, in bytes.
    unsafe { GetConsoleAliasW(wide_str("code-pages").as_ptr(), b.as_mut_ptr(), std::mem::size_of_val(&b) as u32, wide_str("qpsh:").as_ptr()) };
    let s = String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0)?]);
    let (i, o) = s.split_once(' ')?;
    Some((i.parse().ok()?, o.parse().ok()?))
}

/// Switch the console to UTF-8 (as `chcp 65001`) while qpsh runs, so
/// native programs that convert text through the console code page (cmd,
/// C programs) produce UTF-8, in pipes too, like every qpsh tool. Several
/// qpsh processes often share a console (a parallel build starting `sh`):
/// the first one's record of the old code pages is shared, and the last
/// one restores them. QPSH_UTF8_CONSOLE=0 leaves the code page alone.
pub fn set_utf8_console() {
    if std::env::var_os("QPSH_UTF8_CONSOLE").is_some_and(|v| v == "0") {
        return;
    }
    // SAFETY: plain calls; an output code page of 0 means there is no
    // console. The view is 8 bytes of a section made for them.
    unsafe {
        if GetConsoleOutputCP() == 0 {
            return;
        }
        // The console's host process (ProcessConsoleHostProcess) is what
        // the processes in one console have in common.
        let mut key = 0usize;
        NtQueryInformationProcess(GetCurrentProcess(), 49, (&mut key as *mut usize).cast(), std::mem::size_of::<usize>() as u32, std::ptr::null_mut());
        with_console_lock(key, || {
            let mut slot = CONSOLE_CP.lock().unwrap_or_else(|e| e.into_inner());
            let (i, o) = (GetConsoleCP(), GetConsoleOutputCP());
            if slot.is_none() {
                let section = CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, 8, console_name(key, "cp").as_ptr());
                let first = io::Error::last_os_error().raw_os_error() != Some(ERROR_ALREADY_EXISTS);
                if !section.is_null() {
                    let view = MapViewOfFile(section, FILE_MAP_WRITE | FILE_MAP_READ, 0, 0, 8).cast::<u64>();
                    if view.is_null() {
                        CloseHandle(section);
                    } else {
                        if first {
                            let mut old = (i, o);
                            if old == (65001, 65001) {
                                // Perhaps by a qpsh that was killed.
                                old = console_note().unwrap_or(old);
                            } else {
                                set_console_note(Some(old));
                            }
                            view.write((old.0 as u64) << 32 | old.1 as u64);
                        }
                        *slot = Some(ConsoleCp { section, view, key });
                    }
                }
            }
            if (i, o) != (65001, 65001) {
                SetConsoleOutputCP(65001);
                SetConsoleCP(65001);
            }
        });
    }
}

/// When this is the last qpsh in its console, put back the code pages
/// [`set_utf8_console`] replaced.
pub fn restore_console_cp() {
    // (try_lock: this also runs when the process has crashed.)
    let Some(c) = CONSOLE_CP.try_lock().ok().and_then(|mut s| s.take()) else { return };
    with_console_lock(c.key, || {
        // SAFETY: the view and section made by set_utf8_console.
        unsafe {
            let old = c.view.read();
            UnmapViewOfFile(c.view.cast());
            CloseHandle(c.section);
            let other = OpenFileMappingW(FILE_MAP_READ, 0, console_name(c.key, "cp").as_ptr());
            if !other.is_null() {
                CloseHandle(other);
            } else if old != 65001 << 32 | 65001 {
                SetConsoleCP((old >> 32) as u32);
                SetConsoleOutputCP(old as u32);
                set_console_note(None);
            }
        }
    });
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn AttachConsole(pid: u32) -> BOOL;
    fn GetModuleHandleW(name: *const u16) -> HANDLE;
    fn GetProcAddress(module: HANDLE, name: *const u8) -> *const c_void;
}

#[repr(C)]
struct AllocConsoleOptions {
    mode: i32,
    use_show_window: BOOL,
    show_window: u16,
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// qpsh started without a console (by a service, a GUI program or a
/// detached parent): each native console program it starts would get a
/// console of its own, a window, in the system's legacy code page, so
/// `cmd` and C programs would write non-ASCII text in that code page.
/// Before the first one starts, qpsh gets a hidden console in UTF-8,
/// which they inherit, as they do a console qpsh runs in.
pub fn ensure_console() {
    static DONE: OnceLock<()> = OnceLock::new();
    DONE.get_or_init(|| {
        // SAFETY: plain calls; GetConsoleCP is 0 without a console.
        unsafe {
            if GetConsoleCP() != 0 {
                return;
            }
            // Getting a console may point the std handles at it: they stay
            // what qpsh was given (pipes, files).
            let ids = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
            let saved = ids.map(|n| GetStdHandle(n));
            let ok = alloc_hidden_console();
            for (n, h) in ids.iter().zip(saved) {
                SetStdHandle(*n, h);
            }
            if ok {
                set_utf8_console();
            }
        }
    });
}

/// A console with no window for this process.
unsafe fn alloc_hidden_console() -> bool {
    // Windows 11 24H2 and later can make one directly.
    for dll in ["kernel32.dll", "kernelbase.dll"] {
        let m = unsafe { GetModuleHandleW(wide_str(dll).as_ptr()) };
        if m.is_null() {
            continue;
        }
        let f = unsafe { GetProcAddress(m, c"AllocConsoleWithOptions".as_ptr().cast()) };
        if f.is_null() {
            continue;
        }
        type AllocWithOptions = unsafe extern "system" fn(*const AllocConsoleOptions, *mut i32) -> i32;
        // SAFETY: the documented signature of AllocConsoleWithOptions.
        let f: AllocWithOptions = unsafe { std::mem::transmute(f) };
        let opts = AllocConsoleOptions { mode: 2, use_show_window: 0, show_window: 0 }; // ALLOC_CONSOLE_MODE_NO_WINDOW
        let mut result = 0;
        // S_OK and a new or existing console.
        if unsafe { f(&opts, &mut result) } >= 0 && result != 0 {
            return true;
        }
        break;
    }
    // Earlier versions: join the hidden console of a helper started with
    // CREATE_NO_WINDOW (qpsh itself, waiting), then end the helper.
    let Ok(exe) = std::env::current_exe() else { return false };
    let app = wide(exe.as_os_str());
    let mut cmd: Vec<u16> = "qpsh --console-holder".encode_utf16().chain(std::iter::once(0)).collect();
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let made = unsafe { CreateProcessW(app.as_ptr(), cmd.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 0, CREATE_NO_WINDOW, std::ptr::null(), std::ptr::null(), &si, &mut pi) };
    if made == 0 {
        return false;
    }
    let mut ok = false;
    // Its console exists once it has started.
    for _ in 0..500 {
        if unsafe { AttachConsole(pi.dwProcessId) } != 0 {
            ok = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    unsafe {
        TerminateProcess(pi.hProcess, 0);
        CloseHandle(pi.hProcess);
        CloseHandle(pi.hThread);
    }
    ok
}

pub fn set_title(t: &str) {
    let w = wide_str(t);
    unsafe { SetConsoleTitleW(w.as_ptr()) };
}

/// The console window's title.
pub fn title() -> Option<String> {
    let mut w = [0u16; 1024];
    let n = unsafe { GetConsoleTitleW(w.as_mut_ptr(), w.len() as u32) } as usize;
    (n > 0 && n < w.len()).then(|| String::from_utf16_lossy(&w[..n]))
}

pub fn pid() -> u32 {
    unsafe { GetCurrentProcessId() }
}

pub fn tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

pub fn now_filetime() -> u64 {
    let mut ft = FILETIME::default();
    unsafe { GetSystemTimePreciseAsFileTime(&mut ft) };
    ft.as_u64()
}

/// Path of the running executable.
pub fn exe_path() -> std::path::PathBuf {
    let mut buf = vec![0u16; 1024];
    loop {
        let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n < buf.len() {
            return std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n]));
        }
        buf.resize(buf.len() * 2, 0);
    }
}

/// Fast existence/attribute check. Returns None if missing.
pub fn file_attributes(p: &Path) -> Option<u32> {
    let w = qcore::wide_path(p);
    let a = unsafe { GetFileAttributesW(w.as_ptr()) };
    if a == 0xFFFF_FFFF { None } else { Some(a) }
}

pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

// ---------------------------------------------------------------- Ctrl-C

static CTRL_HANDLER: OnceLock<()> = OnceLock::new();

unsafe extern "system" fn ctrl_handler(kind: u32) -> BOOL {
    match kind {
        0 | 1 => {
            qcore::signals::CONSOLE.raise(qcore::signals::INT);
            1
        }
        _ => 0,
    }
}

#[repr(C)]
struct ExceptionRecord {
    code: u32,
    flags: u32,
    record: *mut ExceptionRecord,
    address: *mut core::ffi::c_void,
    nparams: u32,
    info: [usize; 15],
}

#[repr(C)]
struct ExceptionPointers {
    record: *mut ExceptionRecord,
    context: *mut core::ffi::c_void,
}

type TopFilter = unsafe extern "system" fn(*mut ExceptionPointers) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetUnhandledExceptionFilter(f: Option<TopFilter>) -> Option<TopFilter>;
    fn RaiseException(code: u32, flags: u32, nargs: u32, args: *const usize);
}

/// A crash qpsh can't contain (an access violation in unsafe code or a
/// vendored C library) ends the process with every shell and job in it:
/// say so plainly, then exit with the exception code (no error dialog).
unsafe extern "system" fn crash_filter(info: *mut ExceptionPointers) -> i32 {
    // SAFETY: Windows passes valid exception pointers.
    let (code, addr) = unsafe { ((*(*info).record).code, (*(*info).record).address as usize) };
    let what = match code {
        0xC000_0005 => "access violation",
        0xC000_001D => "illegal instruction",
        0xC000_0094 => "integer division by zero",
        0xC000_00FD => "stack overflow",
        0xC000_0374 => "heap corruption",
        _ => "fatal exception",
    };
    let v = env!("CARGO_PKG_VERSION");
    let msg = if ISOLATED.load(std::sync::atomic::Ordering::Relaxed) {
        // A make recipe run in its own process: only it has ended.
        format!("\nqpsh {v}: the recipe's shell crashed ({what}, code 0x{code:08X} at 0x{addr:X}).\nPlease report it: https://github.com/monikapurpl3/qpsh/issues\n")
    } else {
        format!(
            "\nqpsh {v}: crashed ({what}, code 0x{code:08X} at 0x{addr:X}); every shell and job in this qpsh process has ended.\n\
             With make -j, QMAKE_ISOLATE=1 runs recipes in separate processes, so a crash ends only that recipe.\n\
             Please report it: https://github.com/monikapurpl3/qpsh/issues\n"
        )
    };
    let _ = std::io::Write::write_all(&mut std::io::stderr(), msg.as_bytes());
    restore_console_cp();
    1 // EXCEPTION_EXECUTE_HANDLER: end the process with the exception code
}

static ISOLATED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// This process is a make worker: a crash ends only the recipe it runs.
pub fn set_isolated() {
    ISOLATED.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub fn is_isolated() -> bool {
    ISOLATED.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn install_crash_filter() {
    // SAFETY: a plain filter function for the whole process.
    unsafe { SetUnhandledExceptionFilter(Some(crash_filter)) };
}

/// For tests: a real access violation exception.
pub fn raise_access_violation() {
    // SAFETY: raising an exception is defined; it is not handled.
    unsafe { RaiseException(0xC000_0005, 0, 0, std::ptr::null()) };
}

pub fn install_ctrl_handler() {
    CTRL_HANDLER.get_or_init(|| unsafe {
        SetConsoleCtrlHandler(Some(ctrl_handler), 1);
    });
}

// ---------------------------------------------------------------- processes

/// Wait until one of these processes or threads ends, at most `ms` milliseconds.
/// `again`: one of them had ended the last time, and that wasn't all there
/// was to wait for (a program that became another one): only time passes.
pub fn wait_end(ends: &[OwnedHandle], ms: u32, again: bool) -> bool {
    if ends.is_empty() || again {
        std::thread::sleep(std::time::Duration::from_millis(ms as u64));
        return false;
    }
    wait_any(&ends.iter().take(64).map(raw).collect::<Vec<_>>(), ms).is_some()
}

/// A spawned child process.
pub struct Child {
    pub handle: OwnedHandle,
    pub pid: u32,
    /// An elevated process, which this one may not end: writing a signal's
    /// number here makes it end itself (doas.rs).
    pub end: Option<OwnedHandle>,
    /// The job it runs in, for a program that may `exec` (SpawnReq::execs).
    pub job: Option<OwnedHandle>,
    /// It has a process group of its own (SpawnReq::new_group).
    pub group: bool,
    /// What it became by that, known once it has ended.
    pub next: std::sync::OnceLock<Option<Box<Child>>>,
}

impl Child {
    pub fn new(handle: OwnedHandle, pid: u32) -> Child {
        Child { handle, pid, end: None, job: None, group: false, next: std::sync::OnceLock::new() }
    }

    /// `exec` in a Windows program (Perl's, from the C library) starts the
    /// new program and ends this one with status 0 at once: the program
    /// started within its last moments, by it and still running. Call it
    /// when this one has ended.
    fn next(&self) -> Option<&Child> {
        self.next.get_or_init(|| self.find_next().map(Box::new)).as_deref()
    }

    fn find_next(&self) -> Option<Child> {
        const BASIC_PROCESS_ID_LIST: i32 = 3;
        const LAST_MOMENTS: u64 = 1_000_000; // 0.1 s
        let job = self.job.as_ref()?;
        let times = |h: HANDLE| {
            let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
            // SAFETY: `h` is open and the four are ours.
            (unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) } != 0).then(|| (c.as_u64(), e.as_u64()))
        };
        // JOBOBJECT_BASIC_PROCESS_ID_LIST: two u32 counts, then the ids.
        let mut list = [0usize; 65];
        // SAFETY: the buffer is as long as said.
        if unsafe { QueryInformationJobObject(raw(job), BASIC_PROCESS_ID_LIST, list.as_mut_ptr().cast(), std::mem::size_of_val(&list) as u32, std::ptr::null_mut()) } == 0 {
            return None;
        }
        let n = list[0] >> 32;
        if n == 0 {
            return None;
        }
        let ended = times(raw(&self.handle))?.1;
        list[1..].iter().take(n).filter_map(|&pid| {
            const ACCESS: u32 = 0x0010_0000 | 0x1000 | 0x0001; // synchronize, query limited, terminate
            // SAFETY: a plain call; the handle is owned from here on.
            let h = unsafe { OpenProcess(ACCESS, 0, pid as u32) };
            if h.is_null() {
                return None;
            }
            let c = Child::new(unsafe { OwnedHandle::from_raw_handle(h as RawHandle) }, pid as u32);
            // PROCESS_BASIC_INFORMATION; the parent's id is the last member.
            let mut info = [0usize; 6];
            unsafe { NtQueryInformationProcess(h, 0, info.as_mut_ptr().cast(), std::mem::size_of_val(&info) as u32, std::ptr::null_mut()) };
            let started = times(h)?.0;
            (info[5] as u32 == self.pid && started <= ended && ended - started < LAST_MOMENTS).then_some((started, c))
        })
        .max_by_key(|(t, _)| *t)
        .map(|(_, c)| c)
    }
}

unsafe impl Send for Child {}
unsafe impl Sync for Child {}

static CHILD_USER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CHILD_SYS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Accumulated (user, sys) CPU time of waited-for children, in 100 ns units.
pub fn children_times() -> (u64, u64) {
    (
        CHILD_USER.load(std::sync::atomic::Ordering::Relaxed),
        CHILD_SYS.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// (user, sys) CPU time of this process in 100 ns units.
pub fn self_times() -> (u64, u64) {
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
    (u.as_u64(), k.as_u64())
}

impl Child {
    /// Wait for exit; returns the raw exit code.
    pub fn wait(&self) -> u32 {
        let h = raw(&self.handle);
        unsafe { WaitForSingleObject(h, INFINITE) };
        if let Some(n) = self.next() {
            return n.wait();
        }
        self.exit_code().unwrap_or(1)
    }

    /// Wait up to `ms`; None on timeout.
    pub fn wait_timeout(&self, ms: u32) -> Option<u32> {
        let h = raw(&self.handle);
        let r = unsafe { WaitForSingleObject(h, ms) };
        if r == WAIT_TIMEOUT {
            return None;
        }
        match self.next() {
            Some(n) => n.wait_timeout(ms),
            None => Some(self.exit_code().unwrap_or(1)),
        }
    }

    pub fn exit_code(&self) -> Option<u32> {
        let h = raw(&self.handle);
        let mut code = 0u32;
        if unsafe { GetExitCodeProcess(h, &mut code) } == 0 {
            return None;
        }
        if code == 259 {
            // STILL_ACTIVE
            return None;
        }
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        if unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) } != 0 {
            CHILD_USER.fetch_add(u.as_u64(), std::sync::atomic::Ordering::Relaxed);
            CHILD_SYS.fetch_add(k.as_u64(), std::sync::atomic::Ordering::Relaxed);
        }
        Some(code)
    }

    pub fn kill(&self) {
        self.terminate(15);
    }

    /// End it with the status of a process that signal `n` killed.
    pub fn terminate(&self, n: u32) {
        if let Some(end) = &self.end {
            let _ = write(raw(end), &[n as u8]);
            return;
        }
        if let Some(Some(next)) = self.next.get() {
            return next.terminate(n);
        }
        unsafe { TerminateProcess(raw(&self.handle), 128 + n) };
    }

    /// End it and all it has started, which may have started others.
    pub fn end_tree(&self) {
        // PROCESSENTRY32W: the id is its third member, the parent's the seventh.
        #[repr(C)]
        struct Entry {
            size: u32,
            usage: u32,
            pid: u32,
            heap: usize,
            module: u32,
            threads: u32,
            parent: u32,
            priority: i32,
            flags: u32,
            exe: [u16; 260],
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
            fn Process32FirstW(h: HANDLE, e: *mut Entry) -> i32;
            fn Process32NextW(h: HANDLE, e: *mut Entry) -> i32;
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> HANDLE;
        }
        const TH32CS_SNAPPROCESS: u32 = 2;
        const PROCESS_TERMINATE: u32 = 1;
        let mut all: Vec<(u32, u32)> = Vec::new();
        // SAFETY: a zeroed entry with its size, and handles that are closed here.
        unsafe {
            let h = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if h as isize != -1 {
                let h = OwnedHandle::from_raw_handle(h as _);
                let mut e: Entry = std::mem::zeroed();
                e.size = std::mem::size_of::<Entry>() as u32;
                let mut more = Process32FirstW(raw(&h), &mut e);
                while more != 0 {
                    all.push((e.pid, e.parent));
                    more = Process32NextW(raw(&h), &mut e);
                }
            }
            let mut tree = vec![self.pid];
            let mut i = 0;
            while i < tree.len() {
                let p = tree[i];
                tree.extend(all.iter().filter(|(c, parent)| *parent == p && *c != p).map(|(c, _)| *c).collect::<Vec<_>>().into_iter().filter(|c| !tree.contains(c)).collect::<Vec<_>>());
                i += 1;
            }
            // (The process itself first, so that it starts no others.)
            self.terminate(2);
            for p in &tree[1..] {
                let h = OpenProcess(PROCESS_TERMINATE, 0, *p);
                if !h.is_null() {
                    let h = OwnedHandle::from_raw_handle(h as _);
                    TerminateProcess(raw(&h), 130);
                }
            }
        }
    }

    /// Send a signal: SIGINT and SIGQUIT are the console's Ctrl-Break, which programs can
    /// handle, for one with a group of its own (background jobs). For others it would
    /// reach all that have this console, us too. Everything else ends the program.
    pub fn signal(&self, n: u32) {
        const CTRL_BREAK_EVENT: u32 = 1;
        if !matches!(n, 2 | 3) || !self.group || unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, self.pid) } == 0 {
            self.terminate(n);
        }
    }
}

/// The programs that a command with a time limit starts, and what they start, also when
/// the one in between has ended: a job object. (See [`qcore::signals::Group`].)
pub struct Programs(OwnedHandle);

// SAFETY: a handle, used for calls that any thread may make.
unsafe impl Send for Programs {}
// SAFETY: as above.
unsafe impl Sync for Programs {}

impl Programs {
    pub fn new() -> Option<Programs> {
        new_job().map(Programs)
    }

    /// End them all, as signal `n` would.
    pub fn end(&self, n: u32) {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn TerminateJobObject(job: HANDLE, code: u32) -> BOOL;
        }
        // SAFETY: a job of ours.
        unsafe { TerminateJobObject(raw(&self.0), 128 + n) };
    }
}

/// Map a Windows exit code to a shell status (0..=255) and an optional
/// crash description.
pub fn map_exit_code(code: u32) -> (i32, Option<&'static str>) {
    match code {
        0..=255 => (code as i32, None),
        0xC000013A => (130, None), // STATUS_CONTROL_C_EXIT
        0xC0000005 => (139, Some("Segmentation fault (access violation)")),
        0xC00000FD => (139, Some("Stack overflow")),
        0xC0000409 => (134, Some("Aborted (stack buffer overrun / fail-fast)")),
        0xC000001D => (132, Some("Illegal instruction")),
        0xC0000094 | 0xC000008E | 0xC0000090 | 0xC0000091 | 0xC0000093 => (136, Some("Floating point exception")),
        0xC0000135 => (127, Some("DLL not found (STATUS_DLL_NOT_FOUND)")),
        0xC0000139 => (127, Some("Entry point not found (STATUS_ENTRYPOINT_NOT_FOUND)")),
        0xC0000142 => (127, Some("DLL initialization failed")),
        0xC000007B => (127, Some("Bad executable image (STATUS_INVALID_IMAGE_FORMAT)")),
        0x40010004 => (143, None), // DBG_TERMINATE_PROCESS
        _ => ((code & 0xFF) as i32, None),
    }
}

/// Global inheritable-capable NUL handles, duplicated per spawn.
fn nul_handle(write: bool) -> Option<HANDLE> {
    static R: OnceLock<Option<OwnedHandle>> = OnceLock::new();
    static W: OnceLock<Option<OwnedHandle>> = OnceLock::new();
    let cell = if write { &W } else { &R };
    cell.get_or_init(|| {
        let f = std::fs::OpenOptions::new().read(!write).write(write).open(qcore::NULL_DEVICE).ok()?;
        Some(OwnedHandle::from(f))
    })
    .as_ref()
    .map(raw)
}

pub fn null_read_handle() -> Option<HANDLE> {
    nul_handle(false)
}
pub fn null_write_handle() -> Option<HANDLE> {
    nul_handle(true)
}

/// Append one argument to a command line using the MSVC CRT quoting rules.
pub fn quote_arg(out: &mut String, arg: &str, force: bool) {
    let needs = force || arg.is_empty() || arg.contains([' ', '\t', '\n', '\x0b', '"']);
    if !needs {
        out.push_str(arg);
        return;
    }
    out.push('"');
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..backslashes * 2 + 1 {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(c);
            }
        }
    }
    for _ in 0..backslashes * 2 {
        out.push('\\');
    }
    out.push('"');
}

/// Quote for a cmd.exe command line (batch files), so that cmd takes the
/// argument as text and nothing in it as a command.
///
/// Quotes alone aren't enough: cmd replaces `%NAME%` inside them too, and
/// `%CMDCMDLINE:~-1%` is a quote, after which `&command` is run. A `%` becomes
/// `%%cd:~,%`: the second one begins a part of the variable `cd` that is
/// empty, and the first is left. Backslashes before a quote are doubled for
/// the program that the batch file hands its arguments to.
pub fn quote_cmd_arg(out: &mut String, arg: &str) {
    let special = arg.is_empty() || arg.ends_with('\\') || arg.chars().any(|c| " &|<>()^\"%!,;=".contains(c) || c.is_control() || c.is_whitespace());
    if !special {
        out.push_str(arg);
        return;
    }
    out.push('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => {
                backslashes += 1;
                out.push(c);
                continue;
            }
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push_str("\"\"");
            }
            '%' => out.push_str("%%cd:~,%"),
            _ => out.push(c),
        }
        backslashes = 0;
    }
    out.extend(std::iter::repeat_n('\\', backslashes));
    out.push('"');
}

pub struct SpawnReq<'a> {
    pub app: &'a Path,
    pub cmdline: &'a str,
    /// UTF-16 environment block (double-NUL terminated); None = inherit.
    pub env: Option<&'a [u16]>,
    pub cwd: &'a Path,
    pub stdin: Option<HANDLE>,
    pub stdout: Option<HANDLE>,
    pub stderr: Option<HANDLE>,
    pub new_group: bool,
    /// A program that may replace itself by another (see Child::next).
    pub execs: bool,
}

/// A job object. Programs in it can leave it.
fn new_job() -> Option<OwnedHandle> {
    const EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const LIMIT_BREAKAWAY_OK: u64 = 0x800;
    // JOBOBJECT_EXTENDED_LIMIT_INFORMATION; LimitFlags is at offset 16.
    let mut limits = [0u64; 18];
    limits[2] = LIMIT_BREAKAWAY_OK;
    // SAFETY: plain calls; the handle is owned from here on.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        SetInformationJobObject(job, EXTENDED_LIMIT_INFORMATION, limits.as_ptr().cast(), std::mem::size_of_val(&limits) as u32);
        Some(OwnedHandle::from_raw_handle(job as RawHandle))
    }
}

/// Create a process that inherits exactly its three std handles.
pub fn spawn(req: &SpawnReq) -> io::Result<Child> {
    ensure_console();
    // Inheritable duplicates of the std handles.
    let mut dups: Vec<OwnedHandle> = Vec::with_capacity(3);
    let mut std_h: [HANDLE; 3] = [std::ptr::null_mut(); 3];
    let srcs = [
        req.stdin.or_else(null_read_handle),
        req.stdout.or_else(null_write_handle),
        req.stderr.or_else(null_write_handle),
    ];
    for (i, s) in srcs.iter().enumerate() {
        if let Some(h) = s {
            if !h.is_null() && *h != INVALID_HANDLE_VALUE {
                let d = dup_inherit(*h, true)?;
                std_h[i] = raw(&d);
                dups.push(d);
            }
        }
    }
    let list: Vec<HANDLE> = dups.iter().map(raw).collect();

    let mut size: usize = 0;
    unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 2, 0, &mut size) };
    let mut attr_buf: Vec<u8> = vec![0; size.max(64)];
    let attrs = attr_buf.as_mut_ptr() as *mut c_void;
    if unsafe { InitializeProcThreadAttributeList(attrs, 2, 0, &mut size) } == 0 {
        return Err(last_err());
    }
    struct AttrGuard(*mut c_void);
    impl Drop for AttrGuard {
        fn drop(&mut self) {
            unsafe { DeleteProcThreadAttributeList(self.0) };
        }
    }
    let _guard = AttrGuard(attrs);
    if !list.is_empty()
        && unsafe {
            UpdateProcThreadAttribute(
                attrs,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                list.as_ptr() as *const c_void,
                list.len() * std::mem::size_of::<HANDLE>(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } == 0
    {
        return Err(last_err());
    }
    let job = if req.execs { new_job() } else { None };
    // Those of `timeout` around it, the outermost first.
    let group = qcore::signals::group();
    let around = std::iter::successors(group.as_deref(), |g| g.outer.as_deref());
    let mut jobs: Vec<HANDLE> = around.filter_map(|g| g.programs.downcast_ref::<Programs>()).map(|p| raw(&p.0)).collect();
    jobs.reverse();
    jobs.extend(job.as_ref().map(raw));
    if !jobs.is_empty() {
        const JOB_LIST: usize = 0x0002_000D;
        // SAFETY: `jobs` outlives the list.
        unsafe { UpdateProcThreadAttribute(attrs, 0, JOB_LIST, jobs.as_ptr().cast(), std::mem::size_of_val(&jobs[..]), std::ptr::null_mut(), std::ptr::null_mut()) };
    }

    let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdInput = std_h[0];
    si.StartupInfo.hStdOutput = std_h[1];
    si.StartupInfo.hStdError = std_h[2];
    si.lpAttributeList = attrs;

    let app_w = wide(req.app.as_os_str());
    let mut cmd_w: Vec<u16> = Vec::with_capacity(req.cmdline.len() + 1);
    for_programs(&req.cmdline, &mut cmd_w);
    cmd_w.push(0);
    let cwd_s = req.cwd.to_string_lossy().replace('/', "\\");
    let cwd_w = child_cwd(&cwd_s)?;
    let mut flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT;
    if req.new_group {
        flags |= CREATE_NEW_PROCESS_GROUP;
    }
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let env_ptr = req.env.map(|e| e.as_ptr() as *const c_void).unwrap_or(std::ptr::null());
    let ok = unsafe {
        CreateProcessW(
            app_w.as_ptr(),
            cmd_w.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            if list.is_empty() { 0 } else { 1 },
            flags,
            env_ptr,
            cwd_w.as_ptr(),
            &si.StartupInfo,
            &mut pi,
        )
    };
    let err = if ok == 0 { Some(last_err()) } else { None };
    drop(dups);
    if let Some(e) = err {
        return Err(e);
    }
    unsafe { CloseHandle(pi.hThread) };
    Ok(Child { job, group: req.new_group, ..Child::new(unsafe { OwnedHandle::from_raw_handle(pi.hProcess as RawHandle) }, pi.dwProcessId) })
}

/// Build a UTF-16 environment block from (key, value) pairs.
/// Text for another program: a byte that is no UTF-8 as the ANSI code page's character.
fn for_programs(s: &str, out: &mut Vec<u16>) {
    if !qcore::bytes::has(s) {
        return out.extend(s.encode_utf16());
    }
    for c in s.chars() {
        match qcore::bytes::byte_of(c) {
            Some(b) => out.extend(ansi_to_wide(&[b])),
            None => out.extend_from_slice(c.encode_utf16(&mut [0; 2])),
        }
    }
}

pub fn env_block(vars: &[(String, String)]) -> Vec<u16> {
    let mut sorted: Vec<&(String, String)> = vars.iter().collect();
    sorted.sort_by(|a, b| {
        let ka = a.0.to_ascii_uppercase();
        let kb = b.0.to_ascii_uppercase();
        ka.cmp(&kb)
    });
    let mut out: Vec<u16> = Vec::with_capacity(4096);
    for (k, v) in sorted {
        if k.is_empty() {
            continue;
        }
        for_programs(k, &mut out);
        out.push('=' as u16);
        for_programs(v, &mut out);
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

/// The process environment as (key, value) pairs, including the odd
/// `=C:=C:\x` entries Windows keeps for drive cwds (skipped).
pub fn process_env() -> Vec<(String, String)> {
    let mut out = Vec::new();
    unsafe {
        let p = GetEnvironmentStringsW();
        if p.is_null() {
            return out;
        }
        let mut cur = p;
        loop {
            let mut len = 0usize;
            while *cur.add(len) != 0 {
                len += 1;
            }
            if len == 0 {
                break;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(cur, len));
            if !s.starts_with('=') {
                if let Some(i) = s.find('=') {
                    out.push((s[..i].to_string(), s[i + 1..].to_string()));
                }
            }
            cur = cur.add(len + 1);
        }
        FreeEnvironmentStringsW(p);
    }
    out
}

/// Wait up to `timeout` for a typed character on a console input handle;
/// other events (focus, mouse, key releases) are dropped. False on timeout.
pub fn console_char_wait(h: HANDLE, timeout: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let ms = left.as_millis().min(u32::MAX as u128 - 1) as u32;
        // SAFETY: a console input handle; waiting changes nothing.
        if unsafe { WaitForSingleObject(h, ms) } != 0 {
            return false;
        }
        let mut rec = INPUT_RECORD::default();
        let mut n = 0u32;
        // SAFETY: room for one record.
        if unsafe { PeekConsoleInputW(h, &mut rec, 1, &mut n) } == 0 || n == 0 {
            return true;
        }
        if rec.key().is_some_and(|k| k.down && k.ch != 0) {
            return true;
        }
        // SAFETY: removes the record just peeked.
        unsafe { ReadConsoleInputW(h, &mut rec, 1, &mut n) };
        if left.is_zero() {
            return false;
        }
    }
}

/// Look at what waits in a pipe without taking it; 0 when nothing does.
pub fn pipe_peek(h: HANDLE, buf: &mut [u8]) -> usize {
    let mut n = 0u32;
    // SAFETY: a valid handle, and a buffer of the length given.
    if unsafe { PeekNamedPipe(h, buf.as_mut_ptr(), buf.len() as u32, &mut n, std::ptr::null_mut(), std::ptr::null_mut()) } != 0 { n as usize } else { 0 }
}

/// Bytes available to read on a pipe without blocking (None if not a pipe).
pub fn pipe_available(h: HANDLE) -> Option<u32> {
    let mut avail = 0u32;
    if unsafe { PeekNamedPipe(h, std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut avail, std::ptr::null_mut()) } != 0 {
        Some(avail)
    } else {
        None
    }
}

/// Is this file or folder this user's, an administrator's or the system's? In
/// C:\ProgramData every account may put something that wasn't there.
pub fn trusted_owner(path: &Path) -> bool {
    const SE_FILE_OBJECT: u32 = 1;
    const OWNER_SECURITY_INFORMATION: u32 = 1;
    const TOKEN_QUERY: u32 = 8;
    const TOKEN_USER: i32 = 1;
    const WIN_LOCAL_SYSTEM_SID: i32 = 22;
    const WIN_BUILTIN_ADMINISTRATORS_SID: i32 = 26;
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetNamedSecurityInfoW(name: *const u16, kind: u32, what: u32, owner: *mut *mut c_void, group: *mut *mut c_void, dacl: *mut *mut c_void, sacl: *mut *mut c_void, descriptor: *mut *mut c_void) -> u32;
        fn EqualSid(a: *const c_void, b: *const c_void) -> BOOL;
        fn IsWellKnownSid(sid: *const c_void, kind: i32) -> BOOL;
        fn OpenProcessToken(process: HANDLE, access: u32, token: *mut HANDLE) -> BOOL;
        fn GetTokenInformation(token: HANDLE, class: i32, info: *mut c_void, len: u32, got: *mut u32) -> BOOL;
        fn ConvertStringSidToSidW(text: *const u16, sid: *mut *mut c_void) -> BOOL;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(p: *mut c_void) -> *mut c_void;
        fn GetCurrentProcess() -> HANDLE;
    }
    let null = std::ptr::null_mut::<*mut c_void>();
    let (mut owner, mut descriptor) = (std::ptr::null_mut::<c_void>(), std::ptr::null_mut::<c_void>());
    // SAFETY: NUL-terminated names, out pointers, and a buffer of the length
    // given for TOKEN_USER, whose first field is a pointer to the SID in it.
    unsafe {
        if GetNamedSecurityInfoW(wide(path.as_os_str()).as_ptr(), SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION, &mut owner, null, null, null, &mut descriptor) != 0 {
            return false;
        }
        let mut ok = IsWellKnownSid(owner, WIN_LOCAL_SYSTEM_SID) != 0 || IsWellKnownSid(owner, WIN_BUILTIN_ADMINISTRATORS_SID) != 0;
        let mut token: HANDLE = std::ptr::null_mut();
        if !ok && OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) != 0 {
            let token = OwnedHandle::from_raw_handle(token as RawHandle);
            let (mut user, mut got) = ([0usize; 32], 0u32);
            ok = GetTokenInformation(raw(&token), TOKEN_USER, user.as_mut_ptr().cast(), size_of_val(&user) as u32, &mut got) != 0 && EqualSid(owner, user[0] as *const c_void) != 0;
        }
        if !ok {
            // Windows' installer.
            let name = wide_str("S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464");
            let mut sid = std::ptr::null_mut::<c_void>();
            if ConvertStringSidToSidW(name.as_ptr(), &mut sid) != 0 {
                ok = EqualSid(owner, sid) != 0;
                LocalFree(sid);
            }
        }
        LocalFree(descriptor);
        ok
    }
}

/// Who may open the pipes of process substitution: this user, administrators
/// and the system. By default every account may read from a named pipe.
fn own_only() -> *const SECURITY_ATTRIBUTES {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(text: *const u16, revision: u32, out: *mut *mut c_void, len: *mut u32) -> BOOL;
    }
    static A: OnceLock<usize> = OnceLock::new();
    *A.get_or_init(|| {
        let text = wide_str("D:P(A;;GA;;;OW)(A;;GA;;;SY)(A;;GA;;;BA)");
        let mut descriptor: *mut c_void = std::ptr::null_mut();
        // SAFETY: NUL-terminated text and an out pointer; what it gives is kept
        // as long as the process.
        if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(text.as_ptr(), 1, &mut descriptor, std::ptr::null_mut()) } == 0 {
            return 0;
        }
        let a = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor, bInheritHandle: 0 };
        Box::leak(Box::new(a)) as *const _ as usize
    }) as *const SECURITY_ATTRIBUTES
}

/// Create one instance of a named pipe for process substitution. The
/// pipe is duplex so the server can tell (PeekNamedPipe) whether its client
/// is still there; any number of instances may exist (see `serve_procsub`).
pub fn named_pipe(name: &str, first: bool) -> io::Result<OwnedHandle> {
    const PIPE_ACCESS_DUPLEX: u32 = 3;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    // (Nor may other PCs.)
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 8;
    let access = own_only();
    if access.is_null() {
        return Err(last_err());
    }
    let w = wide_str(name);
    let h = unsafe {
        CreateNamedPipeW(
            w.as_ptr(),
            PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 },
            PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            65536,
            65536,
            0,
            access,
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(last_err());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(h as RawHandle) })
}

/// Is the client of a connected pipe instance still there?
fn pipe_client_alive(h: HANDLE) -> bool {
    let mut avail = 0u32;
    unsafe { PeekNamedPipe(h, std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut avail, std::ptr::null_mut()) != 0 }
}

/// Listening instances of a process-substitution pipe. Clients that only
/// probe the path take an instance each, so a few wait in advance; each
/// connection arrives on the channel in order.
pub struct ProcSubPool {
    name: String,
    tx: std::sync::mpsc::Sender<OwnedHandle>,
    rx: std::sync::mpsc::Receiver<OwnedHandle>,
    listening: usize,
}

const PROCSUB_SPARES: usize = 4;

impl ProcSubPool {
    /// Create the pipe (first instance plus spares) before its name is
    /// handed out, so no client can find it missing or busy.
    pub fn new(name: &str) -> io::Result<ProcSubPool> {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut p = ProcSubPool { name: name.to_string(), tx, rx, listening: 0 };
        p.add(true)?;
        for _ in 1..PROCSUB_SPARES {
            let _ = p.add(false);
        }
        Ok(p)
    }
    fn add(&mut self, first: bool) -> io::Result<()> {
        let h = named_pipe(&self.name, first)?;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if connect_named_pipe(raw(&h)) {
                let _ = tx.send(h);
            }
        });
        self.listening += 1;
        Ok(())
    }
    /// The next connected client (and top up the listening instances).
    fn next(&mut self, timeout: Option<std::time::Duration>) -> Option<OwnedHandle> {
        let c = match timeout {
            Some(t) => self.rx.recv_timeout(t).ok(),
            None => self.rx.recv().ok(),
        }?;
        self.listening -= 1;
        while self.listening < PROCSUB_SPARES {
            if self.add(false).is_err() {
                break;
            }
        }
        Some(c)
    }
    /// Done: connect to the waiting instances ourselves so their threads
    /// end and the name goes away.
    fn close(self) {
        let mut clients = Vec::new();
        for _ in 0..self.listening {
            clients.push(std::fs::OpenOptions::new().read(true).open(&self.name));
        }
        for _ in 0..self.listening {
            let _ = self.rx.recv_timeout(std::time::Duration::from_secs(2));
        }
    }
}

/// Serve a process substitution over the pipe `pool`. `local` is our end
/// of an anonymous pipe to the substituted command: its stdout (read end)
/// for `<(cmd)`, its stdin (write end) for `>(cmd)`.
///
/// Programs often look at a path before opening it (GetFileAttributes,
/// `stat`); on a named pipe that connects and disconnects a client. A
/// client that goes away without moving any data is taken for such a probe,
/// and the next client gets the data instead.
pub fn serve_procsub(mut pool: ProcSubPool, local: OwnedHandle, to_client: bool) {
    let Some(mut conn) = pool.next(None) else { return };
    let mut buf = vec![0u8; 65536];
    let mut pending: Vec<u8> = Vec::new();
    let mut eof = false;
    let copy = |from: HANDLE, to: HANDLE, buf: &mut [u8]| loop {
        match read(from, buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                if write_all(to, &buf[..n]).is_err() {
                    return;
                }
            }
        }
    };
    loop {
        if to_client {
            if pending.is_empty() && !eof {
                match read(raw(&local), &mut buf) {
                    Ok(0) | Err(_) => eof = true,
                    Ok(n) => pending.extend_from_slice(&buf[..n]),
                }
            }
            // A probe opens and closes within microseconds: give it the
            // chance to be gone before we decide.
            std::thread::sleep(std::time::Duration::from_millis(2));
            if !pipe_client_alive(raw(&conn)) || (!pending.is_empty() && write_all(raw(&conn), &pending).is_err()) {
                match pool.next(None) {
                    Some(c) => conn = c,
                    None => return,
                }
                continue;
            }
            // A live reader: it has the data so far (or end of file).
            pool.close();
            if !pending.is_empty() {
                copy(raw(&local), raw(&conn), &mut buf);
            }
            return;
        } else {
            match read(raw(&conn), &mut buf) {
                Ok(n) if n > 0 => {
                    pool.close();
                    if write_all(raw(&local), &buf[..n]).is_ok() {
                        copy(raw(&conn), raw(&local), &mut buf);
                    }
                    return;
                }
                _ => {
                    // Gone without writing: a probe, or a writer with
                    // nothing to say. A real writer follows a probe at once.
                    match pool.next(Some(std::time::Duration::from_millis(500))) {
                        Some(c) => conn = c,
                        None => {
                            pool.close();
                            return;
                        }
                    }
                }
            }
        }
    }
}

fn write_all(h: HANDLE, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        let n = write(h, data)?;
        if n == 0 {
            return Err(io::Error::from(io::ErrorKind::WriteZero));
        }
        data = &data[n..];
    }
    Ok(())
}

/// Wait for a client. True also when the client came (535) or even came,
/// wrote and left (232) before we asked: what it wrote can still be read.
pub fn connect_named_pipe(h: HANDLE) -> bool {
    let ok = unsafe { ConnectNamedPipe(h, std::ptr::null_mut()) };
    // ERROR_PIPE_CONNECTED, ERROR_NO_DATA
    ok != 0 || matches!(io::Error::last_os_error().raw_os_error(), Some(535) | Some(232))
}

pub fn wait_any(handles: &[HANDLE], ms: u32) -> Option<usize> {
    if handles.is_empty() {
        return None;
    }
    let r = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, ms) };
    if (r as usize) < handles.len() { Some(r as usize) } else { None }
}

pub fn set_inheritable(h: HANDLE, on: bool) {
    unsafe { SetHandleInformation(h, 1, on as u32) };
}

/// The raw command line of this process.
pub fn command_line() -> String {
    unsafe {
        let p = GetCommandLineW();
        let mut len = 0;
        while *p.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners() {
        let f = std::env::temp_dir().join(format!("qpsh-owner-{}", std::process::id()));
        std::fs::write(&f, "").unwrap();
        assert!(trusted_owner(&f) && trusted_owner(Path::new(r"C:\Windows\System32\cmd.exe")) && trusted_owner(Path::new(r"C:\ProgramData")));
        assert!(!trusted_owner(Path::new(r"C:\no such file")));
        std::fs::remove_file(&f).unwrap();
    }
}
