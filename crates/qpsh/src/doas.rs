//! `doas`: run a command as administrator, after OpenBSD's doas.
//!
//! Windows raises only new processes, and only through its own consent
//! prompt (UAC). So qpsh starts itself that way, without a window:
//!
//! ```text
//! qpsh --elevated PID END IN OUT ERR DIR [COMMAND ARG...]
//! ```
//!
//! The elevated qpsh joins the console of process PID, takes copies of its
//! three handles, enters DIR and runs the command. All of it is on that
//! command line, which the prompt shows under "Show more details": no
//! command is ever read from elsewhere.
//!
//! A process may not end an elevated one. So that `kill` and `timeout` work
//! all the same, END is a pipe on which the caller sends a signal's number;
//! the elevated qpsh then ends itself and all it has started.
//!
//! As with doas, the command gets the administrator's own environment, not
//! the caller's: `doas env NAME=value command` passes a variable on.

use crate::shell::exec::{ChildStd, Ctl, Shell};
use crate::sys::{self, HANDLE};
use std::ffi::c_void;
use std::io::Write;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

const USAGE: &str = "usage: doas [-Lns] [-u user] command [arg ...]";
const ERROR_CANCELLED: i32 = 1223;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> HANDLE;
    fn GetProcessId(process: HANDLE) -> u32;
    fn GetCurrentProcess() -> HANDLE;
    fn DuplicateHandle(sp: HANDLE, src: HANDLE, dp: HANDLE, dst: *mut HANDLE, access: u32, inherit: i32, opts: u32) -> i32;
    fn AttachConsole(pid: u32) -> i32;
    fn FreeConsole() -> i32;
    fn GetConsoleWindow() -> HANDLE;
    fn LoadLibraryExW(name: *const u16, file: HANDLE, flags: u32) -> HANDLE;
    fn GetProcAddress(module: HANDLE, name: *const u8) -> *const c_void;
    fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> HANDLE;
    fn SetInformationJobObject(job: HANDLE, class: i32, info: *const c_void, len: u32) -> i32;
    fn AssignProcessToJobObject(job: HANDLE, process: HANDLE) -> i32;
    fn TerminateJobObject(job: HANDLE, code: u32) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: HANDLE, access: u32, token: *mut HANDLE) -> i32;
    fn GetTokenInformation(token: HANDLE, class: i32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
}

/// SHELLEXECUTEINFOW
#[repr(C)]
struct ShellExecuteInfo {
    size: u32,
    mask: u32,
    hwnd: HANDLE,
    verb: *const u16,
    file: *const u16,
    params: *const u16,
    dir: *const u16,
    show: i32,
    inst: HANDLE,
    id_list: *mut c_void,
    class: *const u16,
    class_key: HANDLE,
    hot_key: u32,
    icon: HANDLE,
    process: HANDLE,
}

/// Does this process have administrator rights?
pub fn is_elevated() -> bool {
    const TOKEN_QUERY: u32 = 8;
    const TOKEN_ELEVATION: i32 = 20;
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: valid out pointers; the token is closed by OwnedHandle.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let _close = OwnedHandle::from_raw_handle(token.cast());
        let (mut elevated, mut len) = (0u32, 0u32);
        GetTokenInformation(token, TOKEN_ELEVATION, (&raw mut elevated).cast(), 4, &mut len) != 0 && elevated != 0
    }
}

/// A function of a system library that few runs need: linking to it would
/// load it at every start.
fn system_proc(dll: &str, name: &std::ffi::CStr) -> *const c_void {
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
    let w: Vec<u16> = dll.encode_utf16().chain([0]).collect();
    // SAFETY: NUL-terminated names; the library stays loaded.
    unsafe {
        let m = LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if m.is_null() { std::ptr::null() } else { GetProcAddress(m, name.as_ptr().cast()) }
    }
}

