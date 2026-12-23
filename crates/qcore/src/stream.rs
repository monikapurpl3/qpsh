//! Data that needn't fit in memory: a tool reads ahead on one thread,
//! works on another and writes behind on a third, a piece at a time. What
//! fits in one piece is done without threads (starting them costs more
//! than most small files).

use std::collections::VecDeque;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, SyncSender};
use std::sync::Mutex;

/// One piece. Small enough for a processor's cache.
pub const PIECE: usize = 256 << 10;
/// Pieces waiting between two threads.
const WAITING: usize = 8;

/// Why a filter stopped.
#[derive(Debug)]
pub enum Error {
    Read(io::Error),
    Write(io::Error),
    /// The data is bad (or the filter was interrupted).
    Data(String),
}

impl From<String> for Error {
    fn from(s: String) -> Error {
        Error::Data(s)
    }
}

// ------------------------------------------------------------ a pipe

/// A buffer and how much of it is filled. (It keeps its length: clearing
/// one for each piece takes time.)
#[derive(Default)]
struct Buf {
    b: Vec<u8>,
    n: usize,
}

/// The end of a pipe between two threads that is written to. What it has
/// is passed on when it is dropped.
pub struct PipeWriter {
    tx: SyncSender<io::Result<Buf>>,
    free: Receiver<Buf>,
    cur: Buf,
}

pub struct PipeReader {
    rx: Receiver<io::Result<Buf>>,
    free: Sender<Buf>,
    cur: Buf,
    pos: usize,
}

pub fn pipe() -> (PipeWriter, PipeReader) {
    let (tx, rx) = sync_channel(WAITING);
    let (ftx, frx) = channel();
    (PipeWriter { tx, free: frx, cur: Buf::default() }, PipeReader { rx, free: ftx, cur: Buf::default(), pos: 0 })
}

impl PipeWriter {
    /// Pass on what was written so far.
    fn send(&mut self) -> io::Result<()> {
        if self.cur.n == 0 {
            return Ok(());
        }
        // A buffer the reader is done with, or a new one.
        let next = self.free.try_recv().unwrap_or_default();
        self.tx.send(Ok(std::mem::replace(&mut self.cur, next))).map_err(|_| io::ErrorKind::BrokenPipe.into())
    }
    /// The free part of the buffer.
    fn room(&mut self) -> &mut [u8] {
        if self.cur.b.len() < PIECE {
            self.cur.b.resize(PIECE, 0);
        }
        &mut self.cur.b[self.cur.n..]
    }
    /// End with an error, which the reader gets after the data.
    pub fn fail(mut self, e: io::Error) {
        if self.send().is_ok() {
            let _ = self.tx.send(Err(e));
        }
    }
    /// Up to `max` bytes of `src`, without a buffer in between. Returns how
    /// many there were; errors are `src`'s or, a broken pipe, the reader's.
    pub fn read_from(&mut self, src: &mut dyn Read, max: u64) -> Result<u64, Error> {
        let mut all = 0;
        while all < max {
            let room = self.room();
            let n = room.len().min((max - all).min(1 << 30) as usize);
            match src.read(&mut room[..n]) {
                Ok(0) => break,
                Ok(n) => {
                    all += n as u64;
                    self.cur.n += n;
                    if self.cur.n >= PIECE {
                        self.send().map_err(Error::Write)?;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(Error::Read(e)),
            }
        }
        Ok(all)
    }
    /// Pass on `src` to its end, each read at once.
    fn pass(mut self, src: &mut dyn Read) {
        loop {
            match src.read(self.room()) {
                Ok(0) => return,
                Ok(n) => {
                    self.cur.n += n;
                    if self.send().is_err() {
                        return;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return self.fail(e),
            }
        }
    }
}

impl Write for PipeWriter {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let room = self.room();
        let n = b.len().min(room.len());
        room[..n].copy_from_slice(&b[..n]);
        self.cur.n += n;
        if self.cur.n >= PIECE {
            self.send()?;
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.send()
    }
}

impl Drop for PipeWriter {
    fn drop(&mut self) {
        let _ = self.send();
    }
}

impl BufRead for PipeReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.pos >= self.cur.n {
            let mut old = std::mem::take(&mut self.cur);
            self.pos = 0;
            if !old.b.is_empty() {
                old.n = 0;
                let _ = self.free.send(old);
            }
            match self.rx.recv() {
                Ok(Ok(v)) => self.cur = v,
                Ok(Err(e)) => return Err(e),
                Err(_) => {}
            }
        }
        Ok(&self.cur.b[self.pos..self.cur.n])
    }
    fn consume(&mut self, n: usize) {
        self.pos += n;
    }
}

impl Read for PipeReader {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let have = self.fill_buf()?;
        let n = have.len().min(b.len());
        b[..n].copy_from_slice(&have[..n]);
        self.consume(n);
        Ok(n)
    }
}

/// A writer whose data goes to `work`: on a thread of its own if it is more
/// than a piece, else on this one at the end.
pub struct Behind<'s, 'e, F, R> {
    scope: &'s std::thread::Scope<'s, 'e>,
    first: Vec<u8>,
    work: Option<F>,
    run: Option<(PipeWriter, std::thread::ScopedJoinHandle<'s, R>)>,
}

impl<'s, F: FnOnce(&mut dyn BufRead) -> R + Send + 's, R: Send + 's> Behind<'s, '_, F, R> {
    pub fn new<'e>(scope: &'s std::thread::Scope<'s, 'e>, work: F) -> Behind<'s, 'e, F, R> {
        Behind { scope, first: Vec::new(), work: Some(work), run: None }
    }
    fn start(&mut self) -> io::Result<&mut PipeWriter> {
        if self.run.is_none() {
            let (mut w, mut r) = pipe();
            w.write_all(&std::mem::take(&mut self.first))?;
            let work = self.work.take().ok_or(io::ErrorKind::BrokenPipe)?;
            self.run = Some((w, self.scope.spawn(move || work(&mut r))));
        }
        Ok(&mut self.run.as_mut().expect("just set").0)
    }
    /// [`PipeWriter::read_from`].
    pub fn read_from(&mut self, src: &mut dyn Read, max: u64) -> Result<u64, Error> {
        if self.run.is_none() && self.first.len() as u64 + max < PIECE as u64 {
            return src.take(max).read_to_end(&mut self.first).map(|n| n as u64).map_err(Error::Read);
        }
        self.start().map_err(Error::Write)?.read_from(src, max)
    }
    /// The end of the data: what `work` returns.
    pub fn finish(mut self) -> Option<R> {
        match self.run.take() {
            Some((w, h)) => {
                drop(w);
                h.join().ok()
            }
            None => self.work.take().map(|w| w(&mut &self.first[..])),
        }
    }
}

