//! Bridges between the shell and in-process tools: the `qcore::Host` given
//! to applets, and the `qmake::MakeHost` that runs recipes.

use crate::shell::exec::{flush_pending_io, Ctl, Shell, R};
use crate::shell::io::{Fd, FdReader, FdTable, FdWriter};
use crate::shell::lookup::{self, AppletFn, Resolved};
use crate::sys;
use std::io::{self, Read, Write};
use std::os::windows::io::OwnedHandle;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const THREAD_STACK: usize = 32 << 20;

fn status_of(r: R, sh: &Shell) -> i32 {
    match r {
        Ok(s) => s,
        Err(Ctl::Exit(s)) | Err(Ctl::Error(s)) | Err(Ctl::CmdFail(s)) | Err(Ctl::Return(s)) => s,
        Err(Ctl::Interrupt) => 130,
        Err(_) => sh.status,
    }
}

/// Run a command string in `sh` the way `sh -c` would, then its EXIT trap.
fn run_cmd(sh: &mut Shell, cmd: &str) -> i32 {
    let r = sh.eval_string(cmd);
    let st = status_of(r, sh);
    sh.status = st;
    sh.run_exit_trap();
    st
}

/// Run `f`, a shell a tool starts, with its own view of signals: a Ctrl-C
/// that ended it (130) still waits for the shell that runs the tool.
fn apart(base: &Shell, f: impl FnOnce() -> i32) -> i32 {
    let (st, handled) = qcore::signals::nested(f);
    if st != 130 && !base.traps.contains_key("INT") {
        qcore::signals::accept(handled);
    }
    st
}

// ------------------------------------------------------------ applets

/// Run an applet with this shell's fds, cwd and environment.
pub fn run_applet(sh: &mut Shell, f: AppletFn, canon: &str, argv: &[String]) -> i32 {
    let mut st = with_ctx(sh, canon, argv, |a, ctx| f(a, ctx));
    // Tools say 130 for any signal that stopped them.
    if let (130, Some(n)) = (st, qcore::signals::pending_kill()) {
        st = 128 + n as i32;
    }
    if canon == "organic" {
        // An environment may have appeared or changed.
        crate::envimport::organic_refresh(sh);
    }
    st
}

/// Build a `qcore::Ctx` for `sh` and call `body` with it. Panics in the
/// tool are contained: the shell survives and the status is 70.
pub fn with_ctx(sh: &mut Shell, canon: &str, argv: &[String], body: impl FnOnce(&[String], &mut qcore::Ctx) -> i32) -> i32 {
    let env = sh.env_pairs();
    let mut stdin = FdReader::new(sh.fds.get(0));
    let (mut stdout, mut stderr, held) = FdWriter::for_tool(sh.fds.get(1), sh.fds.get(2));
    let stdout_tty = sh.fds.get(1).is_some_and(|f| f.is_console());
    let stdin_tty = sh.fds.get(0).is_some_and(|f| f.is_console());
    let mut args: Vec<String> = argv.to_vec();
    if let Some(a0) = args.first_mut() {
        *a0 = canon.to_string();
    }
    let host = AppletHost { base: sh, held };
    let mut ctx = qcore::Ctx {
        stdin: &mut stdin,
        stdout: &mut stdout,
        stderr: &mut stderr,
        cwd: &host.base.cwd,
        env: &env,
        stdout_tty,
        stdin_tty,
        host: &host,
    };
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&args, &mut ctx)));
    let _ = stdout.flush();
    match r {
        Ok(st) => st,
        Err(_) => {
            let _ = writeln!(stderr, "{canon}: internal error (please report)");
            70
        }
    }
}