/// Start `exe params` through the consent prompt.
fn start_elevated(exe: &str, params: &str, end: OwnedHandle) -> std::io::Result<sys::Child> {
    const NOCLOSEPROCESS: u32 = 0x40;
    const NOASYNC: u32 = 0x100;
    const FLAG_NO_UI: u32 = 0x400;
    const COINIT_APARTMENTTHREADED: u32 = 2;
    type CoInitializeEx = unsafe extern "system" fn(*const c_void, u32) -> i32;
    type CoUninitialize = unsafe extern "system" fn();
    type ShellExecuteExW = unsafe extern "system" fn(*mut ShellExecuteInfo) -> i32;
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    let (verb, file, params) = (wide("runas"), wide(exe), wide(params));
    let shell_execute = system_proc("shell32.dll", c"ShellExecuteExW");
    if shell_execute.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the documented signatures; the strings outlive the call.
    unsafe {
        let init = system_proc("ole32.dll", c"CoInitializeEx");
        let com = !init.is_null() && std::mem::transmute::<*const c_void, CoInitializeEx>(init)(std::ptr::null(), COINIT_APARTMENTTHREADED) >= 0;
        let mut info: ShellExecuteInfo = std::mem::zeroed();
        info.size = std::mem::size_of::<ShellExecuteInfo>() as u32;
        info.mask = NOCLOSEPROCESS | NOASYNC | FLAG_NO_UI;
        info.hwnd = GetConsoleWindow();
        info.verb = verb.as_ptr();
        info.file = file.as_ptr();
        info.params = params.as_ptr();
        let ok = std::mem::transmute::<*const c_void, ShellExecuteExW>(shell_execute)(&mut info);
        let err = std::io::Error::last_os_error();
        if com {
            let f = system_proc("ole32.dll", c"CoUninitialize");
            if !f.is_null() {
                std::mem::transmute::<*const c_void, CoUninitialize>(f)();
            }
        }
        if ok == 0 || info.process.is_null() {
            return Err(err);
        }
        Ok(sys::Child { pid: GetProcessId(info.process), handle: OwnedHandle::from_raw_handle(info.process.cast()), end: Some(end) })
    }
}

/// The `doas` builtin.
pub fn doas(sh: &mut Shell, argv: &[String]) -> Result<i32, Ctl> {
    let fail = |sh: &mut Shell, msg: &str| {
        let _ = writeln!(sh.stderr(), "{msg}");
        Ok(1)
    };
    let (mut shell, mut ask) = (false, true);
    let mut i = 1;
    while let Some(a) = argv.get(i).filter(|a| a.len() > 1 && a.starts_with('-')) {
        i += 1;
        if a == "--" {
            break;
        }
        let mut flags = a[1..].char_indices();
        while let Some((at, c)) = flags.next() {
            match c {
                'n' => ask = false,
                's' => shell = true,
                // Windows keeps no consent that could be forgotten.
                'L' => return Ok(0),
                'u' => {
                    let mut user = a[at + 2..].to_string();
                    if user.is_empty() {
                        user = argv.get(i).cloned().unwrap_or_default();
                        i += 1;
                    }
                    if user.is_empty() {
                        return fail(sh, USAGE);
                    }
                    if !["root", "0", "Administrator"].iter().any(|r| user.eq_ignore_ascii_case(r)) {
                        return fail(sh, &format!("doas: can't run as {user}: only as administrator (root)"));
                    }
                    break;
                }
                _ => return fail(sh, USAGE),
            }
        }
    }
    let command = &argv[i.min(argv.len())..];
    if shell != command.is_empty() {
        return fail(sh, USAGE);
    }
    let exe = &crate::shell::exec::global().exe;
    // The prompt names the program: qpsh, not `make.exe` linked to it.
    let exe = Some(exe.with_file_name("qpsh.exe")).filter(|p| p.is_file()).unwrap_or_else(|| exe.clone());
    let exe = exe.to_string_lossy().replace('/', "\\");
    // (Tests that run elevated ask for the new process all the same.)
    if is_elevated() && sh.get("QPSH_DOAS_TEST").is_none() {
        let mut v = vec!["command".to_string(), "--".to_string()];
        if shell { v.push(exe) } else { v.extend_from_slice(command) };
        return crate::shell::builtins::regular("command").map_or(Ok(127), |f| f(sh, &v));
    }
    if !ask {
        return fail(sh, "doas: Authentication required");
    }

    let ChildStd { handles, keep, threads } = match sh.child_std() {
        Ok(c) => c,
        Err(e) => return fail(sh, &format!("doas: {}", qcore::strerror(&e))),
    };
    let (end_r, end_w) = match sys::pipe(16) {
        Ok(p) => p,
        Err(e) => return fail(sh, &format!("doas: {}", qcore::strerror(&e))),
    };
    let mut params = format!("--elevated {} {}", sys::pid(), sys::raw(&end_r) as usize);
    for (i, h) in handles.iter().enumerate() {
        params.push_str(&match h {
            _ if sh.fds.get(i).is_some_and(|f| f.is_console()) => " c".to_string(),
            Some(h) => format!(" {}", *h as usize),
            None => " -".to_string(),
        });
    }
    params.push(' ');
    sys::quote_arg(&mut params, &sh.cwd.to_string_lossy(), false);
    for a in command {
        params.push(' ');
        sys::quote_arg(&mut params, a, false);
    }
    let st = if params.len() > 32000 {
        fail(sh, "doas: Argument list too long")?
    } else {
        match start_elevated(&exe, &params, end_w) {
            Ok(child) => sh.wait_child(&child, "doas"),
            Err(e) if e.raw_os_error() == Some(ERROR_CANCELLED) => fail(sh, "doas: Operation not permitted")?,
            Err(e) => fail(sh, &format!("doas: {}", qcore::strerror(&e)))?,
        }
    };
    // Our ends of the pipes, which the elevated process had copies of.
    drop((keep, end_r));
    for t in threads {
        let _ = t.join();
    }
    Ok(st)
}