impl<'s, F: FnOnce(&mut dyn BufRead) -> R + Send + 's, R: Send + 's> Write for Behind<'s, '_, F, R> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.run.is_none() && self.first.len() + b.len() < PIECE {
            self.first.extend_from_slice(b);
            return Ok(b.len());
        }
        self.start()?.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// ------------------------------------------------------------ running a filter

/// Give `each` all of `src`, every read at once. What there is after the
/// first megabyte is read on a thread of its own.
pub fn pieces(src: &mut (dyn Read + Send), each: &mut dyn FnMut(&[u8]) -> Result<(), Error>) -> Result<(), Error> {
    let stop = || if crate::interrupted() { Err(Error::Data("interrupted".into())) } else { Ok(()) };
    // One buffer a thread, for many small files.
    thread_local!(static BUF: std::cell::Cell<Vec<u8>> = const { std::cell::Cell::new(Vec::new()) });
    let mut buf = BUF.take();
    buf.resize(PIECE, 0);
    let mut n = 0;
    let r = loop {
        if n >= 4 * PIECE {
            break Ok(false);
        }
        if let Err(e) = stop() {
            break Err(e);
        }
        match src.read(&mut buf) {
            Ok(0) => break Ok(true),
            Ok(k) => {
                if let Err(e) = each(&buf[..k]) {
                    break Err(e);
                }
                n += k;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => break Err(Error::Read(e)),
        }
    };
    BUF.set(buf);
    if r? {
        return Ok(());
    }
    std::thread::scope(|s| {
        let mut r = ahead(s, Vec::new(), src);
        loop {
            stop()?;
            let b = r.fill_buf().map_err(Error::Read)?;
            if b.is_empty() {
                return Ok(());
            }
            each(b)?;
            let n = b.len();
            r.consume(n);
        }
    })
}

/// Append to `buf` until it has `want` bytes; less only at the end.
pub fn fill(src: &mut dyn BufRead, buf: &mut Vec<u8>, want: usize) -> io::Result<()> {
    while buf.len() < want {
        let b = match src.fill_buf() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            r => r?,
        };
        if b.is_empty() {
            break;
        }
        let n = b.len().min(want - buf.len());
        buf.extend_from_slice(&b[..n]);
        src.consume(n);
    }
    Ok(())
}