/// Wait for a command with a time limit and send it `sig` when time is up,
/// then KILL if it has to be. A signal for the waiting tool itself goes on to
/// the command; then the error is its number. `apart`: Ctrl-C doesn't reach it by itself.
fn limited<T>(t: Duration, sig: u32, opts: &qcore::RunOpts, apart: bool, wait: impl Fn(Duration) -> Option<T>, send: impl Fn(u32)) -> Result<T, u32> {
    const SLICE: Duration = Duration::from_millis(20);
    let mut passed_on = None;
    let mut watch = |t: Option<Duration>| {
        let end = t.map(|t| Instant::now() + t);
        loop {
            let left = end.map_or(SLICE, |e| e.saturating_duration_since(Instant::now()));
            let slice = if qcore::signals::can_be_killed() || end.is_none() || apart { left.min(SLICE) } else { left };
            if let Some(r) = wait(slice) {
                return Some(r);
            }
            if end.is_some_and(|e| Instant::now() >= e) {
                return None;
            }
            let sent = qcore::signals::pending_kill().or_else(|| (apart && qcore::signals::interrupted()).then_some(2));
            if let (Some(n), None) = (sent, passed_on) {
                send(n);
                passed_on = Some(n);
            }
        }
    };
    let mut r = watch(Some(t));
    if r.is_none() {
        send(sig);
        opts.sent.set(sig);
        r = watch(opts.kill_after);
    }
    let r = r.or_else(|| {
        send(qcore::signals::KILL);
        opts.sent.set(qcore::signals::KILL);
        watch(None)
    });
    match (passed_on, r) {
        (Some(n), _) => Err(n),
        (None, Some(r)) => Ok(r),
        (None, None) => Err(opts.sent.get()),
    }
}

/// Host services for applets (awk's `system()`, `xargs`, `find -exec`...).
pub struct AppletHost<'a> {
    pub base: &'a Shell,
    /// The tool's output that the terminal doesn't show yet.
    held: Option<Arc<crate::shell::io::Held>>,
}

impl AppletHost<'_> {
    /// The shell an applet's `system()`, `popen()` or `run()` uses: like
    /// `sh -c`, a new shell that sees only the exported environment (no
    /// functions, unexported variables, options or traps), with `$0` set
    /// to `sh`, the same umask and file descriptors.
    fn sub(&self) -> Shell {
        if let Some(h) = &self.held {
            let _ = h.show();
        }
        self.base.sh_c_child()
    }
}

