//! Signals for shells and tools that share one process.
//!
//! Ctrl-C reaches every process of a console; in bash each shell of a script
//! gets its own SIGINT. Here they are threads of one process, so each keeps
//! count of the signals it has dealt with: a [`Signal`] only counts how often
//! it was sent, and a running shell's *view* (thread-local) remembers up to
//! where it has seen them. A shell inside another one on the same thread, or
//! on a thread of its own, gets a copy of the view ([`view`], [`set_view`]).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

pub const INT: u32 = 2;
pub const KILL: u32 = 9;
pub const TERM: u32 = 15;

/// Something signals are sent to: the console (Ctrl-C) or a background job.
#[derive(Default)]
pub struct Signal {
    count: AtomicU64,
    last: AtomicU32,
}

impl Signal {
    pub const fn new() -> Signal {
        Signal { count: AtomicU64::new(0), last: AtomicU32::new(0) }
    }
    pub fn raise(&self, n: u32) {
        self.last.store(n, Ordering::SeqCst);
        self.count.fetch_add(1, Ordering::SeqCst);
        end_waits(self as *const Signal as usize);
    }
    #[inline]
    pub fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }
}

/// Ctrl-C (raised by the console handler).
pub static CONSOLE: Signal = Signal::new();

/// What the shell or tool running on a thread knows about signals.
#[derive(Clone, Default)]
pub struct View {
    console_seen: u64,
    /// SIGINT is ignored (`trap '' INT`; background jobs without job
    /// control), however it comes.
    ignore_int: bool,
    /// Ctrl-C isn't for this one: a job with its own process group.
    console_off: bool,
    /// The background job this belongs to.
    job: Option<Arc<Signal>>,
    job_seen: u64,
    /// Set when a shell this thread runs should stop its command: one flag
    /// for each, the innermost last.
    wake: Vec<Arc<AtomicBool>>,
    group: Option<Arc<Group>>,
}

/// All that a command with a time limit starts, which ends with it when time is up.
pub struct Group {
    /// Background jobs in this process.
    jobs: Mutex<Vec<Weak<Signal>>>,
    /// Programs: the shell's own way to hold them.
    pub programs: Box<dyn std::any::Any + Send + Sync>,
    pub outer: Option<Arc<Group>>,
}

impl Group {
    pub fn new(programs: Box<dyn std::any::Any + Send + Sync>) -> Arc<Group> {
        Arc::new(Group { jobs: Mutex::new(Vec::new()), programs, outer: group() })
    }

    fn add(&self, job: &Arc<Signal>) {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        jobs.retain(|j| j.strong_count() > 0);
        jobs.push(Arc::downgrade(job));
        drop(jobs);
        if let Some(o) = &self.outer {
            o.add(job);
        }
    }

    /// Send the jobs a signal.
    pub fn raise(&self, n: u32) {
        let jobs: Vec<_> = self.jobs.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
        for j in jobs {
            j.raise(n);
        }
    }
}

/// The group that this thread works in, if it has a time limit.
pub fn group() -> Option<Arc<Group>> {
    GROUP.with(|g| g.borrow().clone())
}

/// The plain part of a thread's view, looked at before every command.
struct Now {
    /// UNSET: a thread nobody gave a view (a tool's helper) starts with
    /// the signals from its first look on.
    seen: Cell<u64>,
    /// There is a JOB or a WAKE to look at.
    killable: Cell<bool>,
    ignore: Cell<bool>,
    off: Cell<bool>,
    job_seen: Cell<u64>,
}

const UNSET: u64 = u64::MAX;

thread_local! {
    static NOW: Now = const { Now { seen: Cell::new(UNSET), killable: Cell::new(false), ignore: Cell::new(false), off: Cell::new(false), job_seen: Cell::new(0) } };
    static JOB: RefCell<Option<Arc<Signal>>> = const { RefCell::new(None) };
    static WAKE: RefCell<Vec<Arc<AtomicBool>>> = const { RefCell::new(Vec::new()) };
    static GROUP: RefCell<Option<Arc<Group>>> = const { RefCell::new(None) };
}

impl Now {
    fn seen(&self) -> u64 {
        if self.seen.get() == UNSET {
            self.seen.set(CONSOLE.count());
        }
        self.seen.get()
    }