/// The first piece of `src`, and whether that is all there is.
pub fn first_piece(src: &mut dyn Read) -> io::Result<(Vec<u8>, bool)> {
    let mut v = Vec::new();
    src.take(PIECE as u64).read_to_end(&mut v)?;
    let all = v.len() < PIECE;
    Ok((v, all))
}

/// Collects small writes.
struct Gather<'a> {
    dst: &'a mut dyn Write,
    buf: Vec<u8>,
    err: Option<io::Error>,
}

impl Gather<'_> {
    fn pass(&mut self) -> io::Result<()> {
        let r = self.dst.write_all(&self.buf);
        self.buf.clear();
        r.inspect_err(|e| self.err = Some(copy_error(e)))
    }
}

impl Write for Gather<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(b);
        if self.buf.len() >= PIECE {
            self.pass()?;
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.pass()
    }
}

fn copy_error(e: &io::Error) -> io::Error {
    match e.raw_os_error() {
        Some(n) => io::Error::from_raw_os_error(n),
        None => e.kind().into(),
    }
}

/// Run `work` on `src` and `dst`, on up to three threads. The error is
/// one of writing `dst`; `work` sees it as a broken pipe.
pub fn run<T>(src: &mut (dyn Read + Send), dst: &mut (dyn Write + Send), work: impl FnOnce(&mut dyn BufRead, &mut dyn Write) -> T) -> (T, Option<io::Error>) {
    let (first, all) = match first_piece(src) {
        Ok(x) => x,
        // `work` gets it.
        Err(e) => {
            let (w, mut r) = pipe();
            w.fail(e);
            return (work(&mut r, &mut io::sink()), None);
        }
    };
    if all {
        let mut g = Gather { dst, buf: Vec::new(), err: None };
        let r = work(&mut &first[..], &mut g);
        if g.err.is_none() {
            let _ = g.pass();
        }
        return (r, g.err);
    }
    std::thread::scope(|s| {
        let mut input = ahead(s, first, src);
        let (mut w, r) = pipe();
        let behind = s.spawn(move || drain(r, dst));
        let t = work(&mut input, &mut w);
        drop(input);
        drop(w);
        (t, behind.join().unwrap_or(None))
    })
}

/// `first` and then the rest of `src`, read on a thread of its own.
pub fn ahead<'s, 'e>(s: &'s std::thread::Scope<'s, 'e>, first: Vec<u8>, src: &'s mut (dyn Read + Send)) -> PipeReader {
    let (mut w, r) = pipe();
    s.spawn(move || {
        w.cur = Buf { n: first.len(), b: first };
        if w.send().is_ok() {
            w.pass(src);
        }
    });
    r
}

/// Write all of it; the error, if one stopped that.
pub fn drain(mut r: PipeReader, dst: &mut dyn Write) -> Option<io::Error> {
    loop {
        let n = match r.fill_buf() {
            Ok([]) | Err(_) => return dst.flush().err(),
            Ok(b) => {
                if let Err(e) = dst.write_all(b) {
                    return Some(e);
                }
                b.len()
            }
        };
        r.consume(n);
    }
}