impl qcore::Host for AppletHost<'_> {
    fn builtin_of(&self) -> Option<String> {
        self.base.as_builtin.then(|| self.base.error_prefix())
    }

    fn locate(&self, name: &str) -> Option<PathBuf> {
        match crate::shell::lookup::resolve(&mut self.sub(), name) {
            crate::shell::lookup::Resolved::External(p) => Some(p),
            _ => None,
        }
    }

    fn system(&self, cmd: &str) -> i32 {
        let mut s = self.sub();
        let st = apart(self.base, || run_cmd(&mut s, cmd));
        drop(s);
        flush_pending_io();
        st
    }

    fn run(&self, argv: &[String], opts: &qcore::RunOpts) -> i32 {
        if argv.is_empty() {
            return 0;
        }
        let mut s = match &opts.env {
            Some(env) => {
                let mut s = Shell::from_env(env, &self.base.cwd, self.base.fds.clone());
                s.is_bash = self.base.is_bash;
                s
            }
            None => self.sub(),
        };
        let sig = if opts.signal == 0 { qcore::signals::TERM } else { opts.signal };
        if let Some(c) = &opts.cwd {
            let p = qcore::resolve(&s.cwd, &qcore::display_path(c));
            s.cwd = PathBuf::from(crate::shell::exec::normalize_cwd(&qcore::display_path(&p)));
            let _ = s.set_exported("PWD", qcore::display_path(&s.cwd));
        }
        if opts.stdin_null {
            s.fds.set(0, Some(Fd::Null));
        }
        // All that it starts ends with it when time is up.
        let group = opts.timeout.filter(|_| !opts.only_it).and_then(|_| Some(qcore::signals::Group::new(Box::new(sys::Programs::new()?))));
        let end = |n: u32| {
            if let Some(g) = &group {
                g.raise(n);
                // (Ctrl-Break has reached the program; those in the background ignore it.)
                if let (Some(p), false) = (g.programs.downcast_ref::<sys::Programs>(), matches!(n, 2 | 3)) {
                    p.end(n);
                }
            }
        };
        if let Some(t) = opts.timeout {
            if let Resolved::External(p) = s.resolve(&argv[0]) {
                if matches!(lookup::classify_file(&p), lookup::FileKind::Native) {
                    // SIGINT is Ctrl-Break, which goes to a process group.
                    s.starts_job = matches!(sig, 2 | 3);
                    let before = qcore::signals::view();
                    qcore::signals::set_view(before.clone().within(group.clone()));
                    let child = s.spawn_external(&p, argv);
                    qcore::signals::set_view(before);
                    let st = match child {
                        Ok(child) => {
                            let wait = |t: Duration| child.wait_timeout(t.as_millis().min(u32::MAX as u128 - 1) as u32);
                            let send = |n: u32| {
                                if n == qcore::signals::KILL { child.terminate(n) } else { child.signal(n) }
                                end(n);
                            };
                            let code = limited(t, sig, opts, child.group, wait, send);
                            code.map_or_else(|n| 128 + n as i32, |c| sys::map_exit_code(c).0)
                        }
                        Err(e) => {
                            let _ = writeln!(s.stderr(), "{}: {}", argv[0], qcore::strerror(&e));
                            if matches!(e.raw_os_error(), Some(2) | Some(3)) { 127 } else { 126 }
                        }
                    };
                    drop(s);
                    flush_pending_io();
                    return st;
                }
            }
        }
        if let Some(t) = opts.timeout {
            // A builtin, applet, function or script runs in this process:
            // run it on its own thread and cancel it when time is up (shell
            // loops and applets check the flag), as GNU timeout would kill it.
            let signal = Arc::new(qcore::signals::Signal::new());
            let (view, argv2) = (qcore::signals::view().limited(signal.clone()).within(group.clone()), argv.to_vec());
            let (tx, rx) = std::sync::mpsc::channel();
            let h = std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
                qcore::signals::set_view(view);
                let r = s.exec_argv(&argv2, &[], &[]);
                let st = status_of(r, &s);
                drop(s);
                flush_pending_io();
                let _ = tx.send(st);
            });
            let Ok(h) = h else { return 126 };
            let wait = |t: Duration| match rx.recv_timeout(t) {
                Ok(st) => Some(st),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                // The thread panicked.
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Some(70),
            };
            let st = limited(t, sig, opts, false, wait, |n| {
                signal.raise(n);
                end(n);
            });
            let _ = h.join();
            return st.unwrap_or_else(|n| 128 + n as i32);
        }
        let st = apart(self.base, || {
            let r = s.exec_argv(argv, &[], &[]);
            status_of(r, &s)
        });
        drop(s);
        flush_pending_io();
        st
    }

    fn popen_read(&self, cmd: &str) -> io::Result<Box<dyn qcore::ChildReader>> {
        let (r, w) = sys::pipe(65536)?;
        let mut s = self.sub();
        s.fds.set(1, Some(Fd::from_handle(w)));
        let cmd = cmd.to_string();
        let view = qcore::signals::view();
        let h = std::thread::Builder::new().stack_size(THREAD_STACK).spawn(move || {
            qcore::signals::set_view(view);
            let st = run_cmd(&mut s, &cmd);
            drop(s);
            flush_pending_io();
            st
        })?;
        Ok(Box::new(PipeReader { r: Some(r), h: Some(h) }))
    }

    fn popen_write(&self, cmd: &str) -> io::Result<Box<dyn qcore::ChildWriter>> {
        let (r, w) = sys::pipe(65536)?;
        let mut s = self.sub();
        s.fds.set(0, Some(Fd::from_handle(r)));
        let cmd = cmd.to_string();
        let view = qcore::signals::view();
        let h = std::thread::Builder::new().stack_size(THREAD_STACK).spawn(move || {
            qcore::signals::set_view(view);
            let st = run_cmd(&mut s, &cmd);
            drop(s);
            flush_pending_io();
            st
        })?;
        Ok(Box::new(PipeWriter { w: Some(w), h: Some(h) }))
    }

    fn is_tty(&self, fd: usize) -> bool {
        self.base.fds.get(fd).is_some_and(|f| f.is_console())
    }

    fn is_pipe(&self, fd: usize) -> bool {
        match self.base.fds.get(fd) {
            // What another command wrote, `<<< text`; into $(...).
            Some(Fd::Data(_) | Fd::Buffer(_)) => true,
            Some(Fd::Handle(h)) => !h.console && sys::is_pipe(h.raw()),
            _ => false,
        }
    }

    fn term_width(&self) -> Option<usize> {
        match self.base.fds.get(1) {
            Some(Fd::Handle(h)) if h.console => sys::console_width(h.raw()),
            _ => None,
        }
    }
}