    fn job_signal(&self) -> Option<u32> {
        JOB.with(|j| {
            let j = j.borrow();
            let j = j.as_ref()?;
            let c = j.count();
            if c == self.job_seen.get() {
                return None;
            }
            let n = j.last.load(Ordering::SeqCst);
            if n == INT && self.ignore.get() {
                self.job_seen.set(c);
                return None;
            }
            Some(n)
        })
    }

    fn console_signal(&self) -> bool {
        let c = CONSOLE.count();
        if c == self.seen() {
            return false;
        }
        if self.ignore.get() || self.off.get() {
            self.seen.set(c);
            return false;
        }
        true
    }
}

/// A signal is waiting: long-running tools stop what they do.
#[inline]
pub fn interrupted() -> bool {
    NOW.with(|n| {
        if n.seen.get() == CONSOLE.count() && !n.killable.get() {
            return false;
        }
        n.console_signal() || pending_kill().is_some()
    })
}

/// The signal `kill` sent this thread's job (or shell), if one is waiting.
pub fn pending_kill() -> Option<u32> {
    NOW.with(|n| n.job_signal()).or_else(|| woken(None).then_some(TERM))
}

/// Whether the shell on this thread, or one around it, was sent a signal,
/// `but` for this one.
pub fn woken(but: Option<&Arc<AtomicBool>>) -> bool {
    WAKE.with(|w| w.borrow().iter().any(|w| w.load(Ordering::Relaxed) && but.is_none_or(|b| !Arc::ptr_eq(b, w))))
}

/// Whether `kill` could reach this thread (waits then have to poll).
pub fn can_be_killed() -> bool {
    NOW.with(|n| n.killable.get())
}

fn set_killable() {
    let on = JOB.with(|j| j.borrow().is_some()) || WAKE.with(|w| !w.borrow().is_empty());
    NOW.with(|n| n.killable.set(on));
}

/// The next waiting signal, now seen.
pub fn take() -> Option<u32> {
    NOW.with(|now| {
        if let Some(n) = now.job_signal() {
            now.job_seen.set(JOB.with(|j| j.borrow().as_ref().map_or(0, |j| j.count())));
            return Some(n);
        }
        if now.console_signal() {
            now.seen.set(CONSOLE.count());
            return Some(INT);
        }
        None
    })
}

/// Forget Ctrl-C up to now (at a prompt).
pub fn clear_console() {
    NOW.with(|n| n.seen.set(CONSOLE.count()));
}

/// Take back [`clear_console`]: Ctrl-C after `seen` still waits.
pub fn unclear_console(seen: u64) {
    NOW.with(|n| n.seen.set(n.seen().min(seen)));
}

pub fn set_ignore_int(on: bool) {
    // What came before counts as it did then.
    if on {
        clear_console();
    }
    NOW.with(|n| n.ignore.set(on));
}

/// Programs started now must not get Ctrl-C.
pub fn shielded() -> bool {
    NOW.with(|n| n.ignore.get() || n.off.get())
}

pub fn ignoring_int() -> bool {
    NOW.with(|n| n.ignore.get())
}

/// The flag of the shell that starts on this thread. ([`set_view`] takes it
/// away.)
pub fn add_wake(w: Arc<AtomicBool>) {
    WAKE.with(|c| c.borrow_mut().push(w));
    set_killable();
}

/// This thread's view, for a thread working for it or a shell inside it.
pub fn view() -> View {
    NOW.with(|n| View {
        console_seen: n.seen(),
        ignore_int: n.ignore.get(),
        console_off: n.off.get(),
        job: JOB.with(|j| j.borrow().clone()),
        job_seen: n.job_seen.get(),
        wake: WAKE.with(|w| w.borrow().clone()),
        group: group(),
    })
}

pub fn set_view(v: View) {
    NOW.with(|n| {
        n.seen.set(v.console_seen);
        n.ignore.set(v.ignore_int);
        n.off.set(v.console_off);
        n.job_seen.set(v.job_seen);
    });
    JOB.with(|j| *j.borrow_mut() = v.job);
    WAKE.with(|w| *w.borrow_mut() = v.wake);
    GROUP.with(|g| *g.borrow_mut() = v.group);
    set_killable();
}