/// `work` on every job, on `threads` threads, with the results in order on
/// this one. Up to two jobs a thread wait in memory.
pub fn ordered<J: Send, R: Send, S>(threads: usize, mut next: impl FnMut() -> Result<Option<J>, Error>, state: impl Fn() -> S + Sync, work: impl Fn(&mut S, J) -> R + Sync, mut result: impl FnMut(R) -> Result<(), Error>) -> Result<(), Error> {
    let Some(first) = next()? else { return Ok(()) };
    let mut second = if threads > 1 { next() } else { Ok(None) };
    if threads <= 1 || matches!(second, Ok(None)) {
        let mut s = state();
        result(work(&mut s, first))?;
        while let Some(j) = next()? {
            result(work(&mut s, j))?;
        }
        return Ok(());
    }
    let (tx, rx) = channel::<(J, SyncSender<R>)>();
    let rx = Mutex::new(rx);
    std::thread::scope(|s| {
        let mut waiting: VecDeque<Receiver<R>> = VecDeque::new();
        let mut started = 0;
        let mut give = |j: J, waiting: &mut VecDeque<Receiver<R>>| {
            if started < threads {
                started += 1;
                let (rx, state, work) = (&rx, &state, &work);
                s.spawn(move || {
                    let mut st = state();
                    loop {
                        let got = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                        let Ok((j, back)) = got else { break };
                        let _ = back.send(work(&mut st, j));
                    }
                });
            }
            let (btx, brx) = sync_channel(1);
            waiting.push_back(brx);
            let _ = tx.send((j, btx));
        };
        give(first, &mut waiting);
        let mut take = |waiting: &mut VecDeque<Receiver<R>>| match waiting.pop_front().map(|r| r.recv()) {
            Some(Ok(r)) => result(r),
            _ => Err(Error::Data("internal error".into())),
        };
        let mut r = loop {
            match std::mem::replace(&mut second, Ok(None)) {
                Ok(Some(j)) => give(j, &mut waiting),
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            }
            if waiting.len() >= threads * 2 {
                if let Err(e) = take(&mut waiting) {
                    waiting.clear();
                    break Err(e);
                }
            }
            second = if crate::interrupted() { Err(Error::Data("interrupted".into())) } else { next() };
        };
        // What came before an error still counts.
        while !waiting.is_empty() {
            if let Err(e) = take(&mut waiting) {
                waiting.clear();
                r = r.and(Err(e));
            }
        }
        drop(tx);
        r
    })
}

// ------------------------------------------------------------ files

/// A file being written; unless finished, it goes again.
pub struct OutFile {
    file: Option<std::fs::File>,
    path: PathBuf,
}

impl OutFile {
    /// Refuses to replace a file unless `force`.
    pub fn create(path: &Path, force: bool) -> io::Result<OutFile> {
        let mut o = std::fs::OpenOptions::new();
        o.write(true);
        if force {
            o.create(true).truncate(true);
            // A read-only file can't be truncated: drop the flag first.
            if let Ok(m) = std::fs::metadata(path) {
                if m.permissions().readonly() {
                    let mut p = m.permissions();
                    #[allow(clippy::permissions_set_readonly_false)]
                    p.set_readonly(false);
                    let _ = std::fs::set_permissions(path, p);
                }
            }
        } else {
            o.create_new(true);
        }
        Ok(OutFile { file: Some(o.open(path)?), path: path.to_path_buf() })
    }
    pub fn file(&mut self) -> &mut std::fs::File {
        self.file.as_mut().expect("open until finished")
    }
    /// It is complete: give it the times and the read-only flag of `like`.
    pub fn finish(mut self, like: Option<&std::fs::Metadata>) {
        let Some(f) = self.file.take() else { return };
        let Some(m) = like else { return };
        let mut t = std::fs::FileTimes::new();
        if let Ok(a) = m.accessed() {
            t = t.set_accessed(a);
        }
        if let Ok(w) = m.modified() {
            t = t.set_modified(w);
        }
        let _ = f.set_times(t);
        drop(f);
        if m.permissions().readonly() {
            let _ = std::fs::set_permissions(&self.path, m.permissions());
        }
    }
}

