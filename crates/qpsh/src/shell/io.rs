//! Virtual file descriptors. Each shell instance owns an fd table; entries
//! are cheap `Arc` clones so subshells and pipeline threads share handles
//! the way forked processes would.

use crate::sys;
use std::io::{self, Read, Write};
use std::os::windows::io::OwnedHandle;
use std::sync::{Arc, Mutex};

pub struct HandleFd {
    pub h: OwnedHandle,
    pub console: bool,
    /// Incomplete UTF-8 sequence carried between console writes.
    carry: Mutex<Vec<u8>>,
    /// UTF-8 bytes read from the console but not yet consumed.
    rcarry: Mutex<Vec<u8>>,
    /// Goes before the first thing written to the console.
    first: Arc<Mutex<String>>,
}

impl HandleFd {
    pub fn new(h: OwnedHandle) -> HandleFd {
        let console = sys::is_console(sys::raw(&h));
        HandleFd { h, console, carry: Mutex::new(Vec::new()), rcarry: Mutex::new(Vec::new()), first: Default::default() }
    }
    pub fn raw(&self) -> sys::HANDLE {
        sys::raw(&self.h)
    }
}

/// In-memory input (heredocs, here-strings) with a shared read cursor.
pub struct DataFd {
    pub data: Vec<u8>,
    pub pos: Mutex<usize>,
}

#[derive(Clone)]
pub enum Fd {
    Handle(Arc<HandleFd>),
    /// Output captured in memory (command substitution).
    Buffer(Arc<Mutex<Vec<u8>>>),
    /// Input from memory.
    Data(Arc<DataFd>),
    /// /dev/null
    Null,
    /// Output for /dev/clipboard, which gets it when the last user is done.
    Clipboard(Arc<Clipboard>),
}

/// Collects like [`Fd::Buffer`].
pub struct Clipboard(pub Arc<Mutex<Vec<u8>>>);

impl Clipboard {
    pub fn new(append: bool) -> io::Result<Fd> {
        let old = if append { qcore::clipboard::get()?.into_bytes() } else { Vec::new() };
        Ok(Fd::Clipboard(Arc::new(Clipboard(Arc::new(Mutex::new(old))))))
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // What a program wrote may still be on its way here.
        super::exec::flush_pending_io();
        let all = std::mem::take(&mut *self.0.lock().unwrap());
        drop(qcore::clipboard::Writer(all));
    }
}