struct PipeReader {
    r: Option<OwnedHandle>,
    h: Option<std::thread::JoinHandle<i32>>,
}

impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match &self.r {
            Some(r) => match sys::read(sys::raw(r), buf) {
                Ok(n) => Ok(n),
                Err(e) if qcore::is_broken_pipe(&e) => Ok(0),
                Err(e) => Err(e),
            },
            None => Ok(0),
        }
    }
}

impl qcore::ChildReader for PipeReader {
    fn wait(mut self: Box<Self>) -> i32 {
        self.r = None;
        self.h.take().map(|h| h.join().unwrap_or(70)).unwrap_or(0)
    }
}

impl Drop for PipeReader {
    fn drop(&mut self) {
        self.r = None;
        if let Some(h) = self.h.take() {
            let _ = h.join();
        }
    }
}

struct PipeWriter {
    w: Option<OwnedHandle>,
    h: Option<std::thread::JoinHandle<i32>>,
}

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &self.w {
            Some(w) => sys::write(sys::raw(w), buf),
            None => Err(io::Error::from(io::ErrorKind::BrokenPipe)),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl qcore::ChildWriter for PipeWriter {
    fn wait(mut self: Box<Self>) -> i32 {
        self.w = None;
        self.h.take().map(|h| h.join().unwrap_or(70)).unwrap_or(0)
    }
}

impl Drop for PipeWriter {
    fn drop(&mut self) {
        self.w = None;
        if let Some(h) = self.h.take() {
            let _ = h.join();
        }
    }
}

// ------------------------------------------------------------ make

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ShellKind {
    Posix { bash: bool },
    Cmd,
    Pwsh,
    Other,
}

fn shell_kind(shell: &str) -> ShellKind {
    let s = shell.trim();
    // "/usr/bin/env bash" and friends.
    let s = s.strip_prefix("/usr/bin/env ").or_else(|| s.strip_prefix("/bin/env ")).unwrap_or(s).trim();
    if s.is_empty() {
        return ShellKind::Posix { bash: false };
    }
    let base = s.rsplit(['/', '\\']).next().unwrap_or(s).to_ascii_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    match base {
        "sh" | "dash" | "ash" | "ksh" | "mksh" | "posh" | "qpsh" | "busybox" => ShellKind::Posix { bash: false },
        "bash" | "zsh" => ShellKind::Posix { bash: true },
        "cmd" => ShellKind::Cmd,
        "pwsh" | "powershell" => ShellKind::Pwsh,
        _ => ShellKind::Other,
    }
}

/// Apply `.SHELLFLAGS` like `-ec`, `-o pipefail -c`, `-eu -o pipefail -c`.
pub(crate) fn apply_shellflags(sh: &mut Shell, flags: &str) {
    let mut it = flags.split_whitespace();
    while let Some(f) = it.next() {
        if f == "-o" || f == "+o" {
            if let Some(name) = it.next() {
                crate::shell::builtins::set_opt(sh, name, f == "-o");
            }
            continue;
        }
        if let Some(rest) = f.strip_prefix('-').or_else(|| f.strip_prefix('+')) {
            let on = f.starts_with('-');
            for c in rest.chars() {
                if c != 'c' {
                    crate::shell::builtins::set_opt(sh, c.encode_utf8(&mut [0u8; 4]), on);
                }
            }
        }
    }
}

pub struct QMakeHost {
    fds: FdTable,
    log: std::sync::OnceLock<Arc<MakeLog>>,
    /// Worker processes for QMAKE_ISOLATE=1.
    workers: crate::makeworker::PoolUse,
}

/// The file of `make --log`.
struct MakeLog {
    file: Mutex<std::fs::File>,
    path: std::path::PathBuf,
    /// Everything; else only the commands that don't show.
    all: bool,
    notes: std::sync::OnceLock<Arc<Notes>>,
}

/// What `make --log=FILE.html` remembers of the recipes, of makes inside this one too.
struct Notes {
    log: std::path::PathBuf,
    start: std::time::Instant,
    ran: Mutex<Vec<qmake::Ran>>,
}

/// Those of the makes that run now: one that a recipe starts finds its log here.
static NOTES: Mutex<Vec<std::sync::Weak<Notes>>> = Mutex::new(Vec::new());

fn open_notes() -> std::sync::MutexGuard<'static, Vec<std::sync::Weak<Notes>>> {
    let mut all = NOTES.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|n| n.strong_count() > 0);
    all
}