/// End this process, and those it will start, with the status of the signal
/// whose number comes through `pipe`. (When the caller just goes away,
/// nothing comes, and the command goes on as any other would.)
fn end_on_signal(pipe: OwnedHandle) {
    const EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const LIMIT_BREAKAWAY_OK: u32 = 0x800;
    // JOBOBJECT_EXTENDED_LIMIT_INFORMATION; LimitFlags is at offset 16.
    let mut limits = [0u64; 18];
    limits[2] = u64::from(LIMIT_BREAKAWAY_OK);
    // SAFETY: plain calls; the job stays open as long as this process.
    let job = unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        SetInformationJobObject(job, EXTENDED_LIMIT_INFORMATION, limits.as_ptr().cast(), size_of_val(&limits) as u32);
        AssignProcessToJobObject(job, GetCurrentProcess());
        job as usize
    };
    std::thread::spawn(move || {
        let mut n = [0u8];
        if matches!(sys::read(sys::raw(&pipe), &mut n), Ok(1)) {
            let status = 128 + i32::from(n[0]);
            // SAFETY: the job made above; this process is in it.
            unsafe { TerminateJobObject(job as HANDLE, status as u32) };
            std::process::exit(status);
        }
    });
}

/// `qpsh --elevated ...`: take over the caller's console, handles and
/// directory. Returns the arguments for the shell to go on with.
pub fn elevated(args: &[String]) -> Result<Vec<String>, String> {
    const PROCESS_DUP_HANDLE: u32 = 0x40;
    const DUPLICATE_SAME_ACCESS: u32 = 2;
    let bad = || USAGE.to_string();
    let [_, _, pid, end, std @ .., dir] = args.get(..8).ok_or_else(bad)? else { return Err(bad()) };
    let pid: u32 = pid.parse().map_err(|_| bad())?;
    // SAFETY: plain calls; every handle is checked before use.
    unsafe {
        FreeConsole();
        AttachConsole(pid);
        let from = OpenProcess(PROCESS_DUP_HANDLE, 0, pid);
        let from = if from.is_null() { None } else { Some(OwnedHandle::from_raw_handle(from.cast())) };
        let copy = |h: usize| -> Result<HANDLE, String> {
            let Some(from) = &from else { return Err("can't reach the calling process".into()) };
            let mut own: HANDLE = std::ptr::null_mut();
            if DuplicateHandle(from.as_raw_handle().cast(), h as HANDLE, GetCurrentProcess(), &mut own, 0, 0, DUPLICATE_SAME_ACCESS) == 0 {
                return Err(format!("can't take over its input and output: {}", qcore::strerror(&std::io::Error::last_os_error())));
            }
            Ok(own)
        };
        if let Ok(h) = end.parse() {
            end_on_signal(OwnedHandle::from_raw_handle(copy(h)?.cast()));
        }
        for (i, h) in std.iter().enumerate() {
            let mut own: HANDLE = std::ptr::null_mut();
            if h == "c" {
                let name = if i == 0 { r"\\.\CONIN$" } else { r"\\.\CONOUT$" };
                if let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).open(name) {
                    own = f.as_raw_handle().cast();
                    std::mem::forget(f);
                }
            } else if let Ok(h) = h.parse() {
                own = copy(h)?;
            }
            // STD_INPUT_HANDLE is -10, output -11, error -12.
            sys::set_std_handle((-10i32 - i as i32) as u32, own);
        }
    }
    if let Err(e) = std::env::set_current_dir(dir) {
        return Err(format!("{}: {} (a mapped network drive isn't there for administrators)", dir.replace('\\', "/"), qcore::strerror(&e)));
    }
    let mut v = vec![args[0].clone()];
    if args.len() > 8 {
        v.extend(["-c", "\"$@\"", "doas"].map(String::from));
        v.extend_from_slice(&args[8..]);
    }
    Ok(v)
}
