//! Virtual file descriptors. Each shell instance owns an fd table; entries
//! are cheap `Arc` clones so subshells and pipeline threads share handles
//! the way forked processes would.

use crate::sys;
use std::io::{self, Read, Write};
use std::os::windows::io::OwnedHandle;
use std::sync::{Arc, Mutex, OnceLock};

pub struct HandleFd {
    pub h: OwnedHandle,
    pub console: bool,
    /// Opened for `>>`: each write goes to the end, whoever else writes.
    pub append: bool,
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
        HandleFd { h, console, append: false, carry: Mutex::new(Vec::new()), rcarry: Mutex::new(Vec::new()), first: Default::default() }
    }
    pub fn raw(&self) -> sys::HANDLE {
        sys::raw(&self.h)
    }
}

/// In-memory input (heredocs, here-strings) with a shared read cursor.
pub struct DataFd {
    pub data: Vec<u8>,
    pub pos: Mutex<usize>,
    /// What is left, once a program has it as its input: from then on
    /// everyone reads this, so what the program leaves is still there.
    pipe: std::sync::OnceLock<Arc<HandleFd>>,
}

impl DataFd {
    /// The pipe for a program, made at the first call.
    pub fn pipe(&self) -> io::Result<sys::HANDLE> {
        // Held for the whole call: only one of two callers makes it.
        let mut pos = self.pos.lock().unwrap();
        if let Some(p) = self.pipe.get() {
            return Ok(p.raw());
        }
        const ROOM: usize = 65536;
        let (r, w) = sys::pipe(ROOM as u32)?;
        let left = &self.data[(*pos).min(self.data.len())..];
        // This much fits without a reader.
        let (now, later) = left.split_at(left.len().min(ROOM));
        let all = |w: &OwnedHandle, mut d: &[u8]| {
            while !d.is_empty() {
                match sys::write(sys::raw(w), d) {
                    Ok(n) if n > 0 => d = &d[n..],
                    _ => return false,
                }
            }
            true
        };
        if later.is_empty() {
            all(&w, now);
        } else {
            let d = left.to_vec();
            // Ends when all is read, or when the last reader is gone.
            std::thread::spawn(move || all(&w, &d));
        }
        *pos = self.data.len();
        Ok(self.pipe.get_or_init(|| Arc::new(HandleFd::new(r))).raw())
    }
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
    /// A file opened to be written at its end only.
    pub fn appending(f: std::fs::File) -> Fd {
        Fd::Handle(Arc::new(HandleFd { append: true, ..HandleFd::new(OwnedHandle::from(f)) }))
    }
    pub fn data(d: Vec<u8>) -> Fd {
        Fd::Data(Arc::new(DataFd { data: d, pos: Mutex::new(0), pipe: Default::default() }))
    }
    /// /dev/zero or /dev/urandom: a pipe that is filled until nobody reads it.
    pub fn endless(random: bool) -> io::Result<Fd> {
        let (r, w) = sys::pipe(65536)?;
        std::thread::Builder::new().spawn(move || {
            let mut w = std::fs::File::from(w);
            // Little at first: most want a few bytes for a key or a name.
            let mut buf = vec![0u8; 4096];
            loop {
                if random {
                    qcore::hash::random(&mut buf);
                }
                if w.write_all(&buf).is_err() {
                    break;
                }
                buf.resize(65536, 0);
            }
        })?;
        Ok(Fd::from_handle(r))
    }
    pub fn is_console(&self) -> bool {
        matches!(self, Fd::Handle(h) if h.console)
    }
    /// What to read from: the pipe of data that a program has got too.
    pub fn source(&self) -> Fd {
        match self {
            Fd::Data(d) => d.pipe.get().map_or_else(|| self.clone(), |p| Fd::Handle(p.clone())),
            _ => self.clone(),
        }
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
    /// For a tool, not the shell: once it was killed nothing more comes out.
    tool: bool,
    /// A tool's output to a terminal, collected for a moment.
    held: Option<Arc<Held>>,
    /// What goes out before this: the tool's stdout, for its stderr.
    before: Option<Arc<Held>>,
}

/// Output of a tool to a terminal that isn't shown yet. A line at a time would
/// be slow, and the tool doesn't say when it is going to wait for input or
/// think for a while: another thread shows it after a moment.
pub struct Held {
    fd: Arc<HandleFd>,
    text: Mutex<Vec<u8>>,
}

const HOLD: std::time::Duration = std::time::Duration::from_millis(15);

impl Held {
    fn write(self: &Arc<Self>, buf: &[u8]) -> io::Result<()> {
        static SHOWER: OnceLock<Option<std::sync::mpsc::Sender<Arc<Held>>>> = OnceLock::new();
        let mut text = self.text.lock().unwrap();
        let first = text.is_empty();
        text.extend_from_slice(buf);
        if text.len() >= 32768 {
            return write_console(&self.fd, &std::mem::take(&mut *text));
        }
        drop(text);
        if !first {
            return Ok(());
        }
        let shower = SHOWER.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<Arc<Held>>();
            let run = move || {
                while let Ok(h) = rx.recv() {
                    std::thread::sleep(HOLD);
                    let _ = h.show();
                    for h in rx.try_iter() {
                        let _ = h.show();
                    }
                }
            };
            std::thread::Builder::new().spawn(run).ok().map(|_| tx)
        });
        match shower {
            Some(tx) if tx.send(self.clone()).is_ok() => Ok(()),
            _ => self.show(),
        }
    }

    pub fn show(&self) -> io::Result<()> {
        // Under the lock, so what comes next stays behind it.
        let mut text = self.text.lock().unwrap();
        if text.is_empty() {
            return Ok(());
        }
        let r = write_console(&self.fd, &text);
        text.clear();
        r
    }
}