impl MakeLog {
    fn write(&self, data: &[u8]) {
        let _ = self.file.lock().unwrap_or_else(|e| e.into_inner()).write_all(&without_colors(data));
    }
}

/// Text without the sequences that colour it (`ESC [ 1 m`) or set a title.
fn without_colors(data: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if !data.contains(&0x1b) {
        return data.into();
    }
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i] != 0x1b {
            out.push(data[i]);
            i += 1;
            continue;
        }
        let rest = &data[i + 1..];
        i += 1 + match rest.first() {
            Some(b'[') => rest.iter().skip(1).position(|c| (0x40..0x7f).contains(c)).map_or(rest.len(), |n| n + 2),
            Some(b']') => rest.iter().position(|&c| c == 7 || c == 0x1b).map_or(rest.len(), |n| n + if rest[n] == 7 { 1 } else { 2 }),
            Some(_) => 1,
            None => 0,
        };
    }
    out.into()
}

/// A recipe's output on its way to where it goes and to the log: what it
/// writes to comes here, and a thread passes it on.
struct Tee(Vec<(std::thread::JoinHandle<()>, Arc<std::sync::atomic::AtomicU64>)>);

impl Tee {
    fn start(fds: &mut FdTable, log: &Arc<MakeLog>) -> Tee {
        let (out, err) = (fds.get(1).cloned(), fds.get(2).cloned());
        let one = matches!((&out, &err), (Some(a), Some(b)) if a.same(b));
        let mut threads = Vec::new();
        for (n, to) in [(1, out), (2, err)] {
            if n == 2 && one {
                let first = fds.get(1).cloned();
                fds.set(2, first);
                break;
            }
            let (Some(to), Ok((r, w))) = (to, sys::pipe(1 << 16)) else { continue };
            fds.set(n, Some(Fd::from_handle(w)));
            let (log, seen) = (log.clone(), Arc::new(std::sync::atomic::AtomicU64::new(0)));
            let count = seen.clone();
            let h = std::thread::spawn(move || {
                let mut r = std::fs::File::from(r);
                let mut buf = vec![0; 1 << 16];
                while let Ok(n @ 1..) = std::io::Read::read(&mut r, &mut buf) {
                    let _ = FdWriter::new(Some(&to)).write_all(&buf[..n]);
                    log.write(&buf[..n]);
                    count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            });
            threads.push((h, seen));
        }
        Tee(threads)
    }

    /// Wait for the rest of it. What a recipe left running in the background may
    /// still have the other end: that isn't waited for.
    fn finish(self) {
        for (h, seen) in self.0 {
            let end = std::os::windows::io::AsHandle::as_handle(&h).try_clone_to_owned().ok();
            let (mut last, mut quiet) = (0, 0);
            while !h.is_finished() && quiet < 50 {
                sys::wait_end(end.as_slice(), 5, false);
                let now = seen.load(std::sync::atomic::Ordering::Relaxed);
                quiet = if now == last { quiet + 1 } else { 0 };
                last = now;
            }
        }
    }
}

impl QMakeHost {
    fn run_in(&self, script: &str, cwd: &Path, env: &[(String, String)], shell: &str, shellflags: &str, fds: FdTable) -> i32 {
        let kind = shell_kind(shell);
        let mut sh = Shell::from_env(env, cwd, fds);
        // QMAKE_ISOLATE=1: each recipe in a worker process, so a crash
        // (anything qpsh can't contain in-process) ends only that recipe.
        let isolate = env.iter().rev().find(|(k, _)| k == "QMAKE_ISOLATE").is_some_and(|(_, v)| v == "1");
        let st = match kind {
            ShellKind::Posix { bash } if isolate => self.workers.pool().run(&mut sh, script, env, bash, shellflags),
            ShellKind::Posix { bash } => {
                if bash {
                    sh.is_bash = true;
                    sh.set_shell_vars();
                }
                sh.arg0 = "sh".into();
                apply_shellflags(&mut sh, shellflags);
                sh.run_script(script)
            }
            ShellKind::Cmd => {
                let comspec = sh.get("ComSpec").or_else(|| sh.get("COMSPEC")).unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".into());
                let mut line = String::new();
                sys::quote_arg(&mut line, &comspec, false);
                line.push_str(" /d /s /c \"");
                line.push_str(script);
                line.push('"');
                match sh.spawn_raw(Path::new(&comspec), &line) {
                    Ok(c) => sh.wait_child(&c, "cmd"),
                    Err(e) => {
                        sh.error(format!("cmd: {}", qcore::strerror(&e)));
                        127
                    }
                }
            }
            ShellKind::Pwsh | ShellKind::Other => {
                let mut argv: Vec<String> = vec![shell.trim().to_string()];
                if kind == ShellKind::Pwsh {
                    argv.push("-NoProfile".into());
                    argv.push("-NonInteractive".into());
                }
                argv.extend(shellflags.split_whitespace().map(|s| s.to_string()));
                if kind == ShellKind::Pwsh && !shellflags.split_whitespace().any(|f| f.eq_ignore_ascii_case("-command") || f.eq_ignore_ascii_case("-c")) {
                    argv.push("-Command".into());
                }
                argv.push(script.to_string());
                let r = sh.exec_argv(&argv, &[], &[]);
                status_of(r, &sh)
            }
        };
        drop(sh);
        flush_pending_io();
        st
    }
}

impl qmake::MakeHost for QMakeHost {
    fn is_admin(&self) -> bool {
        crate::doas::is_elevated()
    }