impl View {
    /// The view of a background job started from this one. With job
    /// control it is a process group of its own, which Ctrl-C at the
    /// console doesn't reach; without, it ignores SIGINT (bash).
    pub fn background(self, job: Arc<Signal>, job_control: bool) -> View {
        if let Some(g) = &self.group {
            g.add(&job);
        }
        View { ignore_int: self.ignore_int || !job_control, console_off: self.console_off || job_control, job: Some(job), job_seen: 0, wake: Vec::new(), ..self }
    }
    /// The view of a process substitution: Ctrl-C reaches it, and `kill $!`
    /// (in a background job, what stops that).
    pub fn beside(self, job: Arc<Signal>) -> View {
        let (job, job_seen) = match self.job {
            Some(j) => (j, self.job_seen),
            None => {
                if let Some(g) = &self.group {
                    g.add(&job);
                }
                (job, 0)
            }
        };
        View { job: Some(job), job_seen, wake: Vec::new(), ..self }
    }
    /// The view of what ends with this group.
    pub fn within(self, group: Option<Arc<Group>>) -> View {
        View { group: group.or(self.group), ..self }
    }
    /// The view of a command with a time limit, which `job` stops. In a
    /// background job SIGINT reaches it that way only (as with timeout,
    /// which handles SIGINT, so its command starts with it not ignored).
    pub fn limited(self, job: Arc<Signal>) -> View {
        View { ignore_int: false, console_off: self.console_off || self.ignore_int, job: Some(job), job_seen: 0, ..self }
    }
}

/// How far a shell inside this one got with the signals ([`nested`]).
#[derive(Clone, Copy)]
pub struct Handled {
    console: u64,
    job: u64,
}

/// Run a shell inside the one on this thread. It has its own copy of the
/// view, so afterwards a signal that came meanwhile still waits for the
/// outer one; what the inner one dealt with is returned.
pub fn nested<T>(f: impl FnOnce() -> T) -> (T, Handled) {
    let before = view();
    let r = f();
    // (An ignored signal is dealt with by looking at it.)
    interrupted();
    let h = NOW.with(|n| Handled { console: n.seen(), job: n.job_seen.get() });
    set_view(before);
    (r, h)
}

/// The inner shell of [`nested`] handled a SIGINT itself and went on or
/// ended normally: then it isn't one for the outer shell either (bash
/// decides by how the child it waits for ended).
pub fn accept(h: Handled) {
    NOW.with(|n| {
        n.seen.set(n.seen().max(h.console));
        if JOB.with(|j| j.borrow().as_ref().is_some_and(|j| j.last.load(Ordering::SeqCst) == INT)) {
            n.job_seen.set(n.job_seen.get().max(h.job));
        }
    });
}

// ---- threads that wait in a read or write
//
// A process that waits for a silent pipe can be killed; a thread can't. It
// says where it is while it waits, and a signal then cancels the call.

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
    fn OpenThread(access: u32, inherit: i32, id: u32) -> *mut c_void;
    fn CancelSynchronousIo(thread: *mut c_void) -> i32;
    fn CloseHandle(h: *mut c_void) -> i32;
    fn PeekNamedPipe(h: *mut c_void, buf: *mut c_void, n: u32, read: *mut u32, avail: *mut u32, left: *mut u32) -> i32;
}

const THREAD_TERMINATE: u32 = 1;
const ERROR_OPERATION_ABORTED: i32 = 995;

/// A handle to this thread, opened when it first waits.
struct ThisThread(*mut c_void);

impl Drop for ThisThread {
    fn drop(&mut self) {
        // SAFETY: our own handle, not in WAITING any more.
        unsafe { CloseHandle(self.0) };
    }
}

thread_local! {
    // SAFETY: plain calls; a null handle is never used.
    static THREAD: ThisThread = unsafe { ThisThread(OpenThread(THREAD_TERMINATE, 0, GetCurrentThreadId())) };
}

struct Waiting {
    thread: usize,
    /// Addresses of the [`Signal`] and the wake flag that can reach it.
    job: usize,
    wake: Vec<usize>,
}

static WAITING: Mutex<Vec<Waiting>> = Mutex::new(Vec::new());

fn waiting_list() -> std::sync::MutexGuard<'static, Vec<Waiting>> {
    WAITING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Cancel what the threads that `by` can reach wait for. A thread may be just