impl FdWriter {
    pub fn new(fd: Option<&Fd>) -> FdWriter {
        FdWriter { fd: fd.cloned(), tool: false, held: None, before: None }
    }

    /// The stdout and stderr of a tool, and what has to be shown before
    /// something else writes to the terminal.
    pub fn for_tool(out: Option<&Fd>, err: Option<&Fd>) -> (FdWriter, FdWriter, Option<Arc<Held>>) {
        let held = match out {
            Some(Fd::Handle(h)) if h.console => Some(Arc::new(Held { fd: h.clone(), text: Default::default() })),
            _ => None,
        };
        let out = FdWriter { fd: out.cloned(), tool: true, held: held.clone(), before: None };
        (out, FdWriter { fd: err.cloned(), tool: true, held: None, before: held.clone() }, held)
    }

    fn silenced(&self) -> io::Result<()> {
        if self.tool && qcore::signals::can_be_killed() && qcore::signals::pending_kill().is_some() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if let Some(h) = &self.before {
            h.show()?;
        }
        Ok(())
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
    let mut done = done;
    if !done.is_empty() {
        let first = std::mem::take(&mut *h.first.lock().unwrap());
        w.extend(first.encode_utf16());
        // make's counter, in colour: `CC x.o` gets some too.
        if first.contains('\x1b') {
            let blank = done.iter().take_while(|b| **b == b' ').count();
            let tag = done[blank..].iter().take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b"_+-.".contains(b)).count();
            if (2..=14).contains(&tag) && done[blank].is_ascii_uppercase() && matches!(done.get(blank + tag), Some(b' ' | b'\t')) {
                let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
                w.extend(format!("{}\x1b[36m{}\x1b[0m", text(&done[..blank]), text(&done[blank..blank + tag])).encode_utf16());
                done = &done[blank + tag..];
            }
        }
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

thread_local! {
    static BROKEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Did this thread write to a pipe that nobody reads, since the last call?
pub fn broken_pipe() -> bool {
    BROKEN.take()
}

impl Write for FdWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.silenced()?;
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
                if let Some(held) = &self.held {
                    held.write(buf)?;
                    Ok(buf.len())
                } else if h.console {
                    write_console(h, buf)?;
                    Ok(buf.len())
                } else {
                    sys::write(h.raw(), buf).inspect_err(|e| {
                        if qcore::is_broken_pipe(e) {
                            BROKEN.set(true);
                        }
                    })
                }
            }
        }
    }
    fn write_all(&mut self, mut buf: &[u8]) -> io::Result<()> {
        if let Some(Fd::Handle(h)) = &self.fd {
            if h.console {
                self.silenced()?;
                return match &self.held {
                    Some(held) => held.write(buf),
                    None => write_console(h, buf),
                };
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
        self.held.as_ref().map_or(Ok(()), |h| h.show())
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
        match &self.fd.as_ref().map(Fd::source) {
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

/// One record from an fd, with its delimiter unless the input ended first,
/// without taking input that other commands may need. None at the end.
pub fn read_record(fd: Option<&Fd>, delim: u8) -> io::Result<Option<Vec<u8>>> {
    let mut r = ByteReader::new(fd);
    let mut out = Vec::new();
    let end = loop {
        let ahead = r.ahead();
        if !ahead.is_empty() {
            let end = ahead.iter().position(|&b| b == delim);
            let n = end.map_or(ahead.len(), |e| e + 1);
            out.extend_from_slice(&ahead[..n]);
            r.skip(n);
            if end.is_some() {
                break Ok(true);
            }
            continue;
        }
        match r.next() {
            Ok(Some(b)) => {
                out.push(b);
                if b == delim {
                    break Ok(true);
                }
            }
            Ok(None) => break Ok(!out.is_empty()),
            Err(e) => break Err(e),
        }
    };
    r.finish();
    Ok(end?.then_some(out))
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetFilePointerEx(h: sys::HANDLE, dist: i64, newpos: *mut i64, method: u32) -> i32;
}

/// Bytes from an fd one at a time, never consuming more than asked for: a
/// file is read in blocks and the unused part given back by
/// [`ByteReader::finish`], and what waits in a pipe is looked at first and
/// taken by `finish`. A console is read a byte at a time.
pub struct ByteReader {
    fd: Option<Fd>,
    buf: Vec<u8>,
    pos: usize,
    kind: Kind,
    /// Bytes to read one by one before looking ahead in a pipe: that costs
    /// as much as about eight of them.
    singles: u32,
    /// read -t: when to give up waiting for input (ErrorKind::TimedOut).
    deadline: Option<std::time::Instant>,
}

#[derive(PartialEq)]
enum Kind {
    /// `buf` was read, the rest is given back.
    File,
    /// `buf` is still in the pipe.
    Pipe,
    Other,
}

impl ByteReader {
    pub fn new(fd: Option<&Fd>) -> ByteReader {
        let fd = fd.map(Fd::source);
        let kind = match &fd {
            Some(Fd::Handle(h)) if h.console => Kind::Other,
            Some(Fd::Handle(h)) if sys::is_pipe(h.raw()) => Kind::Pipe,
            Some(Fd::Handle(h)) => {
                let mut cur: i64 = 0;
                // SAFETY: a valid handle; a query that moves nothing.
                if unsafe { SetFilePointerEx(h.raw(), 0, &mut cur, 1) != 0 } { Kind::File } else { Kind::Other }
            }
            _ => Kind::Other,
        };
        ByteReader { fd, buf: Vec::new(), pos: 0, kind, singles: 8, deadline: None }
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
            if sys::pipe_available(h.raw()) != Some(0) || qcore::signals::pending_kill().is_some() {
                return Ok(());
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(timed_out());
            }
            std::thread::sleep(left.min(std::time::Duration::from_millis(5)));
        }
    }

    /// What is known of the bytes to come; [`ByteReader::skip`] uses them.
    fn ahead(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    fn skip(&mut self, n: usize) {
        self.pos += n;
    }

    /// Take the bytes used so far out of the pipe.
    fn take(&mut self, h: &HandleFd) {
        let mut left = std::mem::take(&mut self.pos);
        while left > 0 {
            match sys::read(h.raw(), &mut self.buf[..left]) {
                Ok(n) if n > 0 => left -= n,
                _ => break,
            }
        }
        self.buf.clear();
    }

    pub fn next(&mut self) -> io::Result<Option<u8>> {
        if self.pos < self.buf.len() {
            self.pos += 1;
            return Ok(Some(self.buf[self.pos - 1]));
        }
        // Most lines are short.
        let size = if self.buf.is_empty() { 128 } else { 8192 };
        let h = match &self.fd {
            None => return Err(io::Error::other("Bad file descriptor")),
            Some(Fd::Null) | Some(Fd::Buffer(_)) | Some(Fd::Clipboard(_)) => return Ok(None),
            Some(Fd::Data(d)) => {
                let mut pos = d.pos.lock().unwrap();
                *pos = (*pos + std::mem::take(&mut self.pos)).min(d.data.len());
                let left = &d.data[*pos..];
                self.buf.clear();
                self.buf.extend_from_slice(&left[..left.len().min(size)]);
                self.pos = (!left.is_empty()) as usize;
                return Ok(self.buf.first().copied());
            }
            Some(Fd::Handle(h)) => h.clone(),
        };
        match self.kind {
            Kind::File => {
                self.buf.resize(size.max(512), 0);
                self.pos = 0;
                let n = sys::read(h.raw(), &mut self.buf);
                self.buf.truncate(*n.as_ref().unwrap_or(&0));
                n?;
            }
            Kind::Pipe if self.singles > 0 => self.singles -= 1,
            Kind::Pipe => {
                self.take(&h);
                self.buf.resize(1024, 0);
                let n = sys::pipe_peek(h.raw(), &mut self.buf);
                self.buf.truncate(n);
            }
            Kind::Other => {}
        }
        if !self.buf.is_empty() {
            self.pos = 1;
            return Ok(Some(self.buf[0]));
        }
        if self.kind == Kind::File {
            return Ok(None);
        }
        self.wait_ready(&h)?;
        let mut b = [0u8; 1];
        let n = if h.console { read_console(&h, &mut b)? } else { sys::read(h.raw(), &mut b)? };
        Ok(if n == 0 { None } else { Some(b[0]) })
    }

    /// Leave the rest to the next reader.
    pub fn finish(mut self) {
        match self.fd.take() {
            Some(Fd::Data(d)) => {
                let mut pos = d.pos.lock().unwrap();
                *pos = (*pos + self.pos).min(d.data.len());
            }
            Some(Fd::Handle(h)) if self.kind == Kind::Pipe => self.take(&h),
            Some(Fd::Handle(h)) if self.kind == Kind::File && self.pos < self.buf.len() => {
                let unused = (self.buf.len() - self.pos) as i64;
                // SAFETY: a valid handle; moves back over unread bytes.
                unsafe { SetFilePointerEx(h.raw(), -unused, std::ptr::null_mut(), 1) };
            }
            _ => {}
        }
    }
}
