//! What a quiet `configure` is doing. FFmpeg's, for one, prints nothing
//! until it is done. After a moment of silence the terminal's last line
//! shows how far the script is, and the line goes away as soon as anything
//! else writes to the terminal or reads from it. The taskbar shows the
//! progress too (OSC 9;4), as for make.
//!
//! `QPSH_PROGRESS=0` turns it off, and 1 on for every script.

use crate::shell::exec::Shell;
use crate::sys;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long a script has to be silent.
const QUIET: Duration = Duration::from_millis(1500);

static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The line of the script, as last told by [`at`].
static LINE: AtomicU32 = AtomicU32::new(0);
/// The script: its shell's `cur_source`, and how deep in functions the
/// shell was when it started.
static SOURCE: AtomicUsize = AtomicUsize::new(0);
static DEPTH: AtomicUsize = AtomicUsize::new(0);
static STATE: Mutex<State> = Mutex::new(State { out: 0, shown: String::new(), last: None, reading: 0, children: Vec::new() });

struct State {
    /// The console.
    out: usize,
    /// What is on the last line now.
    shown: String,
    /// When something else last wrote.
    last: Option<Instant>,
    /// Reads from the console that are waiting.
    reading: usize,
    /// Programs that write to the console themselves.
    children: Vec<std::os::windows::io::OwnedHandle>,
}

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    fn write(&self, s: &str) {
        let w: Vec<u16> = s.encode_utf16().collect();
        let _ = sys::write_console_w(self.out as sys::HANDLE, &w);
    }

    /// Something else is about to use the terminal.
    fn clear(&mut self) {
        if !self.shown.is_empty() {
            self.shown.clear();
            self.write("\r\x1b[K");
        }
        self.last = Some(Instant::now());
    }

    fn show(&mut self, text: String) {
        self.children.retain(|c| !sys::has_ended(sys::raw(c)));
        if self.reading > 0 || !self.children.is_empty() || self.last.is_some_and(|t| t.elapsed() < QUIET) || text == self.shown {
            return;
        }
        // Not after a prompt or half a line.
        if self.shown.is_empty() && sys::cursor_column(self.out as sys::HANDLE) != Some(0) {
            return;
        }
        self.write(&format!("\r\x1b[2m{text}\x1b[0m\x1b[K"));
        self.shown = text;
    }
}

/// Whether a script is being followed: everything else here is only
/// called then.
#[inline]
pub fn active() -> bool {
    ACTIVE.load(Relaxed)
}

/// Before a write to the console; keep the result until it is done.
pub fn output() -> impl Drop {
    struct Held(#[allow(dead_code)] MutexGuard<'static, State>);
    impl Drop for Held {
        fn drop(&mut self) {}
    }
    let mut s = state();
    s.clear();
    Held(s)
}

/// Before a read from the console; keep the result until it is done.
pub fn input() -> impl Drop {
    struct Reading;
    impl Drop for Reading {
        fn drop(&mut self) {
            let mut s = state();
            s.reading -= 1;
            s.last = Some(Instant::now());
        }
    }
    let mut s = state();
    s.clear();
    s.reading += 1;
    Reading
}

/// A program with the console as its output has started.
pub fn child(c: &sys::Child) {
    if let Ok(h) = sys::dup(sys::raw(&c.handle)) {
        state().children.push(h);
    }
}

/// `sh` runs the command on `line`.
pub fn at(sh: &Shell, line: u32) {
    if sh.frames.len() == DEPTH.load(Relaxed) && source(sh) == SOURCE.load(Relaxed) {
        LINE.store(line, Relaxed);
    }
}

fn source(sh: &Shell) -> usize {
    Arc::as_ptr(&sh.cur_source) as *const u8 as usize
}

/// A script being followed, until this is dropped.
pub struct Following {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// The console's mode, if it has to be put back.
    mode: Option<u32>,
}

/// Scripts that make a build ready, and take a while.
fn followed(name: &str) -> bool {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).to_ascii_lowercase();
    base.starts_with("configure") || base == "config" || base.starts_with("autogen") || base.starts_with("bootstrap")
}

