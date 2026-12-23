//! Signals for shells and tools that share one process.
//!
//! Ctrl-C reaches every process of a console; in bash each shell of a script
//! gets its own SIGINT. Here they are threads of one process, so each keeps
//! count of the signals it has dealt with: a [`Signal`] only counts how often
//! it was sent, and a running shell's *view* (thread-local) remembers up to
//! where it has seen them. A shell inside another one on the same thread, or
//! on a thread of its own, gets a copy of the view ([`view`], [`set_view`]).

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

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
    /// Set when the shell this thread runs should stop its command.
    wake: Option<Arc<AtomicBool>>,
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
    static WAKE: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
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
    NOW.with(|n| n.job_signal()).or_else(|| WAKE.with(|w| w.borrow().as_ref().is_some_and(|w| w.load(Ordering::Relaxed))).then_some(TERM))
}

/// Whether `kill` could reach this thread (waits then have to poll).
pub fn can_be_killed() -> bool {
    NOW.with(|n| n.killable.get())
}

fn set_killable() {
    let on = JOB.with(|j| j.borrow().is_some()) || WAKE.with(|w| w.borrow().is_some());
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

pub fn set_wake(w: Option<Arc<AtomicBool>>) {
    WAKE.with(|c| *c.borrow_mut() = w);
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
    set_wake(v.wake);
}

impl View {
    /// The view of a background job started from this one. With job
    /// control it is a process group of its own, which Ctrl-C at the
    /// console doesn't reach; without, it ignores SIGINT (bash).
    pub fn background(self, job: Arc<Signal>, job_control: bool) -> View {
        View { ignore_int: self.ignore_int || !job_control, console_off: self.console_off || job_control, job: Some(job), job_seen: 0, wake: None, ..self }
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

#[cfg(test)]
mod tests {
    use super::*;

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