impl Fd {
    pub fn from_handle(h: OwnedHandle) -> Fd {
        Fd::Handle(Arc::new(HandleFd::new(h)))
    }
    pub fn from_file(f: std::fs::File) -> Fd {
        Fd::from_handle(OwnedHandle::from(f))
    }
    pub fn data(d: Vec<u8>) -> Fd {
        Fd::Data(Arc::new(DataFd { data: d, pos: Mutex::new(0) }))
    }
    pub fn is_console(&self) -> bool {
        matches!(self, Fd::Handle(h) if h.console)
    }
    pub fn same(&self, other: &Fd) -> bool {
        match (self, other) {
            (Fd::Handle(a), Fd::Handle(b)) => Arc::ptr_eq(a, b),
            (Fd::Buffer(a), Fd::Buffer(b)) => Arc::ptr_eq(a, b),
            (Fd::Data(a), Fd::Data(b)) => Arc::ptr_eq(a, b),
            (Fd::Null, Fd::Null) => true,
            (Fd::Clipboard(a), Fd::Clipboard(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Fd {
    /// The same console, with `first` before the first thing written to it
    /// (by any fd that shares `first`). None if it isn't a console.
    fn console_with(&self, first: &Arc<Mutex<String>>) -> Option<Fd> {
        match self {
            Fd::Handle(h) if h.console => {
                let mut h = HandleFd::new(sys::dup(h.raw()).ok()?);
                h.first = first.clone();
                Some(Fd::Handle(Arc::new(h)))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Default)]
pub struct FdTable {
    pub fds: Vec<Option<Fd>>,
}

impl FdTable {
    pub fn get(&self, n: usize) -> Option<&Fd> {
        self.fds.get(n).and_then(|f| f.as_ref())
    }
    pub fn set(&mut self, n: usize, fd: Option<Fd>) {
        if self.fds.len() <= n {
            self.fds.resize(n + 1, None);
        }
        self.fds[n] = fd;
    }
    /// Put `first` before the first output to a console on fds 1 and 2.
    pub fn announce(&mut self, first: &Arc<Mutex<String>>) {
        let both = matches!((self.get(1), self.get(2)), (Some(a), Some(b)) if a.same(b));
        if let Some(fd) = self.get(1).and_then(|f| f.console_with(first)) {
            if both {
                self.set(2, Some(fd.clone()));
            }
            self.set(1, Some(fd));
        }
        if !both {
            if let Some(fd) = self.get(2).and_then(|f| f.console_with(first)) {
                self.set(2, Some(fd));
            }
        }
    }
}

/// `Write` adapter over an fd.
pub struct FdWriter {
    fd: Option<Fd>,
}

impl FdWriter {
    pub fn new(fd: Option<&Fd>) -> FdWriter {
        FdWriter { fd: fd.cloned() }
    }
}

fn utf8_complete_prefix(b: &[u8]) -> usize {
    // Length of the longest prefix not ending in an incomplete sequence.
    let n = b.len();
    let start = n.saturating_sub(3);
    for i in (start..n).rev() {
        let c = b[i];
        if c & 0xC0 == 0x80 {
            continue;
        }
        let need = if c & 0x80 == 0 {
            1
        } else if c & 0xE0 == 0xC0 {
            2
        } else if c & 0xF0 == 0xE0 {
            3
        } else if c & 0xF8 == 0xF0 {
            4
        } else {
            1
        };
        return if i + need <= n { n } else { i };
    }
    n
}

pub fn write_console(h: &HandleFd, buf: &[u8]) -> io::Result<()> {
    let _quiet = crate::status::active().then(crate::status::output);
    let mut carry = h.carry.lock().unwrap();
    let data: std::borrow::Cow<[u8]> = if carry.is_empty() {
        std::borrow::Cow::Borrowed(buf)
    } else {
        let mut v = std::mem::take(&mut *carry);
        v.extend_from_slice(buf);
        std::borrow::Cow::Owned(v)
    };
    let cut = utf8_complete_prefix(&data);
    let (done, rest) = data.split_at(cut);
    // Text that isn't UTF-8 comes from a program writing in the ANSI code
    // page: show it as that rather than as U+FFFD.
    let mut w: Vec<u16> = Vec::with_capacity(done.len());
    if !done.is_empty() {
        w.extend(std::mem::take(&mut *h.first.lock().unwrap()).encode_utf16());
    }
    for chunk in done.utf8_chunks() {
        w.extend(chunk.valid().encode_utf16());
        if !chunk.invalid().is_empty() {
            w.extend(sys::ansi_to_wide(chunk.invalid()));
        }
    }
    sys::write_console_w(h.raw(), &w)?;
    carry.extend_from_slice(rest);
    Ok(())
}

impl Write for FdWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &self.fd {
            None => Err(io::Error::new(io::ErrorKind::Other, "Bad file descriptor")),
            Some(Fd::Null) => Ok(buf.len()),
            Some(Fd::Buffer(b)) => {
                b.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            Some(Fd::Clipboard(c)) => {
                c.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            Some(Fd::Data(_)) => Err(io::Error::new(io::ErrorKind::Other, "Bad file descriptor")),
            Some(Fd::Handle(h)) => {
                if h.console {
                    write_console(h, buf)?;
                    Ok(buf.len())
                } else {
                    sys::write(h.raw(), buf)
                }
            }
        }
    }
    fn write_all(&mut self, mut buf: &[u8]) -> io::Result<()> {
        if let Some(Fd::Handle(h)) = &self.fd {
            if h.console {
                return write_console(h, buf);
            }
        }
        while !buf.is_empty() {
            let n = self.write(buf)?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "write zero"));
            }
            buf = &buf[n..];
        }
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// `Read` adapter over an fd.
pub struct FdReader {
    fd: Option<Fd>,
}

impl FdReader {
    pub fn new(fd: Option<&Fd>) -> FdReader {
        FdReader { fd: fd.cloned() }
    }
}

pub fn read_console(h: &HandleFd, buf: &mut [u8]) -> io::Result<usize> {
    let mut rc = h.rcarry.lock().unwrap();
    if rc.is_empty() {
        let _quiet = crate::status::active().then(crate::status::input);
        let mut w = vec![0u16; 4096];
        let n = sys::read_console_w(h.raw(), &mut w)?;
        if n == 0 {
            return Ok(0);
        }
        // Ctrl-Z at line start = EOF (Windows convention).
        if w[0] == 0x1A {
            return Ok(0);
        }
        let s = String::from_utf16_lossy(&w[..n]).replace("\r\n", "\n");
        rc.extend_from_slice(s.as_bytes());
    }
    let n = rc.len().min(buf.len());
    buf[..n].copy_from_slice(&rc[..n]);
    rc.drain(..n);
    Ok(n)
}

impl Read for FdReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match &self.fd {
            None => Err(io::Error::new(io::ErrorKind::Other, "Bad file descriptor")),
            Some(Fd::Null) | Some(Fd::Buffer(_)) | Some(Fd::Clipboard(_)) => Ok(0),
            Some(Fd::Data(d)) => {
                let mut pos = d.pos.lock().unwrap();
                let rem = &d.data[(*pos).min(d.data.len())..];
                let n = rem.len().min(buf.len());
                buf[..n].copy_from_slice(&rem[..n]);
                *pos += n;
                Ok(n)
            }
            Some(Fd::Handle(h)) => {
                if h.console {
                    read_console(h, buf)
                } else {
                    sys::read(h.raw(), buf)
                }
            }
        }
    }
}

/// Read one byte-delimited record from an fd without over-consuming input
/// that other commands may need (POSIX `read` semantics). Returns None at
/// EOF with nothing read.
pub fn read_record(fd: Option<&Fd>, delim: u8, max: Option<usize>) -> io::Result<Option<Vec<u8>>> {
    let mut out = Vec::new();
    let limit = max.unwrap_or(usize::MAX);
    match fd {
        None => return Err(io::Error::new(io::ErrorKind::Other, "Bad file descriptor")),
        Some(Fd::Null) | Some(Fd::Buffer(_)) | Some(Fd::Clipboard(_)) => return Ok(None),
        Some(Fd::Data(d)) => {
            let mut pos = d.pos.lock().unwrap();
            let start = (*pos).min(d.data.len());
            if start >= d.data.len() {
                return Ok(None);
            }
            let rem = &d.data[start..];
            let end = rem.iter().take(limit).position(|&b| b == delim);
            match end {
                Some(i) => {
                    out.extend_from_slice(&rem[..i]);
                    *pos = start + i + 1;
                }
                None => {
                    let n = rem.len().min(limit);
                    out.extend_from_slice(&rem[..n]);
                    *pos = start + n;
                }
            }
            return Ok(Some(out));
        }
        Some(Fd::Handle(h)) => {
            if h.console {
                let mut b = [0u8; 1];
                loop {
                    if out.len() >= limit {
                        break;
                    }
                    let n = read_console(h, &mut b)?;
                    if n == 0 {
                        if out.is_empty() {
                            return Ok(None);
                        }
                        break;
                    }
                    if b[0] == delim {
                        return Ok(Some(out));
                    }
                    out.push(b[0]);
                }
                return Ok(Some(out));
            }
            // Regular file: read a block and seek back over the unused part.
            if !sys::is_pipe(h.raw()) {
                if let Some(r) = read_record_seekable(h, delim, limit)? {
                    return Ok(r);
                }
            }
            let mut b = [0u8; 1];
            loop {
                if out.len() >= limit {
                    break;
                }
                let n = sys::read(h.raw(), &mut b)?;
                if n == 0 {
                    if out.is_empty() {
                        return Ok(None);
                    }
                    break;
                }
                if b[0] == delim {
                    break;
                }
                out.push(b[0]);
            }
        }
    }
    Ok(Some(out))
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetFilePointerEx(h: sys::HANDLE, dist: i64, newpos: *mut i64, method: u32) -> i32;
}

/// Bytes from an fd one at a time, never consuming more than asked for:
/// a seekable file is read in blocks and the unused part given back by
/// [`ByteReader::finish`]; pipes and consoles are read a byte at a time.
pub struct ByteReader<'a> {
    fd: Option<&'a Fd>,
    buf: Vec<u8>,
    pos: usize,
    seekable: bool,
    /// Fd::Data: where reading started and how much was taken.
    data_used: usize,
    /// read -t: when to give up waiting for input (ErrorKind::TimedOut).
    deadline: Option<std::time::Instant>,
}

impl<'a> ByteReader<'a> {
    pub fn new(fd: Option<&'a Fd>) -> ByteReader<'a> {
        let seekable = match fd {
            Some(Fd::Handle(h)) if !h.console && !sys::is_pipe(h.raw()) => {
                let mut cur: i64 = 0;
                // SAFETY: a valid handle; a query that moves nothing.
                unsafe { SetFilePointerEx(h.raw(), 0, &mut cur, 1) != 0 }
            }
            _ => false,
        };
        ByteReader { fd, buf: Vec::new(), pos: 0, seekable, data_used: 0, deadline: None }
    }

    pub fn set_deadline(&mut self, d: Option<std::time::Instant>) {
        self.deadline = d;
    }

    /// With a deadline, wait until a pipe or the console has input.
    fn wait_ready(&self, h: &HandleFd) -> io::Result<()> {
        let Some(deadline) = self.deadline else { return Ok(()) };
        let timed_out = || io::Error::new(io::ErrorKind::TimedOut, "timed out");
        if h.console {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            return if sys::console_char_wait(h.raw(), left) { Ok(()) } else { Err(timed_out()) };
        }
        loop {
            // Data, end of input, or not a pipe: the read won't wait.
            if sys::pipe_available(h.raw()) != Some(0) {
                return Ok(());
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(timed_out());
            }
            std::thread::sleep(left.min(std::time::Duration::from_millis(5)));
        }
    }

    pub fn next(&mut self) -> io::Result<Option<u8>> {
        match self.fd {
            None => Err(io::Error::other("Bad file descriptor")),
            Some(Fd::Null) | Some(Fd::Buffer(_)) | Some(Fd::Clipboard(_)) => Ok(None),
            Some(Fd::Data(d)) => {
                let pos = *d.pos.lock().unwrap();
                let at = pos + self.data_used;
                match d.data.get(at) {
                    Some(&b) => {
                        self.data_used += 1;
                        Ok(Some(b))
                    }
                    None => Ok(None),
                }
            }
            Some(Fd::Handle(h)) => {
                if self.pos < self.buf.len() {
                    self.pos += 1;
                    return Ok(Some(self.buf[self.pos - 1]));
                }
                if self.seekable {
                    self.buf.resize(8192, 0);
                    let n = sys::read(h.raw(), &mut self.buf)?;
                    self.buf.truncate(n);
                    self.pos = 0;
                    if n == 0 {
                        return Ok(None);
                    }
                    self.pos = 1;
                    return Ok(Some(self.buf[0]));
                }
                self.wait_ready(h)?;
                let mut b = [0u8; 1];
                let n = if h.console { read_console(h, &mut b)? } else { sys::read(h.raw(), &mut b)? };
                Ok(if n == 0 { None } else { Some(b[0]) })
            }
        }
    }

    /// Give back what was read ahead.
    pub fn finish(self) {
        match self.fd {
            Some(Fd::Data(d)) => {
                let mut pos = d.pos.lock().unwrap();
                *pos = (*pos + self.data_used).min(d.data.len());
            }
            Some(Fd::Handle(h)) if self.seekable && self.pos < self.buf.len() => {
                let unused = (self.buf.len() - self.pos) as i64;
                // SAFETY: a valid handle; moves back over unread bytes.
                unsafe { SetFilePointerEx(h.raw(), -unused, std::ptr::null_mut(), 1) };
            }
            _ => {}
        }
    }
}

/// Returns Ok(None) if the handle is not seekable.
fn read_record_seekable(h: &HandleFd, delim: u8, limit: usize) -> io::Result<Option<Option<Vec<u8>>>> {
    let mut cur: i64 = 0;
    if unsafe { SetFilePointerEx(h.raw(), 0, &mut cur, 1) } == 0 {
        return Ok(None);
    }
    let mut out = Vec::new();
    let mut buf = vec![0u8; 8192];
    loop {
        let n = sys::read(h.raw(), &mut buf)?;
        if n == 0 {
            return Ok(Some(if out.is_empty() { None } else { Some(out) }));
        }
        let room = limit - out.len();
        let chunk = &buf[..n.min(room)];
        if let Some(i) = chunk.iter().position(|&b| b == delim) {
            out.extend_from_slice(&chunk[..i]);
            let unused = n as i64 - (i as i64 + 1);
            unsafe { SetFilePointerEx(h.raw(), -unused, std::ptr::null_mut(), 1) };
            return Ok(Some(Some(out)));
        }
        out.extend_from_slice(chunk);
        if out.len() >= limit {
            let unused = n as i64 - chunk.len() as i64;
            unsafe { SetFilePointerEx(h.raw(), -unused, std::ptr::null_mut(), 1) };
            return Ok(Some(Some(out)));
        }
    }
}