/// Follow the script that `sh` is about to run, if it is one to follow.
pub fn follow(sh: &Shell, name: &str, src: &str) -> Option<Following> {
    let off = |v: &str| sh.get(v).as_deref() == Some("0");
    let wanted = followed(name) || sh.get("QPSH_PROGRESS").as_deref() == Some("1");
    if !wanted || off("QPSH_PROGRESS") || sh.get("TERM").as_deref() == Some("dumb") || sh.get("MAKELEVEL").is_some_and(|l| l != "0") {
        return None;
    }
    let out = match sh.fds.get(2) {
        Some(crate::shell::io::Fd::Handle(h)) if h.console => h.raw(),
        _ => return None,
    };
    if ACTIVE.swap(true, Relaxed) {
        return None;
    }
    let old = sys::console_mode(out);
    let mode = old.filter(|m| m & sys::ENABLE_VIRTUAL_TERMINAL_PROCESSING == 0);
    if old.is_none() || mode.is_some_and(|m| !sys::set_console_mode(out, m | sys::ENABLE_VIRTUAL_TERMINAL_PROCESSING)) {
        ACTIVE.store(false, Relaxed);
        return None;
    }
    LINE.store(0, Relaxed);
    SOURCE.store(source(sh), Relaxed);
    DEPTH.store(sh.frames.len(), Relaxed);
    let started = Instant::now();
    *state() = State { out: out as usize, shown: String::new(), last: Some(started), reading: 0, children: Vec::new() };
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).to_string();
    let lines: Vec<String> = src.lines().map(str::to_string).collect();
    let taskbar = !off("QPSH_OSC");
    let stop = Arc::new((Mutex::new(false), Condvar::new()));
    let told = stop.clone();
    let thread = std::thread::spawn(move || {
        let mut percent = usize::MAX;
        let mut stop = told.0.lock().unwrap();
        while !*stop {
            stop = told.1.wait_timeout(stop, Duration::from_millis(200)).unwrap().0;
            let time = started.elapsed();
            if *stop || time < QUIET {
                continue;
            }
            let n = LINE.load(Relaxed) as usize;
            let mut s = state();
            let now = (n * 100 / lines.len().max(1)).min(99);
            if taskbar && now != percent {
                percent = now;
                s.write(&format!("\x1b]9;4;1;{now}\x07"));
            }
            let width = sys::console_width(s.out as sys::HANDLE).unwrap_or(80);
            s.show(line_for(&base, n, &lines, time, width));
        }
        let mut s = state();
        s.clear();
        if percent != usize::MAX {
            s.write("\x1b]9;4;0;0\x07");
        }
    });
    Some(Following { stop, thread: Some(thread), mode })
}

/// `configure: line 7120 of 8931, 14 s: check_lib psapi ...`
fn line_for(name: &str, n: usize, lines: &[String], time: Duration, width: usize) -> String {
    let code = lines.get(n.wrapping_sub(1)).map(|l| l.trim()).unwrap_or("");
    let text = format!("{name}: line {n} of {}, {} s: {code}", lines.len(), time.as_secs());
    qcore::term::plain(&text.replace('\t', " ")).chars().take(width.saturating_sub(1)).collect()
}

impl Drop for Following {
    fn drop(&mut self) {
        *self.stop.0.lock().unwrap() = true;
        self.stop.1.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        ACTIVE.store(false, Relaxed);
        let mut s = state();
        s.children.clear();
        if let Some(m) = self.mode {
            sys::set_console_mode(s.out as sys::HANDLE, m);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_scripts() {
        for s in ["./configure", "../src/configure", "C:/x/Configure", "configure.sh", "./config", "autogen.sh", "bootstrap"] {
            assert!(followed(s), "{s}");
        }
        for s in ["build.sh", "./config.status", "reconfigure", "x/deploy"] {
            assert!(!followed(s), "{s}");
        }
    }

    #[test]
    fn text() {
        let l: Vec<String> = ["#!/bin/sh", "  check_lib\tpsapi \x1b[31m", "x"].iter().map(|s| s.to_string()).collect();
        let t = |n, w| line_for("configure", n, &l, Duration::from_millis(2900), w);
        assert_eq!(t(1, 80), "configure: line 1 of 3, 2 s: #!/bin/sh");
        assert!(!t(2, 80).contains(['\x1b', '\t']));
        assert_eq!(t(1, 21), "configure: line 1 of");
        assert_eq!(t(0, 80), "configure: line 0 of 3, 2 s: ");
    }
}