    fn start_log(&self, file: &Path, all: bool) -> std::io::Result<()> {
        if all {
            std::fs::File::create(file)?;
        }
        // (Opened for appending: makes inside this one write to it too.)
        let f = std::fs::OpenOptions::new().append(true).create(true).open(file)?;
        let notes = std::sync::OnceLock::new();
        if !all {
            if let Some(n) = open_notes().iter().filter_map(|n| n.upgrade()).find(|n| organic::prefix::same_path(&n.log, file)) {
                let _ = notes.set(n);
            }
        }
        let _ = self.log.set(Arc::new(MakeLog { file: Mutex::new(f), path: file.to_path_buf(), all, notes }));
        Ok(())
    }

    fn start_notes(&self) {
        let Some(l) = self.log.get() else { return };
        let n = Arc::new(Notes { log: l.path.clone(), start: std::time::Instant::now(), ran: Mutex::new(Vec::new()) });
        open_notes().push(Arc::downgrade(&n));
        let _ = l.notes.set(n);
    }

    fn noting(&self) -> Option<(u64, f64)> {
        let l = self.log.get()?;
        let n = l.notes.get()?;
        let size = l.file.lock().unwrap_or_else(|e| e.into_inner()).metadata().map_or(0, |m| m.len());
        Some((size, n.start.elapsed().as_secs_f64()))
    }

    fn note(&self, ran: qmake::Ran) {
        if let Some(n) = self.log.get().and_then(|l| l.notes.get()) {
            n.ran.lock().unwrap_or_else(|e| e.into_inner()).push(ran);
        }
    }

    fn notes(&self) -> Vec<qmake::Ran> {
        self.log.get().and_then(|l| l.notes.get()).map(|n| std::mem::take(&mut *n.ran.lock().unwrap_or_else(|e| e.into_inner()))).unwrap_or_default()
    }

    fn log(&self, data: &[u8]) {
        if let Some(l) = self.log.get() {
            l.write(data);
        }
    }

    fn run(&self, req: qmake::RunRequest<'_>) -> i32 {
        // (A make in the recipe has to know of the log.)
        let with_log = self.log.get().map(|l| req.env.iter().cloned().chain([("QMAKE_LOG".to_string(), qcore::display_path(&l.path))]).collect::<Vec<_>>());
        let req = match &with_log {
            Some(env) => qmake::RunRequest { env, ..req },
            None => req,
        };
        match req.capture {
            Some(cap) => {
                let buf = Arc::new(Mutex::new(Vec::new()));
                let mut fds = self.fds.clone();
                fds.set(1, Some(Fd::Buffer(buf.clone())));
                fds.set(2, Some(Fd::Buffer(buf.clone())));
                let st = self.run_in(req.script, req.cwd, req.env, req.shell, req.shellflags, fds);
                cap.extend_from_slice(&buf.lock().unwrap());
                st
            }
            None => {
                let mut fds = self.fds.clone();
                let tee = self.log.get().filter(|l| l.all).map(|l| Tee::start(&mut fds, l));
                if let Some(first) = req.first.filter(|f| !f.lock().unwrap().is_empty()) {
                    fds.announce(first);
                }
                let st = self.run_in(req.script, req.cwd, req.env, req.shell, req.shellflags, fds);
                if let Some(t) = tee {
                    t.finish();
                }
                st
            }
        }
    }