/// about to wait, so look again until none is left (they end quickly).
fn end_waits(by: usize) {
    for turn in 0..50 {
        let list = waiting_list();
        let mut any = false;
        for w in list.iter().filter(|w| w.job == by || w.wake.contains(&by)) {
            // SAFETY: the thread removes itself before it closes the handle.
            unsafe { CancelSynchronousIo(w.thread as *mut c_void) };
            any = true;
        }
        drop(list);
        if !any {
            return;
        }
        if turn > 0 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

/// Set the flag of [`add_wake`], also for a thread that waits.
pub fn wake(w: &Arc<AtomicBool>) {
    w.store(true, Ordering::SeqCst);
    end_waits(Arc::as_ptr(w) as usize);
}

/// A read or write that may wait for another program. None: a signal for
/// this thread ended the wait, or was there before and `ready` says that it
/// would wait.
pub fn waiting<T>(ready: impl Fn() -> bool, mut call: impl FnMut() -> io::Result<T>) -> io::Result<Option<T>> {
    if !can_be_killed() {
        return call().map(Some);
    }
    let thread = THREAD.with(|t| t.0) as usize;
    if thread == 0 {
        return call().map(Some);
    }
    let job = JOB.with(|j| j.borrow().as_ref().map_or(0, |j| Arc::as_ptr(j) as usize));
    let wake = WAKE.with(|w| w.borrow().iter().map(|w| Arc::as_ptr(w) as usize).collect());
    waiting_list().push(Waiting { thread, job, wake });
    let r = loop {
        if pending_kill().is_some() && !ready() {
            break Ok(None);
        }
        match call() {
            Err(e) if e.raw_os_error() == Some(ERROR_OPERATION_ABORTED) => {}
            r => break r.map(Some),
        }
    };
    let mut list = waiting_list();
    if let Some(i) = list.iter().position(|w| w.thread == thread) {
        list.swap_remove(i);
    }
    r
}

/// Read from a file that may be a pipe: `cat <(command)`. As with the shell's
/// own pipes, a signal for this thread is the end of its input.
pub fn read_file(f: &mut std::fs::File, buf: &mut [u8]) -> io::Result<usize> {
    use std::io::Read;
    use std::os::windows::io::AsRawHandle;
    if !can_be_killed() {
        return f.read(buf);
    }
    let h = f.as_raw_handle();
    let ready = || {
        let mut avail = 0u32;
        let null = std::ptr::null_mut::<u32>();
        // SAFETY: the file is open and only `avail` is written.
        unsafe { PeekNamedPipe(h, null.cast(), 0, null, &mut avail, null) == 0 || avail > 0 }
    };
    Ok(waiting(ready, || f.read(buf))?.unwrap_or(0))
}

/// [`read_file`] as a reader.
pub struct FileReader(pub std::fs::File);

impl io::Read for FileReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        read_file(&mut self.0, buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signal_ends_a_read() {
        use std::io::Read;
        let (mut r, _w) = io::pipe().unwrap();
        let j = Arc::new(Signal::new());
        let view = View::default().limited(j.clone());
        let h = std::thread::spawn(move || {
            set_view(view);
            waiting(|| false, || r.read(&mut [0; 1])).unwrap()
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        j.raise(TERM);
        assert_eq!(h.join().unwrap(), None);
    }

    #[test]
    fn a_signal_ends_a_write() {
        use std::io::Write;
        for size in [100, 5000, 100_000] {
            let (_r, mut w) = io::pipe().unwrap();
            let j = Arc::new(Signal::new());
            let view = View::default().limited(j.clone());
            let h = std::thread::spawn(move || {
                set_view(view);
                let buf = vec![b'x'; size];
                loop {
                    let r = waiting(|| false, || w.write(&buf));
                    if !matches!(r, Ok(Some(_))) || pending_kill().is_some() {
                        break r;
                    }
                }
            });
            std::thread::sleep(std::time::Duration::from_millis(100));
            j.raise(TERM);
            assert!(!matches!(h.join().unwrap(), Ok(Some(n)) if n == size));
        }
    }

    #[test]
    fn jobs_and_nested_views() {
        let j = Arc::new(Signal::new());
        set_view(View::default().limited(j.clone()));
        assert!(!interrupted());
        j.raise(TERM);
        // The inner shell takes it; it still waits for the outer one.
        let (n, h) = nested(take);
        assert_eq!(n, Some(TERM));
        accept(h);
        assert_eq!(take(), Some(TERM));
        assert!(!interrupted());
        // SIGINT that the inner one handled is done with.
        j.raise(INT);
        let (n, h) = nested(take);
        assert_eq!(n, Some(INT));
        accept(h);
        assert!(!interrupted());
        // Without job control a background job ignores SIGINT.
        let b = Arc::new(Signal::new());
        set_view(View::default().background(b.clone(), false));
        b.raise(INT);
        assert!(!interrupted());
        b.raise(TERM);
        assert_eq!(take(), Some(TERM));
        set_view(View::default());
    }
}
