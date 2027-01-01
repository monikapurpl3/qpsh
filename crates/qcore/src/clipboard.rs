//! `/dev/clipboard`: the Windows clipboard as text, UTF-8 with LF lines
//! here and CRLF there. Over ssh the clipboard is on the other side: the
//! terminal there gets it with OSC 52, but doesn't give it back.

use std::ffi::c_void;
use std::io::{self, Error, Write};

type H = *mut c_void;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: H, flags: u32) -> H;
    fn GetProcAddress(h: H, name: *const u8) -> *const c_void;
    fn GlobalAlloc(flags: u32, n: usize) -> H;
    fn GlobalFree(h: H) -> H;
    fn GlobalLock(h: H) -> *mut u16;
    fn GlobalUnlock(h: H) -> i32;
    fn GlobalSize(h: H) -> usize;
}

const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 2;

/// user32's functions. Linking to it would make every start of qpsh slower.
struct User32 {
    open: unsafe extern "system" fn(H) -> i32,
    close: unsafe extern "system" fn() -> i32,
    empty: unsafe extern "system" fn() -> i32,
    get: unsafe extern "system" fn(u32) -> H,
    set: unsafe extern "system" fn(u32, H) -> H,
}

fn user32() -> io::Result<User32> {
    // SAFETY: NUL-terminated names of functions with these signatures.
    unsafe {
        const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
        let dll: Vec<u16> = "user32.dll\0".encode_utf16().collect();
        let h = LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        let f = |name: &std::ffi::CStr| {
            let p = if h.is_null() { std::ptr::null() } else { GetProcAddress(h, name.as_ptr().cast()) };
            if p.is_null() { Err(Error::last_os_error()) } else { Ok(p) }
        };
        Ok(User32 {
            open: std::mem::transmute::<*const c_void, unsafe extern "system" fn(H) -> i32>(f(c"OpenClipboard")?),
            close: std::mem::transmute::<*const c_void, unsafe extern "system" fn() -> i32>(f(c"CloseClipboard")?),
            empty: std::mem::transmute::<*const c_void, unsafe extern "system" fn() -> i32>(f(c"EmptyClipboard")?),
            get: std::mem::transmute::<*const c_void, unsafe extern "system" fn(u32) -> H>(f(c"GetClipboardData")?),
            set: std::mem::transmute::<*const c_void, unsafe extern "system" fn(u32, H) -> H>(f(c"SetClipboardData")?),
        })
    }
}

/// The clipboard, open until dropped.
struct Open(User32);

impl Open {
    fn new() -> io::Result<Open> {
        let u = user32()?;
        // Another program may have it open for a moment.
        for _ in 0..50 {
            // SAFETY: no window owns it.
            if unsafe { (u.open)(std::ptr::null_mut()) } != 0 {
                return Ok(Open(u));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Err(Error::other("Device or resource busy"))
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: it is open.
        unsafe { (self.0.close)() };
    }
}

/// Whether this shell runs on another computer than the user's terminal.
fn remote() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some_and(|v| !v.is_empty())
}

/// The text on the clipboard; none is empty.
pub fn get() -> io::Result<String> {
    if remote() {
        return Err(Error::other("Can't be read over ssh"));
    }
    let c = Open::new()?;
    // SAFETY: the memory belongs to the clipboard, which is open; its size
    // bounds the read, as the NUL at the end may be missing.
    let text = unsafe {
        let h = (c.0.get)(CF_UNICODETEXT);
        let p = if h.is_null() { std::ptr::null_mut() } else { GlobalLock(h) };
        if p.is_null() {
            return Ok(String::new());
        }
        let w = std::slice::from_raw_parts(p, GlobalSize(h) / 2);
        let text = String::from_utf16_lossy(&w[..w.iter().position(|&c| c == 0).unwrap_or(w.len())]);
        GlobalUnlock(h);
        text
    };
    Ok(text.replace("\r\n", "\n"))
}

/// Put `text` on the clipboard.
pub fn set(text: &str) -> io::Result<()> {
    if remote() {
        return crate::term::send(&format!("\x1b]52;c;{}\x07", base64(text.as_bytes())));
    }
    let w: Vec<u16> = text.replace("\r\n", "\n").replace('\n', "\r\n").encode_utf16().chain([0]).collect();
    let c = Open::new()?;
    // SAFETY: a block of the right size, which the clipboard owns once
    // SetClipboardData has succeeded.
    unsafe {
        if (c.0.empty)() == 0 {
            return Err(Error::last_os_error());
        }
        let h = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2);
        let p = if h.is_null() { std::ptr::null_mut() } else { GlobalLock(h) };
        if p.is_null() {
            return Err(Error::last_os_error());
        }
        std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
        GlobalUnlock(h);
        if (c.0.set)(CF_UNICODETEXT, h).is_null() {
            let e = Error::last_os_error();
            GlobalFree(h);
            return Err(e);
        }
    }
    Ok(())
}

/// The clipboard's text as a file: a pipe that a thread fills.
pub fn reader() -> io::Result<std::fs::File> {
    let text = get()?;
    let (r, mut w) = io::pipe()?;
    std::thread::spawn(move || {
        let _ = w.write_all(text.as_bytes());
    });
    Ok(std::os::windows::io::OwnedHandle::from(r).into())
}

/// Collects output and puts it on the clipboard when dropped.
#[derive(Default)]
pub struct Writer(pub Vec<u8>);

impl Writer {
    /// To replace the clipboard's text, or to add to it.
    pub fn new(append: bool) -> io::Result<Writer> {
        Ok(Writer(if append { get()?.into_bytes() } else { Vec::new() }))
    }
}

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if let Err(e) = set(&String::from_utf8_lossy(&self.0)) {
            eprintln!("qpsh: /dev/clipboard: {}", crate::strerror(&e));
        }
    }
}

pub(crate) fn base64(d: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(d.len().div_ceil(3) * 4);
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { A[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn CreateWindowStationW(name: *const u16, flags: u32, access: u32, sa: H) -> H;
        fn SetProcessWindowStation(h: H) -> i32;
        fn CountClipboardFormats() -> i32;
    }

    /// In a window station of its own, which has its own clipboard: never
    /// the one of whoever runs the tests. It needs a name, or it is one
    /// that services share, and a name needs an administrator.
    #[test]
    fn clipboard() {
        assert_eq!((base64(b""), base64(b"a"), base64(b"ab"), base64("abcž".as_bytes())), (String::new(), "YQ==".into(), "YWI=".into(), "YWJjxb4=".into()));
        let name: Vec<u16> = format!("qpsh-test-{}", std::process::id()).encode_utf16().chain([0]).collect();
        // SAFETY: plain calls; a NUL-terminated name, all access.
        unsafe {
            let s = CreateWindowStationW(name.as_ptr(), 0, 0x37F, std::ptr::null_mut());
            if s.is_null() || SetProcessWindowStation(s) == 0 {
                eprintln!("skipped: no window station of its own");
                return;
            }
            assert_eq!(CountClipboardFormats(), 0);
        }
        assert_eq!(get().unwrap(), "");
        set("a\nčšž 日本 😀\r\n").unwrap();
        assert_eq!(get().unwrap(), "a\nčšž 日本 😀\n");
        Writer::new(true).unwrap().write_all(b"more").unwrap();
        assert_eq!(io::read_to_string(reader().unwrap()).unwrap(), "a\nčšž 日本 😀\nmore");
        drop(Writer::new(false).unwrap());
        assert_eq!(get().unwrap(), "");
    }
}