impl Drop for OutFile {
    fn drop(&mut self) {
        if self.file.take().is_some() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// What a filter makes of data in memory, up to its error if it has one.
pub fn in_memory<T>(data: &[u8], work: impl FnOnce(&mut dyn BufRead, &mut dyn Write) -> Result<T, Error>) -> (Vec<u8>, Result<T, String>) {
    let mut out = Vec::new();
    let r = work(&mut &data[..], &mut out).map_err(|e| match e {
        Error::Read(e) | Error::Write(e) => e.to_string(),
        Error::Data(e) => e,
    });
    (out, r)
}

/// Where a filter's output goes.
pub enum To {
    Stdout,
    /// It is only checked.
    Nowhere,
    File(OutFile),
}

/// [`run`] from a file, or the tool's stdin, to `to`.
pub fn filter<T>(ctx: &mut crate::Ctx, from: &mut Option<std::fs::File>, to: &mut To, work: impl FnOnce(&mut dyn BufRead, &mut dyn Write) -> T) -> (T, Option<io::Error>) {
    let src: &mut (dyn Read + Send) = match from {
        Some(f) => f,
        None => &mut *ctx.stdin,
    };
    match to {
        To::Stdout => run(src, &mut *ctx.stdout, work),
        To::Nowhere => run(src, &mut io::sink(), work),
        To::File(f) => run(src, f.file(), work),
    }
}

/// The first `n` bytes of a file, which is then at its start again.
pub fn peek(f: &mut std::fs::File, n: usize) -> io::Result<Vec<u8>> {
    let mut v = Vec::new();
    f.take(n as u64).read_to_end(&mut v)?;
    io::Seek::rewind(f)?;
    Ok(v)
}

/// The PC's memory in bytes.
pub fn ram() -> u64 {
    #[repr(C)]
    #[derive(Default)]
    struct MemoryStatusEx {
        length: u32,
        load: u32,
        total: u64,
        rest: [u64; 6],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(m: *mut MemoryStatusEx) -> i32;
    }
    let mut m = MemoryStatusEx { length: size_of::<MemoryStatusEx>() as u32, ..Default::default() };
    // SAFETY: the struct has the size it says.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 { 4 << 30 } else { m.total }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_in_order() {
        let data: Vec<u8> = (0..3 * PIECE + 17).map(|i| (i * i >> 7) as u8).collect();
        for n in [0, 1, PIECE - 1, PIECE, PIECE + 1, data.len()] {
            let mut out = Vec::new();
            let (r, e) = run(&mut &data[..n], &mut out, |r, w| io::copy(r, w).unwrap());
            assert!(e.is_none() && r == n as u64 && out == data[..n], "{n}");
        }
        // More jobs than threads, of uneven length.
        for threads in [1, 3, 8] {
            let (mut i, mut got) = (0u64, Vec::new());
            let next = || {
                i += 1;
                Ok((i <= 100).then_some(i))
            };
            let work = |_: &mut (), j: u64| {
                std::thread::sleep(std::time::Duration::from_micros(j * 7919 % 300));
                j * 2
            };
            ordered(threads, next, || (), work, |r| {
                got.push(r);
                Ok(())
            })
            .unwrap();
            assert_eq!(got, (1..=100).map(|x| x * 2).collect::<Vec<_>>());
        }
    }

    #[test]
    fn work_behind() {
        let data: Vec<u8> = (0..5 * PIECE + 3).map(|i| (i % 251) as u8).collect();
        for n in [0, 9, PIECE - 1, PIECE, PIECE + 1, data.len()] {
            for step in [7, 1000, PIECE, data.len()] {
                let got = std::thread::scope(|s| {
                    let mut b = Behind::new(s, |r| {
                        let mut v = Vec::new();
                        r.read_to_end(&mut v).map(|_| v)
                    });
                    for (i, c) in data[..n].chunks(step).enumerate() {
                        if i % 2 == 0 {
                            b.write_all(c).unwrap();
                        } else {
                            // Asked for more than there is.
                            assert_eq!(b.read_from(&mut &c[..], c.len() as u64 + 5).unwrap(), c.len() as u64);
                        }
                    }
                    b.finish()
                });
                assert!(got.unwrap().unwrap() == data[..n], "{n} {step}");
            }
        }
        let mut out = Vec::new();
        pieces(&mut &data[..], &mut |b| out.write_all(b).map_err(Error::Write)).unwrap();
        assert!(out == data);
    }

    #[test]
    fn errors_end_it() {
        struct Full(usize);
        impl Write for Full {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0 = self.0.checked_sub(b.len()).ok_or(io::Error::from_raw_os_error(112))?;
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let data = vec![1u8; 40 * PIECE];
        for n in [100, data.len()] {
            let (r, e) = run(&mut &data[..n], &mut Full(50), |r, w| io::copy(r, w));
            assert_eq!(e.unwrap().raw_os_error(), Some(112));
            assert!(r.is_err() || n == 100);
        }
        // An error of reading comes after what was read.
        struct Bad(usize);
        impl Read for Bad {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                self.0 = self.0.checked_sub(b.len()).ok_or(io::Error::from_raw_os_error(23))?;
                Ok(b.len())
            }
        }
        let mut out = Vec::new();
        let (r, _) = run(&mut Bad(20 * PIECE), &mut out, |r, w| io::copy(r, w));
        assert_eq!(r.unwrap_err().raw_os_error(), Some(23));
        assert_eq!(out.len(), 20 * PIECE);
        // An error among the results ends the threads.
        let mut n = 0;
        let r = ordered(4, || Ok(Some(1)), || (), |_, j| j, |_| {
            n += 1;
            if n == 10 { Err(Error::Data("stop".into())) } else { Ok(()) }
        });
        assert!(matches!(r, Err(Error::Data(s)) if s == "stop"));
    }
}