    fn capture(&self, cmd: &str, cwd: &Path, env: &[(String, String)], shell: &str, shellflags: &str) -> (Vec<u8>, i32) {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let mut fds = self.fds.clone();
        fds.set(1, Some(Fd::Buffer(buf.clone())));
        let st = self.run_in(cmd, cwd, env, shell, shellflags, fds);
        let mut out = std::mem::take(&mut *buf.lock().unwrap());
        if out.contains(&b'\r') {
            out.retain(|&b| b != b'\r');
        }
        (out, st)
    }

    fn write_out(&self, data: &[u8]) {
        let _ = FdWriter::new(self.fds.get(1)).write_all(data);
        if let Some(l) = self.log.get().filter(|l| l.all) {
            l.write(data);
        }
    }

    fn write_err(&self, data: &[u8]) {
        let _ = FdWriter::new(self.fds.get(2)).write_all(data);
        if let Some(l) = self.log.get().filter(|l| l.all) {
            l.write(data);
        }
    }
}

/// Default tool variables, picked from what is actually installed.
fn make_config(sh: &Shell) -> qmake::MakeConfig {
    let has = |n: &str| lookup::find_in_path(sh, n).is_some();
    let pick = |cands: &[&str], dflt: &str| -> String {
        for c in cands {
            if has(c) {
                return c.to_string();
            }
        }
        dflt.to_string()
    };
    let mut v: Vec<(String, String)> = Vec::new();
    v.push(("CC".into(), pick(&["cc", "clang", "gcc", "icx"], "cc")));
    v.push(("CXX".into(), pick(&["c++", "clang++", "g++", "icpx"], "c++")));
    v.push(("AR".into(), pick(&["ar", "llvm-ar"], "ar")));
    v.push(("FC".into(), pick(&["gfortran", "ifx", "flang"], "f77")));
    v.push(("F77".into(), pick(&["gfortran", "ifx", "flang"], "f77")));
    v.push(("RANLIB".into(), pick(&["ranlib", "llvm-ranlib"], "ranlib")));
    v.push(("LD".into(), pick(&["ld", "ld.lld", "lld-link"], "ld")));
    v.push(("RC".into(), pick(&["windres", "llvm-rc", "rc"], "windres")));
    qmake::MakeConfig { default_vars: v }
}

/// `make` builtin: GNU make, in-process, with recipes run by qpsh.
pub fn run_make(sh: &mut Shell, argv: &[String]) -> i32 {
    // make CC=gcc: gcc's libraries, as for CC=gcc make.
    let given = |a: &String| ["CC=", "CXX="].iter().any(|p| a.starts_with(p)) && sh.get(a.split('=').next().unwrap_or("")).as_deref() != a.split_once('=').map(|(_, v)| v);
    let compilers: Vec<(String, String)> = argv.iter().filter(|a| given(a)).filter_map(|a| a.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect();
    if compilers.is_empty() {
        return run_make_in(sh, argv);
    }
    let mut child = sh.clone();
    for (k, v) in compilers {
        let _ = child.set_exported(&k, v);
    }
    child.refresh_libraries();
    run_make_in(&mut child, argv)
}

fn run_make_in(sh: &mut Shell, argv: &[String]) -> i32 {
    let host: Arc<dyn qmake::MakeHost> = Arc::new(QMakeHost { fds: sh.fds.clone(), log: Default::default(), workers: crate::makeworker::PoolUse::new() });
    let cfg = make_config(sh);
    with_ctx(sh, "make", argv, |a, ctx| qmake::main(a, ctx, host.clone(), &cfg))
}
