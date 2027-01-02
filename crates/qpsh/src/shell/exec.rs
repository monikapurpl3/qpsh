//! The interpreter: shell state and command execution.
//!
//! There is no fork. Subshells are clones of the interpreter state (cheap:
//! variables and functions are copy-on-write `Arc`s). Pipeline stages run on
//! threads connected by OS pipes; external programs are created directly
//! with `CreateProcessW`. The working directory and environment are virtual
//! per shell instance, so any number of interpreters run concurrently.

use super::arith::Index;
use super::ast::*;
use super::io::*;
use super::lookup::{self, Resolved};
use super::parser::{is_name, Parser};
use super::vars::*;
use crate::sys;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

/// Non-local control flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ctl {
    Break(u32),
    Continue(u32),
    Return(i32),
    Exit(i32),
    /// Fatal error in a non-interactive shell (expansion error, etc.).
    Error(i32),
    /// The rest of this top-level command is abandoned with the status;
    /// the shell goes on with the next one (failglob, as bash).
    CmdFail(i32),
    Interrupt,
}

pub type R = Result<i32, Ctl>;

#[derive(Clone, Debug)]
pub struct Opts {
    pub errexit: bool,
    pub nounset: bool,
    pub xtrace: bool,
    pub verbose: bool,
    pub noglob: bool,
    pub noclobber: bool,
    pub allexport: bool,
    pub noexec: bool,
    pub pipefail: bool,
    pub monitor: bool,
    pub ignoreeof: bool,
    pub extdebug: bool,
    pub localvar_inherit: bool,
    pub posix: bool,
    /// How the shell was started, for $-: 'c' (-c) or 's' (stdin).
    pub invoked: Option<char>,
    pub emacs: bool,
    pub vi: bool,
    /// `set -b`, `-k`, `-p`, `-P`, `-t`.
    pub notify: bool,
    pub keyword: bool,
    pub privileged: bool,
    pub physical: bool,
    pub onecmd: bool,
    /// `set -r`: no other directory, PATH, files to write to, or commands with a path. (As in
    /// bash this is no wall: a script that is started has no restrictions.)
    pub restricted: bool,
    /// Started like that.
    pub rbash: bool,
    /// `export SHELLOPTS`: shells started from this one begin with the same options.
    pub exported: bool,
    pub hashall: bool,
    pub histexpand: bool,
    /// Commands are noted for `history`.
    pub history: bool,
    /// set -E: the ERR trap reaches functions and subshells.
    pub errtrace: bool,
    /// set -T: the RETURN (and DEBUG) trap reaches functions.
    pub functrace: bool,
    // shopt
    pub nullglob: bool,
    pub failglob: bool,
    pub dotglob: bool,
    pub nocaseglob: bool,
    pub globstar: bool,
    pub nocasematch: bool,
    pub expand_aliases: bool,
    pub lastpipe: bool,
    pub extglob: bool,
    pub xpg_echo: bool,
}

impl Default for Opts {
    fn default() -> Opts {
        Opts {
            errexit: false,
            nounset: false,
            xtrace: false,
            verbose: false,
            noglob: false,
            noclobber: false,
            allexport: false,
            noexec: false,
            pipefail: false,
            monitor: false,
            ignoreeof: false,
            extdebug: false,
            localvar_inherit: false,
            posix: false,
            invoked: None,
            emacs: false,
            vi: false,
            notify: false,
            keyword: false,
            privileged: false,
            physical: false,
            onecmd: false,
            restricted: false,
            rbash: false,
            exported: false,
            hashall: true,
            histexpand: false,
            history: false,
            errtrace: false,
            functrace: false,
            nullglob: false,
            failglob: false,
            dotglob: false,
            nocaseglob: false,
            globstar: false,
            nocasematch: false,
            expand_aliases: false,
            lastpipe: false,
            extglob: false,
            xpg_echo: false,
        }
    }
}

// ------------------------------------------------------------------ globals

pub enum JobKind {
    Proc(Arc<sys::Child>),
    /// In-process job and what `kill` sends to it.
    Thread(Option<std::thread::JoinHandle<i32>>, Arc<qcore::signals::Signal>),
}

/// A running `coproc`: its variable, its job, and this shell's fds for it.
#[derive(Clone)]
pub struct Coproc {
    name: String,
    pid: u32,
    fds: [usize; 2],
}

/// $RANDOM after `RANDOM=seed`: bash's numbers for that seed, which are those of
/// the "minimal standard" generator by Park and Miller, folded to 15 bits. The seed
/// and the number that came last; nothing before one was given.
#[derive(Default)]
pub struct Random(AtomicU64);

impl Clone for Random {
    fn clone(&self) -> Random {
        Random(AtomicU64::new(self.0.load(Ordering::Relaxed)))
    }
}

impl Random {
    const ON: u64 = 1 << 63;
    fn seed(n: u32) -> Random {
        Random(AtomicU64::new(Self::ON | u64::from(n)))
    }
    fn seeded(&self) -> bool {
        self.0.load(Ordering::Relaxed) & Self::ON != 0
    }
    fn next(&self) -> u32 {
        let v = self.0.load(Ordering::Relaxed);
        let (mut seed, last) = (v as u32, (v >> 32) as u32 & 0x7fff);
        loop {
            let s = i64::from(if seed == 0 { 123_459_876 } else { seed as i32 });
            let t = 16807 * (s % 127_773) - 2836 * (s / 127_773);
            seed = if t < 0 { t + 0x7fff_ffff } else { t } as u32;
            let n = (seed >> 16 ^ seed & 0xffff) & 0x7fff;
            if n != last {
                self.0.store(Self::ON | u64::from(n) << 32 | u64::from(seed), Ordering::Relaxed);
                return n;
            }
        }
    }
}

/// `f() { local -n v=$1; }; f v`: the reference has the name of what it
/// means, the caller's v. That is kept under a name of its own while f runs.
pub const HIDDEN: &str = "\u{1}ref";

pub fn hidden_name(depth: usize, name: &str) -> String {
    format!("{HIDDEN}{depth}_{name}")
}

/// What a reference holds, as the script knows it.
pub fn shown_ref(held: &str) -> &str {
    held.strip_prefix(HIDDEN).and_then(|h| h.split_once('_')).map_or(held, |(_, n)| n)
}

/// Where a reference leads: see [`Shell::follow`].
pub enum Ref {
    /// To a variable or `arr[i]`, which needn't exist.
    To(String),
    /// Nowhere yet: this one, the last in the chain, has no name.
    Empty(String),
    Circle,
}

/// Can a reference have this name?
pub fn valid_ref(to: &str) -> bool {
    match to.split_once('[') {
        Some((name, sub)) => is_name(name) && sub.len() > 1 && sub.ends_with(']'),
        None => is_name(to),
    }
}

/// In the owner of a [`Job`]: it is a process substitution of that shell.
pub const PROCSUB: u64 = 1 << 63;

pub struct Job {
    pub id: usize,
    pub pid: u32,
    /// The shell that started it: wait, jobs and %N see only their own
    /// shell's jobs (each subshell has its job table in bash).
    pub owner: u64,
    pub cmd: String,
    pub kind: JobKind,
    pub status: Option<i32>,
    pub reported: bool,
    /// Started with job control (`set -m`, or at the prompt): `fg` takes no other.
    pub controlled: bool,
}

impl Job {
    /// `kill -N`.
    pub fn signal(&self, n: u32) {
        if signal_ignored(n) && matches!(self.kind, JobKind::Proc(_)) {
            return;
        }
        match &self.kind {
            JobKind::Proc(c) => c.signal(n),
            JobKind::Thread(_, s) => s.raise(n),
        }
    }

    /// Poll for completion without blocking.
    pub fn poll(&mut self) -> Option<i32> {
        if let Some(s) = self.status {
            return Some(s);
        }
        match &mut self.kind {
            JobKind::Proc(c) => {
                if let Some(code) = c.exit_code() {
                    self.status = Some(sys::map_exit_code(code).0);
                }
            }
            JobKind::Thread(h, _) => {
                if h.as_ref().is_some_and(|h| h.is_finished()) {
                    let st = h.take().unwrap().join().unwrap_or(70);
                    self.status = Some(st);
                }
            }
        }
        self.status
    }

    /// Something to wait on until it ends ([`sys::wait_end`]).
    pub fn ends(&self) -> Option<std::os::windows::io::OwnedHandle> {
        use std::os::windows::io::AsHandle;
        match &self.kind {
            _ if self.status.is_some() => None,
            JobKind::Proc(c) => c.handle.as_handle().try_clone_to_owned().ok(),
            JobKind::Thread(h, _) => h.as_ref()?.as_handle().try_clone_to_owned().ok(),
        }
    }
}

/// The script is over: `kill -0 $$` says so.
pub static OVER: AtomicBool = AtomicBool::new(false);

/// Let background subshells finish, which in bash outlive the shell: they
/// are threads of this process and would end with it. Ctrl-C leaves.
pub fn wait_background() {
    OVER.store(true, Ordering::SeqCst);
    let running = || global().jobs.lock().unwrap().iter_mut().filter(|j| matches!(j.kind, JobKind::Thread(..))).find_map(|j| j.poll().is_none().then(|| j.ends()));
    let mut ended = false;
    while let Some(end) = running().filter(|_| !qcore::interrupted()) {
        ended = sys::wait_end(end.as_slice(), 2, ended);
    }
}

/// A script file's text. Windows editors may save UTF-8 with a byte order
/// mark, which would otherwise be part of the first command, and Windows
/// PowerShell 5's `>` writes UTF-16: both are read as the text they are.
pub fn decode_script(b: Vec<u8>) -> String {
    let utf16 = |b: &[u8], le: bool| {
        let units: Vec<u16> = b.chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        String::from_utf16_lossy(&units)
    };
    match b.as_slice() {
        [0xEF, 0xBB, 0xBF, rest @ ..] => qcore::bytes::text(rest.to_vec()),
        [0xFF, 0xFE, rest @ ..] => utf16(rest, true),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, false),
        _ => qcore::bytes::text(b),
    }
}

/// Signals for the shell that owns `$$` (a script or `qpsh -c`), sent by
/// `kill $$` from one of its subshells, which run in the same process.
#[derive(Default)]
pub struct TopSignal {
    /// The signal number waiting to be handled, 0 for none.
    pub pending: std::sync::atomic::AtomicU32,
    /// Set to stop the foreground command of that shell; there once it has
    /// started background jobs.
    pub wake: Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>,
    /// Signals that shell has a trap for (bit N).
    pub trapped: std::sync::atomic::AtomicU32,
    /// Signals it ignores: these don't stop its command either.
    pub ignored: std::sync::atomic::AtomicU32,
    /// `$$`, 0 until something asks for it. A script, `sh -c` or a recipe of
    /// make that runs inside this process has a number of its own, as in
    /// bash: files named with it must not meet.
    pid: std::sync::atomic::AtomicU32,
}

/// A process number that no other shell has, in this process or another
/// qpsh. Windows' own are multiples of 4; this is odd. Windows soon gives a
/// process the number of one that ended, and scripts name files after `$$`:
/// so each process counts from another place among 2^29 numbers.
fn made_up_pid() -> u32 {
    static NEXT: std::sync::LazyLock<AtomicU64> = std::sync::LazyLock::new(|| {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64 / 100);
        AtomicU64::new((t ^ u64::from(global().pid) << 32).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32)
    });
    0x4000_0000 | (NEXT.fetch_add(1, Ordering::Relaxed) as u32 & 0x1fff_ffff) << 1 | 1
}

/// The shells whose `$$` was asked for, for kill.
static SHELLS: Mutex<std::collections::BTreeMap<u32, std::sync::Weak<TopSignal>>> = Mutex::new(std::collections::BTreeMap::new());

/// The shell in this process whose `$$` is `pid`.
pub fn shell_by_pid(pid: u32) -> Option<Arc<TopSignal>> {
    SHELLS.lock().unwrap_or_else(|e| e.into_inner()).get(&pid)?.upgrade()
}

impl TopSignal {
    /// `$$` of its shell.
    pub fn pid(self: &Arc<Self>) -> u32 {
        match self.pid.load(Ordering::Relaxed) {
            0 => self.take_pid(made_up_pid()),
            p => p,
        }
    }

    /// `$$` is `pid`, unless it is another already.
    fn take_pid(self: &Arc<Self>, pid: u32) -> u32 {
        if let Err(p) = self.pid.compare_exchange(0, pid, Ordering::Relaxed, Ordering::Relaxed) {
            return p;
        }
        let mut all = SHELLS.lock().unwrap_or_else(|e| e.into_inner());
        if all.len() >= 64 {
            all.retain(|_, s| s.strong_count() > 0);
        }
        all.insert(pid, Arc::downgrade(self));
        pid
    }

    /// From now on a signal stops what this thread's shell waits for.
    fn listen(&self) {
        let mut slot = self.wake.lock().unwrap();
        if slot.is_none() {
            let w = Arc::new(std::sync::atomic::AtomicBool::new(false));
            qcore::signals::add_wake(w.clone());
            *slot = Some(w);
        }
    }

    pub fn send(&self, n: u32) {
        self.pending.store(n, Ordering::SeqCst);
        // A trap runs once the current command is done (USR1 to say
        // something, say); what ends the shell, or is meant to, stops it.
        let has = |set: &std::sync::atomic::AtomicU32| n < 32 && set.load(Ordering::SeqCst) & 1 << n != 0;
        if has(&self.ignored) && n != 9 {
            return;
        }
        let trapped = has(&self.trapped);
        if !trapped || matches!(n, 1 | 2 | 3 | 9 | 15) {
            if let Some(w) = self.wake.lock().unwrap().as_ref() {
                qcore::signals::wake(w);
            }
        }
    }
}

/// Run an in-process child shell (a script, `bash -c`) on this thread, with
/// its own view of signals. A Ctrl-C that ended it (status 130) still waits
/// for `parent`; one it handled doesn't, unless `parent` has an INT trap.
pub fn run_child_shell(parent: &Shell, child: &mut Shell, f: impl FnOnce(&mut Shell) -> i32) -> i32 {
    let (st, handled) = qcore::signals::nested(|| {
        if qcore::signals::can_be_killed() {
            child.top_sig.listen();
            if qcore::signals::ignoring_int() {
                child.top_sig.ignored.store(1 << qcore::signals::INT, Ordering::SeqCst);
            }
        }
        f(child)
    });
    if st != 130 && !parent.traps.contains_key("INT") {
        qcore::signals::accept(handled);
    }
    st
}

/// The signals from 1 on, with Linux' numbers.
const SIGNALS: [&str; 31] = [
    "HUP", "INT", "QUIT", "ILL", "TRAP", "ABRT", "BUS", "FPE", "KILL", "USR1", "SEGV", "USR2", "PIPE", "ALRM", "TERM", "STKFLT", "CHLD", "CONT", "STOP", "TSTP", "TTIN", "TTOU", "URG", "XCPU", "XFSZ", "VTALRM", "PROF", "WINCH",
    "IO", "PWR", "SYS",
];

/// A signal's number: 0 for EXIT and what isn't a signal (ERR, DEBUG), 15
/// for unknown names.
pub fn signal_number(name: &str) -> u32 {
    match name {
        "EXIT" | "ERR" | "DEBUG" | "RETURN" => 0,
        _ => (1..=64).find(|&n| signal_text(n).is_some_and(|t| t == name)).unwrap_or(15),
    }
}

/// Signal N's name without SIG, the real-time ones (RTMIN+3) included.
pub fn signal_text(n: u32) -> Option<std::borrow::Cow<'static, str>> {
    Some(match n {
        1..=31 => SIGNALS[n as usize - 1].into(),
        34 => "RTMIN".into(),
        35..=49 => format!("RTMIN+{}", n - 34).into(),
        50..=63 => format!("RTMAX-{}", 64 - n).into(),
        64 => "RTMAX".into(),
        _ => return None,
    })
}

pub fn signal_name(n: u32) -> &'static str {
    n.checked_sub(1).and_then(|i| SIGNALS.get(i as usize)).copied().unwrap_or("TERM")
}

/// What a signal without a trap does nothing to a shell for: the default of
/// some on Unix, and stopping, which Windows has no counterpart for.
pub fn signal_ignored(n: u32) -> bool {
    (17..=23).contains(&n) || n == 28
}

/// Has any code read so far $BASH_COMMAND? (Keeping it costs a little for
/// each command.)
fn command_asked() -> bool {
    super::parser::COMMAND_ASKED.load(Ordering::Relaxed)
}

/// A fresh identity for a shell or subshell (see Job::owner).
pub fn next_shell_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A function call or `source` on the call stack.
#[derive(Clone, Debug)]
pub struct Frame {
    pub name: String,
    pub src: Arc<str>,
    pub line: u32,
    pub func: bool,
    /// Its arguments, for BASH_ARGV, which is there with `shopt -s extdebug`.
    pub args: Vec<String>,
}

/// `select`'s list in columns, as bash lays it out (with tabs).
fn select_menu(items: &[String], width: usize) -> String {
    let digits = |n: usize| n.to_string().len();
    let (n, all) = (items.len(), digits(items.len()));
    let widest = items.iter().map(|i| qcore::width::str_width(i)).max().unwrap_or(0) + all + 4;
    let cols = (width / widest).max(1);
    let mut rows = n.div_ceil(cols);
    if rows == 1 {
        rows = n;
    }
    let first = digits(rows);
    let mut out = String::new();
    for row in 0..rows {
        let (mut i, mut pos) = (row, 0);
        loop {
            let num = if pos == 0 { first } else { all };
            out.push_str(&format!("{:>num$}) {}", i + 1, items[i]));
            let mut from = pos + num + 2 + qcore::width::str_width(&items[i]);
            i += rows;
            if i >= n {
                break;
            }
            pos += widest;
            while from < pos {
                if pos / 8 > from / 8 {
                    out.push('\t');
                    from += 8 - from % 8;
                } else {
                    out.push(' ');
                    from += 1;
                }
            }
        }
        out.push('\n');
    }
    out
}

/// Shells that run in POSIX mode by their name, as bash called `sh` does.
pub fn posix_name(name: &str) -> bool {
    matches!(name, "sh" | "dash" | "ash")
}

impl Shell {
    /// FUNCNAME: set only while a function runs; "main" at the bottom for
    /// a script file.
    /// `name=(text)` / `name+=(text)` from a string, as a compound
    /// assignment (declare -a x='(a b)').
    pub fn assign_compound_text(&mut self, name: &str, append: bool, text: &str) -> Result<(), String> {
        let src = format!("{name}{}{text}", if append { "+=" } else { "=" });
        let mut p = Parser::new(&src, self.lineno);
        let node = p.parse_next().map_err(|e| e.msg)?;
        match node {
            Some(Node::Simple { assigns, words, .. }) if words.is_empty() && assigns.len() == 1 => match self.do_assign(&assigns[0]) {
                Ok(()) => Ok(()),
                Err(m) => Err(m.unwrap_or_default()),
            },
            _ => Err(format!("{text}: bad array assignment")),
        }
    }

    /// export -f: the environment variable bash uses for a function,
    /// BASH_FUNC_name%%="() { ...}" (real bash imports it too).
    pub fn export_function(&mut self, name: &str) -> bool {
        let Some(body) = self.funcs.get(name) else { return false };
        let text = super::print::function(name, body);
        let Some((_, rest)) = text.split_once(" () \n") else { return false };
        let key = format!("BASH_FUNC_{name}%%");
        let value = format!("() {rest}");
        self.func_exports = true;
        let vars = Arc::make_mut(&mut self.vars);
        vars.insert(key, Var::exported(value));
        self.env_gen = next_gen();
        true
    }

    pub fn unexport_function(&mut self, name: &str) {
        let key = format!("BASH_FUNC_{name}%%");
        if self.vars.contains_key(&key) {
            Arc::make_mut(&mut self.vars).remove(&key);
            self.env_gen = next_gen();
        }
    }

    /// Functions in the environment (BASH_FUNC_name%%): defined when the
    /// value is exactly one function definition (nothing after it: the
    /// Shellshock lesson).
    pub fn import_functions(&mut self) {
        let found: Vec<(String, String)> = self
            .vars
            .iter()
            .filter(|(k, v)| v.exported && k.starts_with("BASH_FUNC_") && k.ends_with("%%") && k.len() > 12)
            .filter_map(|(k, v)| v.value.as_ref().and_then(|x| x.scalar()).map(|s| (k[10..k.len() - 2].to_string(), s.to_string())))
            .collect();
        for (name, val) in found {
            if !val.starts_with("()") || name.chars().any(|c| c.is_whitespace() || ";&|<>()$`\\\"'".contains(c)) {
                continue;
            }
            let src = format!("{name} {val}");
            let mut p = Parser::new(&src, 1);
            if let Ok(Some(Node::FuncDef { name: n, body, .. })) = p.parse_next() {
                if n == name && matches!(p.parse_next(), Ok(None)) {
                    self.func_exports = true;
                    Arc::make_mut(&mut self.funcs).insert(n, body);
                }
            }
        }
    }

    /// A function as bash prints it (declare -f, type).
    pub fn func_listing(&self, name: &str) -> Option<String> {
        let body = self.funcs.get(name)?;
        Some(format!("{}\n", super::print::function(name, body)))
    }

    pub fn stack_names(&self) -> Vec<String> {
        if !self.frames.iter().any(|f| f.func) {
            return Vec::new();
        }
        let mut v: Vec<String> = self.frames.iter().rev().map(|f| f.name.clone()).collect();
        if self.base_source.is_some() {
            v.push("main".into());
        }
        v
    }

    /// BASH_CMDS / BASH_ALIASES: the hash table / the aliases as an
    /// associative array, refreshed when read.
    pub fn sync_special_assoc(&mut self, name: &str) {
        let m: std::collections::BTreeMap<String, String> = if name == "BASH_CMDS" {
            self.hashed.lock().unwrap().iter().map(|(k, v)| (k.clone(), qcore::display_path(v))).collect()
        } else {
            self.aliases.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        let vars = Arc::make_mut(&mut self.vars);
        let v = vars.entry(name.to_string()).or_insert(Var::none());
        v.value = Some(Value::Assoc(m));
    }

    /// The arrays bash keeps for the call stack and pushd, as declare -p
    /// shows them.
    pub fn special_arrays(&self) -> Vec<(&'static str, Var)> {
        let arr = |items: Vec<String>, declared_only: bool| -> Var {
            let mut v = Var::none();
            v.value = Some(Value::Arr(items.into_iter().enumerate().map(|(i, s)| (i as i64, s)).collect()));
            v.declared_only = declared_only;
            v
        };
        let funcs = self.stack_names();
        let empty = funcs.is_empty();
        // The innermost first, and its last argument first.
        let args: Vec<&[String]> = if self.opts.extdebug { self.frames.iter().rev().map(|f| &f.args[..]).chain([&[][..]]).collect() } else { Vec::new() };
        vec![
            ("BASH_ARGC", arr(args.iter().map(|a| a.len().to_string()).collect(), false)),
            ("BASH_ARGV", arr(args.iter().flat_map(|a| a.iter().rev().cloned()).collect(), false)),
            ("BASH_LINENO", arr(self.stack_lines().iter().map(|n| n.to_string()).collect(), false)),
            ("BASH_SOURCE", arr(self.stack_sources(), false)),
            ("DIRSTACK", arr(self.dirstack.iter().rev().map(|d| qcore::display_path(d)).collect(), false)),
            ("FUNCNAME", arr(funcs, empty)),
        ]
    }

    /// One entry of FUNCNAME ('n'), BASH_SOURCE ('s') or BASH_LINENO
    /// ('l'), without building the whole array.
    pub fn stack_entry(&self, i: usize, which: char) -> Option<String> {
        let n = self.frames.len();
        if which == 'n' && !self.frames.iter().any(|f| f.func) {
            return None;
        }
        if i < n {
            let f = &self.frames[n - 1 - i];
            return Some(match which {
                'n' => f.name.clone(),
                's' => f.src.to_string(),
                _ => f.line.to_string(),
            });
        }
        if i == n {
            if let Some(b) = &self.base_source {
                return Some(match which {
                    'n' => "main".to_string(),
                    's' => b.clone(),
                    _ => "0".to_string(),
                });
            }
        }
        None
    }

    pub fn stack_sources(&self) -> Vec<String> {
        let mut v: Vec<String> = self.frames.iter().rev().map(|f| f.src.to_string()).collect();
        if let Some(b) = &self.base_source {
            v.push(b.clone());
        }
        v
    }

    pub fn stack_lines(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.frames.iter().rev().map(|f| f.line).collect();
        if self.base_source.is_some() {
            v.push(0);
        }
        v
    }
}

/// `$(< file)`: a command of one input redirection and nothing else.
fn only_input_redir(node: &Node) -> Option<&Redir> {
    let mut n = node;
    loop {
        match n {
            Node::List(items) if items.len() == 1 => n = &items[0].0,
            Node::Pipeline { cmds, bang: false, timed: None, .. } if cmds.len() == 1 => n = &cmds[0],
            Node::Simple { assigns, words, redirs, .. } if assigns.is_empty() && words.is_empty() && redirs.len() == 1 && redirs[0].op == RedirOp::In && redirs[0].fd.is_none_or(|f| f == 0) => return Some(&redirs[0]),
            _ => return None,
        }
    }
}

/// See [`Shell::child_std`].
pub struct ChildStd {
    pub handles: [Option<sys::HANDLE>; 3],
    pub keep: Vec<std::os::windows::io::OwnedHandle>,
    pub threads: Vec<std::thread::JoinHandle<()>>,
}

pub struct Global {
    pub start: Instant,
    pub exe: PathBuf,
    pub bin_dir: PathBuf,
    pub jobs: Mutex<Vec<Job>>,
    pub counter: AtomicU64,
    pub rand: Mutex<u64>,
    pub pid: u32,
    pub ppid: u32,
    pub host: String,
    pub user: String,
}

/// See [`Shell::temps`].
#[derive(Clone)]
pub struct Temp {
    /// How many functions were running.
    pub depth: usize,
    /// For a function: a `local v` there starts with this value.
    pub call: bool,
    pub saved: Vec<(String, Option<Var>)>,
}

impl Temp {
    pub fn has(&self, name: &str) -> bool {
        self.saved.iter().any(|(n, _)| n == name)
    }
}

static GLOBAL: OnceLock<Global> = OnceLock::new();

pub fn global() -> &'static Global {
    GLOBAL.get_or_init(|| {
        let exe = sys::exe_path();
        let bin_dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let seed = sys::now_filetime() ^ (sys::pid() as u64) << 32;
        Global {
            start: Instant::now(),
            exe,
            bin_dir,
            jobs: Mutex::new(Vec::new()),
            counter: AtomicU64::new(1),
            rand: Mutex::new(seed | 1),
            pid: sys::pid(),
            ppid: 0,
            host: std::env::var("COMPUTERNAME").unwrap_or_else(|_| qutils::win::computer_name(1)),
            user: std::env::var("USERNAME").unwrap_or_else(|_| {
                // (Windows' own answer needs another DLL.)
                let home = std::env::var("USERPROFILE").unwrap_or_default();
                home.rsplit(['/', '\\']).next().filter(|n| !n.is_empty()).map_or_else(|| qutils::win::user_name().into(), str::to_string)
            }),
        }
    })
}

static ENV_GEN: AtomicU64 = AtomicU64::new(1);

fn next_gen() -> u64 {
    ENV_GEN.fetch_add(1, Ordering::Relaxed)
}

pub type BuiltinFn = fn(&mut Shell, &[String]) -> R;

// ------------------------------------------------------------------ shell

/// The exported variables as of an `env_gen`, for built-in tools, and as the
/// block that Windows takes, once a program is started.
pub struct EnvCache {
    at: u64,
    pairs: Arc<Vec<(String, String)>>,
    block: std::sync::OnceLock<Arc<Vec<u16>>>,
}

#[derive(Clone)]
pub struct Shell {
    pub vars: Arc<VarMap>,
    pub funcs: Arc<Names<Arc<Node>>>,
    pub aliases: Arc<HashMap<String, String>>,
    pub positional: Vec<String>,
    pub arg0: String,
    pub cwd: PathBuf,
    pub fds: FdTable,
    pub opts: Opts,
    pub status: i32,
    pub traps: Arc<HashMap<String, String>>,
    /// In a subshell that has set none itself: the shell's above it, which
    /// `trap` lists (`old=$(trap)`).
    pub traps_above: Option<Arc<HashMap<String, String>>>,
    pub locals: Vec<Vec<(String, Option<Var>)>>,
    /// The assignments before running commands (`v=x f`), innermost last,
    /// with what the variables were.
    pub temps: Vec<Temp>,
    /// The shell that started this one inside the process ($PPID).
    pub above: Option<Arc<TopSignal>>,
    pub loop_depth: u32,
    /// What `[[ ]]` returns for false: 2 after an invalid regex.
    pub cond_status: i32,
    /// Regexes `[[ =~ ]]` used last (and whether they ignore case).
    pub regexes: Vec<(String, bool, qregex::Regex)>,
    pub func_depth: u32,
    pub source_depth: u32,
    pub subshell: u32,
    /// What `BASH_SUBSHELL=n` adds to that.
    level_set: i64,
    /// The DEBUG trap said no to the command (`shopt -s extdebug`).
    skip_command: bool,
    /// The status the last trap's command ended with.
    trap_status: i32,
    /// `ulimit -n`: a number that scripts set and ask for; Windows has no such limit.
    pub nofile: u32,
    /// What `ulimit` was told for the rest: soft and hard (None: unlimited).
    pub limits: std::collections::BTreeMap<char, (Option<u64>, Option<u64>)>,
    /// The file with the settings of a prompt is read.
    pub in_rc: bool,
    pub interactive: bool,
    pub last_bg: Option<u32>,
    pub lineno: u32,
    pub suppress_errexit: u32,
    pub env_gen: u64,
    env_cache: Option<Arc<EnvCache>>,
    pub pipestatus: Vec<i32>,
    pub dirstack: Vec<PathBuf>,
    /// organic: fingerprint of the applied prefixes, and what was added
    /// to each variable (removed again when leaving the project).
    pub organic_key: String,
    pub organic_added: Vec<(String, Vec<String>)>,
    /// The project whose libraries aren't used, as the user was told.
    pub organic_blocked: String,
    /// CC or ORGANIC_TOOLCHAIN changed: other libraries may be the ones to
    /// use (see `organic::toolchain`).
    pub organic_stale: bool,
    /// `organic::generation` the libraries were looked up in: organic may
    /// have run in a subshell (`organic add x | tail`).
    pub organic_gen: u64,
    /// Directories the script put in front of PATH (lookup::overriding).
    pub path_front: lookup::Front,
    pub getopts_sub: usize,
    pub arith_depth: u32,
    /// Function and `source` frames, innermost last (FUNCNAME,
    /// BASH_SOURCE, BASH_LINENO, caller).
    pub frames: Vec<Frame>,
    /// The file whose code is running: the script, a sourced file, or
    /// the file a running function was defined in ("environment" for -c).
    pub cur_source: Arc<str>,
    /// The script file (bash's bottom frame "main"), None for -c/stdin.
    pub base_source: Option<String>,
    /// Where each function was defined.
    pub func_src: Arc<HashMap<String, (Arc<str>, u32)>>,
    /// A fatal expansion error met while assigning (see assign_err).
    pub assign_fatal: Option<Ctl>,
    /// What an expansion in a redirection failed with.
    redir_ctl: Option<Ctl>,
    /// The last command didn't run: a redirection failed.
    redir_failed: bool,
    pub trace_pattern: bool,
    /// Evals, sourced files, traps and command substitutions around what
    /// runs: `set -x` shows it with as many more `+`.
    pub trace_depth: u32,
    pub coprocs: Vec<Coproc>,
    /// `set -x`: the assignment running shows its value.
    trace_assign: bool,
    /// The options that `local -` keeps, by function depth.
    pub local_opts: Vec<(u32, Opts)>,
    /// Some variable is (or was) a nameref: variable accesses check.
    pub namerefs: bool,
    random: Random,
    /// `SECONDS=n`: when, and n.
    seconds: Option<(Instant, i64)>,
    /// Names such as RANDOM that were unset: ordinary ones since.
    plain_names: Vec<String>,
    /// Standard input is a pipe or file that was given to the commands that
    /// run, not the script's.
    own_stdin: bool,
    /// The command about to run is a part of a pipeline that reads from it.
    is_stage: bool,
    /// $BASH_COMMAND: the command running, kept only while a trap is set
    /// (nothing else reads it).
    pub cur_cmd: String,
    /// The DEBUG trap already ran for the (( )) / [[ ]] now running.
    pub debug_done: bool,
    /// Some function is exported (BASH_FUNC_name%%): definitions refresh it.
    pub func_exports: bool,
    /// This shell's identity in the job table (subshells get their own).
    pub shell_id: u64,
    /// The shell a subshell was made from: with no jobs of its own it
    /// lists that shell's (jobs | wc -l, $(jobs -p)).
    pub parent_shell: u64,
    /// This shell has started background jobs.
    pub started_jobs: bool,
    /// Where `kill $$` from a subshell goes (shared with subshells).
    pub top_sig: Arc<TopSignal>,
    /// $BASHPID of a subshell (0: the process id, as $$).
    bashpid: Option<std::sync::OnceLock<u32>>,
    /// An ERR trap returned from its function: no second one for the call.
    pub err_returned: bool,
    /// The tool that runs is a built-in command in bash too.
    pub as_builtin: bool,
    /// How background jobs ended that `wait` or `jobs` took out of the job
    /// table: `wait PID` works again (bash).
    pub waited: std::collections::VecDeque<(u32, i32)>,
    /// The next program started is a background job.
    pub starts_job: bool,
    /// What `history` shows. Subshells have the same one, other scripts their own.
    pub history: Arc<Mutex<super::history::History>>,
    /// This subshell is a job that is one command (`bash x &`): a script it
    /// runs has the job's number as its $$.
    is_job: bool,
    /// SIGINT was ignored when this shell started: traps can't change it.
    pub int_ignored: bool,
    /// While the EXIT trap runs: the status before it (a bare `exit`
    /// there keeps it).
    pub exit_trap_status: Option<i32>,
    pub last_arg: String,
    pub umask: u32,
    pub in_trap: bool,
    /// The DEBUG / ERR trap is running: it doesn't fire again until done
    /// (bash's per-trap "in progress"; other traps don't block it).
    pub in_debug_trap: bool,
    pub in_return_trap: bool,
    /// shopt -u globskipdots
    pub dot_names: bool,
    /// `exec > >(...)`: a `wait` would wait for this shell itself.
    pub holds_procsub: bool,
    pub in_err_trap: bool,
    pub cmdsub_status: Option<i32>,
    pub is_bash: bool,
    pub script_name: String,
    pub hashed: Arc<Mutex<HashMap<String, PathBuf>>>,
    /// How many commands were read (`\#` in prompts).
    pub commands: u32,
    /// Builtins turned off with `enable -n`.
    pub disabled: Arc<std::collections::BTreeSet<String>>,
    /// `complete` specs, and the options of the completion in progress
    /// (for `compopt`).
    pub compspecs: Arc<HashMap<String, super::complete::CompSpec>>,
    pub comp_cur: Option<u16>,
}

/// The command of `< <(...)` or `> >(...)`, and whether it reads what is written.
fn procsub_target(r: &Redir) -> Option<(Arc<Node>, bool)> {
    let [WordPart::ProcSub(node, out)] = &r.target.parts[..] else { return None };
    (*out == !matches!(r.op, RedirOp::In) && !matches!(r.op, RedirOp::InOut)).then(|| (node.clone(), *out))
}

/// Do these redirections say what standard input is?
fn gives_stdin(redirs: &[Redir]) -> bool {
    redirs.iter().any(|r| matches!(r.op, RedirOp::In | RedirOp::InOut | RedirOp::DupIn | RedirOp::HereDoc | RedirOp::HereStr) && r.fd.unwrap_or(0) == 0 && r.fd_var.is_none())
}

impl Shell {
    pub fn new() -> Shell {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("C:/"));
        let cwd = PathBuf::from(normalize_cwd(&qcore::display_path(&cwd)));
        let top_sig = Arc::new(TopSignal::default());
        top_sig.take_pid(global().pid);
        let mut fds = FdTable::default();
        fds.set(0, Some(sys::std_handle(sys::STD_INPUT_HANDLE).map(Fd::from_handle).unwrap_or(Fd::Null)));
        fds.set(1, Some(sys::std_handle(sys::STD_OUTPUT_HANDLE).map(Fd::from_handle).unwrap_or(Fd::Null)));
        fds.set(2, Some(sys::std_handle(sys::STD_ERROR_HANDLE).map(Fd::from_handle).unwrap_or(Fd::Null)));
        Shell {
            vars: Arc::new(VarMap::default()),
            funcs: Arc::new(Names::default()),
            aliases: Arc::new(HashMap::new()),
            positional: Vec::new(),
            arg0: "qpsh".into(),
            cwd,
            fds,
            opts: Opts::default(),
            status: 0,
            traps: Arc::new(HashMap::new()),
            traps_above: None,
            locals: Vec::new(),
            temps: Vec::new(),
            above: None,
            loop_depth: 0,
            cond_status: 1,
            regexes: Vec::new(),
            func_depth: 0,
            source_depth: 0,
            subshell: 0,
            interactive: false,
            last_bg: None,
            lineno: 0,
            suppress_errexit: 0,
            env_gen: next_gen(),
            env_cache: None,
            pipestatus: Vec::new(),
            dirstack: Vec::new(),
            organic_key: String::new(),
            organic_added: Vec::new(),
            organic_blocked: String::new(),
            organic_stale: false,
            organic_gen: organic::generation(),
            path_front: Default::default(),
            getopts_sub: 0,
            arith_depth: 0,
            frames: Vec::new(),
            cur_source: Arc::from("environment"),
            base_source: None,
            func_src: Arc::new(HashMap::new()),
            assign_fatal: None,
            redir_ctl: None,
            redir_failed: false,
            trace_pattern: false,
            namerefs: false,
            random: Random::default(),
            seconds: None,
            plain_names: Vec::new(),
            own_stdin: false,
            is_stage: false,
            level_set: 0,
            skip_command: false,
            trap_status: 0,
            nofile: 8192,
            limits: Default::default(),
            in_rc: false,
            trace_depth: 0,
            coprocs: Vec::new(),
            trace_assign: false,
            local_opts: Vec::new(),
            cur_cmd: String::new(),
            debug_done: false,
            func_exports: false,
            shell_id: next_shell_id(),
            parent_shell: 0,
            started_jobs: false,
            top_sig,
            bashpid: None,
            starts_job: false,
            history: Default::default(),
            is_job: false,
            err_returned: false,
            as_builtin: false,
            waited: Default::default(),
            int_ignored: qcore::signals::ignoring_int(),
            exit_trap_status: None,
            last_arg: String::new(),
            umask: 0o022,
            in_trap: false,
            in_debug_trap: false,
            in_return_trap: false,
            dot_names: false,
            holds_procsub: false,
            in_err_trap: false,
            cmdsub_status: None,
            is_bash: false,
            script_name: String::new(),
            hashed: Arc::new(Mutex::new(HashMap::new())),
            commands: 1,
            disabled: Default::default(),
            compspecs: Arc::new(HashMap::new()),
            comp_cur: None,
        }
    }

    /// A fresh shell for running a script: inherits only exported
    /// variables, cwd and fds (like a new process would).
    pub fn new_child(&self) -> Shell {
        let mut vars = VarMap::with_capacity_and_hasher(self.vars.len(), Default::default());
        for (k, v) in self.vars.iter() {
            // (Arrays aren't in an environment.)
            if v.exported && matches!(v.value, Some(Value::Str(_))) {
                vars.insert(k.clone(), Var { readonly: false, integer: false, case: None, nameref: false, ..v.clone() });
            }
        }
        vars.extend(self.behind_locals().into_iter().map(|(k, v)| (k, Var::exported(v))));
        if self.opts.exported {
            vars.insert("SHELLOPTS".into(), Var::exported(self.get_str("SHELLOPTS")));
        }
        let mut sh = Shell::new_bare();
        sh.vars = Arc::new(vars);
        sh.cwd = self.cwd.clone();
        sh.fds = self.fds.clone();
        sh.is_bash = self.is_bash;
        sh.umask = self.umask;
        sh.set_shell_vars();
        sh.above = Some(self.top_sig.clone());
        // `bash script &`: its $$ is the job's $!.
        if self.is_job {
            sh.top_sig.take_pid(self.own_pid());
        }
        sh
    }

    fn new_bare() -> Shell {
        Shell {
            vars: Arc::new(VarMap::default()),
            funcs: Arc::new(Names::default()),
            aliases: Arc::new(HashMap::new()),
            positional: Vec::new(),
            arg0: "qpsh".into(),
            cwd: PathBuf::from("C:/"),
            fds: FdTable::default(),
            opts: Opts::default(),
            status: 0,
            traps: Arc::new(HashMap::new()),
            traps_above: None,
            locals: Vec::new(),
            temps: Vec::new(),
            above: None,
            loop_depth: 0,
            cond_status: 1,
            regexes: Vec::new(),
            func_depth: 0,
            source_depth: 0,
            subshell: 0,
            interactive: false,
            last_bg: None,
            lineno: 0,
            suppress_errexit: 0,
            env_gen: next_gen(),
            env_cache: None,
            pipestatus: Vec::new(),
            dirstack: Vec::new(),
            organic_key: String::new(),
            organic_added: Vec::new(),
            organic_blocked: String::new(),
            organic_stale: false,
            organic_gen: organic::generation(),
            path_front: Default::default(),
            getopts_sub: 0,
            arith_depth: 0,
            frames: Vec::new(),
            cur_source: Arc::from("environment"),
            base_source: None,
            func_src: Arc::new(HashMap::new()),
            assign_fatal: None,
            redir_ctl: None,
            redir_failed: false,
            trace_pattern: false,
            namerefs: false,
            random: Random::default(),
            seconds: None,
            plain_names: Vec::new(),
            own_stdin: false,
            is_stage: false,
            level_set: 0,
            skip_command: false,
            trap_status: 0,
            nofile: 8192,
            limits: Default::default(),
            in_rc: false,
            trace_depth: 0,
            coprocs: Vec::new(),
            trace_assign: false,
            local_opts: Vec::new(),
            cur_cmd: String::new(),
            debug_done: false,
            func_exports: false,
            shell_id: next_shell_id(),
            parent_shell: 0,
            started_jobs: false,
            top_sig: Arc::new(TopSignal::default()),
            bashpid: None,
            starts_job: false,
            history: Default::default(),
            is_job: false,
            err_returned: false,
            as_builtin: false,
            waited: Default::default(),
            int_ignored: qcore::signals::ignoring_int(),
            exit_trap_status: None,
            last_arg: String::new(),
            umask: 0o022,
            in_trap: false,
            in_debug_trap: false,
            in_return_trap: false,
            dot_names: false,
            holds_procsub: false,
            in_err_trap: false,
            cmdsub_status: None,
            is_bash: false,
            script_name: String::new(),
            hashed: Arc::new(Mutex::new(HashMap::new())),
            commands: 1,
            disabled: Default::default(),
            compspecs: Arc::new(HashMap::new()),
            comp_cur: None,
        }
    }

    /// Shell with a given environment (used for make recipes).
    pub fn from_env(env: &[(String, String)], cwd: &Path, fds: FdTable) -> Shell {
        let mut sh = Shell::new_bare();
        let vars = Arc::make_mut(&mut sh.vars);
        for (k, v) in env {
            vars.insert(k.clone(), Var::exported(v.clone()));
        }
        sh.cwd = qcore::to_fs_path(PathBuf::from(normalize_cwd(&qcore::display_path(cwd))));
        sh.fds = fds;
        sh.set_shell_vars();
        sh
    }

    /// The shell `sh -c` started from this one would be: the exported
    /// variables only (no functions, unexported variables, options or
    /// traps), `$0` = `sh`, same directory, umask and file descriptors.
    /// Used for applets' `system()`/`popen()` (awk, m4, find -exec...).
    pub fn sh_c_child(&self) -> Shell {
        let mut sh = Shell::new_bare();
        let vars = Arc::make_mut(&mut sh.vars);
        for (k, v) in self.vars.iter() {
            if v.exported {
                if let Some(val) = v.value.as_ref().and_then(|x| x.scalar()) {
                    vars.insert(k.clone(), Var::exported(val.to_string()));
                }
            }
        }
        sh.cwd = self.cwd.clone();
        sh.fds = self.fds.clone();
        sh.umask = self.umask;
        sh.arg0 = "sh".into();
        sh.script_name = "sh".into();
        sh.set_shell_vars();
        sh
    }

    /// Non-exported shell variables every instance has.
    pub fn set_shell_vars(&mut self) {
        let cwd = qcore::display_path(&self.cwd);
        let vars = Arc::make_mut(&mut self.vars);
        vars.entry("IFS".into()).or_insert_with(|| Var::new(" \t\n"));
        vars.entry("PS2".into()).or_insert_with(|| Var::new("> "));
        vars.entry("PS4".into()).or_insert_with(|| Var::new("+ "));
        vars.entry("OPTIND".into()).or_insert_with(|| Var::new("1"));
        // PATH is a Windows list here. Autoconf's probe for the separator
        // can't tell (qpsh runs `sh` whatever PATH says) and picks `:`;
        // it honours a preset value. Not exported: MSYS2 programs started
        // from qpsh have a `:` PATH.
        vars.entry("PATH_SEPARATOR".into()).or_insert_with(|| Var::new(";"));
        let pwd = vars.entry("PWD".into()).or_insert_with(|| Var::exported(cwd.clone()));
        pwd.value = Some(Value::Str(cwd));
        pwd.exported = true;
        vars.insert("QPSH_VERSION".into(), Var::new(env!("CARGO_PKG_VERSION")));
        // $BASH: the shell's own path (scripts run "$BASH" -c ...).
        if !vars.contains_key("BASH") {
            static EXE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
            let exe = EXE.get_or_init(|| std::env::current_exe().map(|p| qcore::display_path(&p)).unwrap_or_default());
            if !exe.is_empty() {
                vars.insert("BASH".into(), Var::new(exe.clone()));
            }
        }
        vars.insert("OSTYPE".into(), Var::new("win32"));
        vars.insert("MACHTYPE".into(), Var::new("x86_64-pc-windows-msvc"));
        vars.insert("HOSTTYPE".into(), Var::new("x86_64"));
        // Whatever name started it, qpsh speaks bash: scripts that check
        // BASH_VERSION (and set -u ones reading BASH_VERSINFO) find it.
        {
            vars.insert("BASH_VERSION".into(), Var::new("5.2.37(1)-release"));
            let mut vi = std::collections::BTreeMap::new();
            for (i, v) in ["5", "2", "37", "1", "release", "x86_64-pc-windows-msvc"].iter().enumerate() {
                vi.insert(i as i64, v.to_string());
            }
            vars.insert("BASH_VERSINFO".into(), Var { value: Some(Value::Arr(vi)), ..Var::new("") });
        }
        self.env_gen = next_gen();
        self.import_functions();
    }

    /// Clone for a subshell.
    /// $BASHPID: a subshell has its own, made up when something asks.
    pub fn own_pid(&self) -> u32 {
        match &self.bashpid {
            Some(p) => *p.get_or_init(made_up_pid),
            None => self.top_sig.pid(),
        }
    }

    pub fn subshell(&self) -> Shell {
        let mut s = self.clone();
        // It lists the jobs of the nearest shell above it that has any.
        s.parent_shell = if self.started_jobs || self.parent_shell == 0 { self.shell_id } else { self.parent_shell };
        s.started_jobs = false;
        s.shell_id = next_shell_id();
        s.bashpid = Some(Default::default());
        // (Numbers of its own, whatever this one's RANDOM was set to.)
        s.random = Random::default();
        s.is_job = false;
        s.subshell += 1;
        s.loop_depth = 0;
        // Traps are reset in subshells, except ignored signals.
        if !s.traps.is_empty() {
            s.traps_above = Some(self.traps.clone());
            let (errtrace, functrace) = (s.opts.errtrace, s.opts.functrace);
            let kept: HashMap<String, String> = s
                .traps
                .iter()
                .filter(|(k, v)| v.is_empty() || (errtrace && k.as_str() == "ERR") || (functrace && matches!(k.as_str(), "DEBUG" | "RETURN")))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            s.traps = Arc::new(kept);
        }
        // A subshell of a trap handler is still in it: no trap runs there
        // (bash; a DEBUG trap with set -T would otherwise recurse).
        s
    }

    // ------------------------------------------------------------ variables

    /// Where a reference (`declare -n`) leads, through others if they are in
    /// between: None if `name` isn't one.
    pub fn follow(&self, name: &str) -> Option<Ref> {
        // Every variable access asks: no work until a nameref exists.
        if !self.namerefs || !self.vars.get(name).is_some_and(|v| v.nameref) {
            return None;
        }
        let mut cur = name;
        for _ in 0..10 {
            match self.vars.get(cur) {
                Some(v) if v.nameref => match v.value.as_ref().and_then(|x| x.scalar()) {
                    None | Some("") => return Some(Ref::Empty(cur.to_string())),
                    Some(t) => cur = t,
                },
                _ => return Some(Ref::To(cur.to_string())),
            }
        }
        Some(Ref::Circle)
    }

    /// The variable, or `arr[i]`, that a reference leads to.
    pub fn ref_target(&self, name: &str) -> Option<String> {
        match self.follow(name)? {
            Ref::To(t) => Some(t),
            Ref::Empty(r) if r != name => Some(r),
            _ => None,
        }
    }

    /// The variable to use for `name`, when an element of an array won't do.
    pub fn whole(&self, name: &str) -> Result<Option<String>, String> {
        match self.follow(name) {
            Some(Ref::To(t)) if t.contains('[') => Err(format!("`{t}': not a valid identifier")),
            Some(Ref::To(t)) => Ok(Some(t)),
            _ => Ok(None),
        }
    }

    pub fn warn_circle(&self, name: &str) {
        self.error(format!("warning: {name}: circular name reference"));
    }

    /// Give the reference `name` what it refers to.
    pub fn set_ref(&mut self, name: &str, to: String) -> Result<(), String> {
        if self.vars.get(name).is_some_and(|v| v.readonly) {
            return Err(format!("{name}: readonly variable"));
        }
        if !valid_ref(&to) {
            return Err(format!("`{to}': not a valid identifier"));
        }
        if to == name && self.locals.is_empty() {
            return Err(format!("{name}: nameref variable self references not allowed"));
        }
        if let Some(v) = Arc::make_mut(&mut self.vars).get_mut(name) {
            v.value = Some(Value::Str(to));
        }
        Ok(())
    }

    /// A reference that something makes an array of is none any more.
    pub fn drop_ref(&mut self, name: &str) {
        self.error(format!("warning: {name}: removing nameref attribute"));
        if let Some(v) = Arc::make_mut(&mut self.vars).get_mut(name) {
            (v.nameref, v.value) = (false, None);
        }
    }

    /// Assign to the element that the reference `name` leads to.
    fn set_ref_elem(&mut self, name: &str, to: &str, value: String, append: bool) -> Result<(), String> {
        let (base, key) = to.split_once('[').unwrap_or((to, "0"));
        let key = key.strip_suffix(']').unwrap_or(key);
        if self.vars.get(base).is_some_and(|v| v.nameref) {
            if base == name && self.vars.get(name).and_then(|v| v.value.as_ref()).and_then(|v| v.scalar()) == Some(to) {
                self.warn_circle(name);
                return Err(format!("`{to}': not a valid identifier"));
            }
            self.drop_ref(base);
        }
        let assoc = super::arith::ArithEnv::is_assoc(self, base);
        if matches!(key, "@" | "*") && !assoc {
            return Err(format!("{to}: bad array subscript"));
        }
        let key = self.ref_key(base, key)?;
        self.set_elem(base, &key, value, append)
    }

    /// The subscript in a reference: `declare -n r='a[$i]'` looks at $i
    /// each time.
    pub fn ref_key(&mut self, base: &str, key: &str) -> Result<String, String> {
        if super::arith::ArithEnv::is_assoc(self, base) {
            return Ok(self.assoc_text_key(base, key).into_owned());
        }
        if key.contains(['$', '`', '"', '\'', '\\']) { super::arith::ArithEnv::expand_index(self, key) } else { Ok(key.to_string()) }
    }

    pub fn var(&self, name: &str) -> Option<&Var> {
        if let Some(t) = self.ref_target(name) {
            if !t.contains('[') {
                return self.vars.get(&t);
            }
        }
        self.vars.get(name)
    }

    /// Scalar value of a variable (including dynamic specials).
    pub fn get(&self, name: &str) -> Option<String> {
        if let Some(r) = self.follow(name) {
            let Ref::To(t) = r else { return None };
            if let Some((base, key)) = t.split_once('[') {
                let key = key.trim_end_matches(']');
                return match self.vars.get(base).and_then(|v| v.value.as_ref()) {
                    Some(Value::Arr(m)) => key.parse::<i64>().ok().and_then(|k| m.get(&k).cloned()),
                    Some(Value::Assoc(m)) => m.get(key).cloned(),
                    Some(Value::Str(x)) if key == "0" => Some(x.clone()),
                    _ => None,
                };
            }
            return self.get(&t);
        }
        if let Some(v) = self.vars.get(name) {
            return v.value.as_ref().and_then(|v| v.scalar()).map(|s| s.to_string());
        }
        self.dynamic(name)
    }

    pub fn get_str(&self, name: &str) -> String {
        self.get(name).unwrap_or_default()
    }

    pub(super) fn dynamic(&self, name: &str) -> Option<String> {
        let g = global();
        if !self.plain_names.is_empty() && self.plain_names.iter().any(|n| n == name) {
            return None;
        }
        Some(match name {
            "RANDOM" if self.random.seeded() => self.random.next().to_string(),
            "RANDOM" => {
                let mut r = g.rand.lock().unwrap();
                *r ^= *r << 13;
                *r ^= *r >> 7;
                *r ^= *r << 17;
                ((*r >> 16) % 32768).to_string()
            }
            "SRANDOM" => {
                let mut b = [0u8; 4];
                qcore::hash::random(&mut b);
                u32::from_le_bytes(b).to_string()
            }
            "SECONDS" => match self.seconds {
                Some((at, n)) => n.wrapping_add(at.elapsed().as_secs() as i64).to_string(),
                None => g.start.elapsed().as_secs().to_string(),
            },
            "BASH_SUBSHELL" => (self.subshell as i64 + self.level_set).to_string(),
            "SHELLOPTS" => super::builtins::SET_O_ALL.iter().copied().filter(|o| self.option_on(o)).collect::<Vec<_>>().join(":"),
            "BASHOPTS" => super::builtins::shopts(self),
            "LINENO" => self.lineno.to_string(),
            "EPOCHSECONDS" => ((sys::now_filetime() / 10_000_000).saturating_sub(11_644_473_600)).to_string(),
            "EPOCHREALTIME" => {
                let ft = sys::now_filetime();
                let secs = (ft / 10_000_000).saturating_sub(11_644_473_600);
                format!("{}.{:06}", secs, (ft % 10_000_000) / 10)
            }
            "BASHPID" if self.bashpid.is_some() => self.own_pid().to_string(),
            "BASHPID" | "$" => self.top_sig.pid().to_string(),
            // (A recipe's shell is started by make, which is this process.)
            "PPID" => self.above.as_ref().map_or(if self.top_sig.pid() == g.pid { g.ppid } else { g.pid }, |a| a.pid()).to_string(),
            "BASH_COMMAND" => self.cur_cmd.clone(),
            "FUNCNAME" => self.stack_entry(0, 'n')?,
            "BASH_SOURCE" => self.stack_entry(0, 's')?,
            "BASH_LINENO" => self.stack_entry(0, 'l')?,
            "PIPESTATUS" => self.pipestatus.first()?.to_string(),
            "UID" | "EUID" => "1000".into(),
            "SHLVL" => "1".into(),
            "HISTCMD" => {
                let h = self.history.lock().unwrap();
                h.number(h.len().saturating_sub(h.own as usize)).to_string()
            }
            _ => return None,
        })
    }

    pub fn is_set(&self, name: &str) -> bool {
        if let Some(r) = self.follow(name) {
            let Ref::To(t) = r else { return false };
            return if t.contains('[') { self.get(name).is_some() } else { self.is_set(&t) };
        }
        self.vars.get(name).is_some_and(|v| v.is_set()) || self.dynamic(name).is_some()
    }

    /// `NAME[KEY]` as its two parts. After `shopt -s assoc_expand_once` all up
    /// to the last `]` is the key of an associative array.
    pub fn split_element<'a>(&self, s: &'a str) -> Option<(&'a str, &'a str)> {
        super::vars::split_element(s).or_else(|| {
            let (name, key) = s.strip_suffix(']')?.split_once('[')?;
            (super::arith::ArithEnv::expand_once(self) && !key.is_empty() && super::arith::ArithEnv::is_assoc(self, name)).then_some((name, key))
        })
    }

    /// `NAME` or `NAME[KEY]`: what `read` and `printf -v` can store in.
    pub fn valid_target(&self, s: &str) -> bool {
        if s.contains('[') { self.split_element(s).is_some_and(|(n, _)| is_name(n)) } else { is_name(s) }
    }

    /// The value of `x` or `a[1]`.
    fn target_value(&mut self, target: &str) -> Option<String> {
        let Some((name, key)) = target.strip_suffix(']').and_then(|t| t.split_once('[')) else {
            return self.get(target);
        };
        use super::arith::ArithEnv;
        let named = self.ref_target(name).filter(|t| !t.contains('['));
        let key = self.assoc_text_key(named.as_deref().unwrap_or(name), key).into_owned();
        let index = if self.is_assoc(name) { Index::Key(key) } else { Index::Num(self.arith(&key).ok()?) };
        self.get_var(name, Some(&index))
    }

    pub fn set_target(&mut self, target: &str, value: String) -> Result<(), String> {
        let Some((name, key)) = target.strip_suffix(']').and_then(|t| t.split_once('[')) else {
            return self.set(target, value);
        };
        let named = self.ref_target(name).filter(|t| !t.contains('['));
        let key = self.assoc_text_key(named.as_deref().unwrap_or(name), key);
        self.set_elem(name, &key, value, false)
    }

    /// The key in the argument `NAME[KEY]` of a builtin. Without such a key,
    /// one written `unset 'n[$k]'` is expanded, as in bash.
    pub fn assoc_text_key<'a>(&mut self, name: &str, key: &'a str) -> std::borrow::Cow<'a, str> {
        if key.contains(['$', '\'', '"', '\\']) {
            if let Some(Value::Assoc(m)) = self.vars.get(name).and_then(|v| v.value.as_ref()) {
                if !m.contains_key(key) {
                    if let Ok(k) = super::arith::ArithEnv::expand_index(self, key) {
                        return k.into();
                    }
                }
            }
        }
        key.into()
    }

    /// `-v NAME` or `-v NAME[SUBSCRIPT]` (an array element: the subscript
    /// is arithmetic, negative counts from the end; an associative key).
    pub fn is_set_expr(&mut self, s: &str) -> bool {
        let Some(b) = s.find('[').filter(|_| s.ends_with(']')) else {
            // An array without a subscript is its element 0.
            return match self.var(s).and_then(|v| v.value.as_ref()) {
                Some(Value::Arr(m)) => m.contains_key(&0),
                Some(Value::Assoc(m)) => m.contains_key("0"),
                _ => self.is_set(s),
            };
        };
        let (name, sub) = (&s[..b], &s[b + 1..s.len() - 1]);
        let all = sub == "@" || sub == "*";
        enum K {
            Arr(Vec<i64>),
            Assoc(bool),
            Str,
            None,
        }
        let target = self.ref_target(name);
        let name = target.as_deref().unwrap_or(name);
        let sub = self.assoc_text_key(name, sub);
        let sub = sub.as_ref();
        let k = match self.vars.get(name).and_then(|v| v.value.as_ref()) {
            Some(Value::Arr(m)) => K::Arr(m.keys().copied().collect()),
            Some(Value::Assoc(m)) => K::Assoc(m.contains_key(sub)),
            Some(Value::Str(_)) => K::Str,
            None => K::None,
        };
        match k {
            K::Arr(keys) => {
                if all {
                    return !keys.is_empty();
                }
                let Ok(mut i) = self.arith(sub) else { return false };
                if i < 0 {
                    i += keys.last().map(|x| x.saturating_add(1)).unwrap_or(0);
                }
                keys.binary_search(&i).is_ok()
            }
            // (Since bash 5.2 `@` is a key like any other here.)
            K::Assoc(has) => has,
            K::Str => all || self.arith(sub).is_ok_and(|i| i == 0 || i == -1),
            K::None => false,
        }
    }

    fn touch_env(&mut self, exported: bool) {
        if exported {
            self.env_gen = next_gen();
        }
    }

    /// Set a scalar variable (respecting readonly / integer / case attrs).
    /// getopts moving OPTIND on: its place in a cluster stays.
    pub fn set_optind_from_getopts(&mut self, optind: usize) -> Result<(), String> {
        let sub = self.getopts_sub;
        let r = self.set("OPTIND", optind.to_string());
        self.getopts_sub = sub;
        r
    }

    pub fn set(&mut self, name: &str, value: impl Into<String>) -> Result<(), String> {
        let mut value = value.into();
        // A plain variable that is there already, the usual case: found once, and done. (The
        // names that mean something to the shell are in capitals.)
        if !self.namerefs && !self.opts.allexport && name.as_bytes().first().is_some_and(u8::is_ascii_lowercase) {
            if let Some(Var { value: Some(Value::Str(s)), exported: false, readonly: false, integer: false, case: None, .. }) = Arc::make_mut(&mut self.vars).get_mut(name) {
                *s = value;
                return Ok(());
            }
        }
        // Assigning OPTIND restarts getopts (bash).
        if name == "OPTIND" {
            self.getopts_sub = 0;
        }
        if let Some(r) = self.follow(name) {
            return match r {
                Ref::To(t) if t.contains('[') => self.set_ref_elem(name, &t, value, false),
                Ref::To(t) => {
                    if t.starts_with(HIDDEN) {
                        self.warn_circle(name);
                    }
                    self.set(&t, value)
                }
                Ref::Empty(r) => self.set_ref(&r, value),
                Ref::Circle => {
                    self.warn_circle(name);
                    self.cmdsub_status = Some(1);
                    Ok(())
                }
            };
        }
        let allexport = self.opts.allexport;
        if name.len() > 7 && matches!(name, "SHELLOPTS" | "BASHOPTS") {
            return Err(format!("{name}: readonly variable"));
        }
        // (bash takes no notice either.)
        if name == "FUNCNAME" {
            return Ok(());
        }
        // Some have a meaning of their own, until they are unset.
        if matches!(name, "RANDOM" | "SRANDOM" | "SECONDS" | "LINENO" | "BASHPID" | "BASH_SUBSHELL" | "EPOCHSECONDS" | "EPOCHREALTIME" | "HISTCMD") && !self.vars.contains_key(name) && !self.plain_names.iter().any(|n| n == name) {
            match name {
                "RANDOM" => self.random = Random::seed(self.arith(&value)? as u32),
                "SECONDS" => self.seconds = Some((Instant::now(), super::arith::decimal(value.trim()).unwrap_or(0))),
                "BASH_SUBSHELL" => self.level_set = super::arith::decimal(value.trim()).unwrap_or(0) - self.subshell as i64,
                _ => {}
            }
            return Ok(());
        }
        if let Some(v) = self.vars.get(name) {
            if v.readonly {
                return Err(format!("{name}: readonly variable"));
            }
            let (integer, case) = (v.integer, v.case);
            if integer {
                value = self.arith(&value)?.to_string();
            }
            if let Some(c) = case {
                value = c.apply(&value);
            }
        }
        let vars = Arc::make_mut(&mut self.vars);
        let exported;
        match vars.get_mut(name) {
            Some(v) => {
                match &mut v.value {
                    Some(Value::Arr(a)) => {
                        a.insert(0, value);
                    }
                    Some(Value::Assoc(m)) => {
                        m.insert("0".into(), value);
                    }
                    _ => v.value = Some(Value::Str(value)),
                }
                if allexport {
                    v.exported = true;
                }
                exported = v.exported;
            }
            None => {
                let mut v = Var::new(value);
                v.exported = allexport;
                exported = allexport;
                vars.insert(name.to_string(), v);
            }
        }
        match name {
            "BASH_ARGV0" => self.arg0 = self.get_str("BASH_ARGV0"),
            "POSIXLY_CORRECT" => self.set_posix(true),
            "IGNOREEOF" => self.opts.ignoreeof = true,
            "PATH" => lookup::path_changed(),
            "HISTFILESIZE" => self.cut_history_file(),
            "CC" | "CXX" | "FC" | organic::toolchain::VAR => self.organic_stale = true,
            _ => {}
        }
        self.touch_env(exported);
        Ok(())
    }

    /// What an assignment to `name` makes of a value, if it has -i, -l or -u.
    pub fn as_stored(&mut self, name: &str, value: String) -> Result<String, String> {
        match self.var(name).map(|v| (v.integer, v.case)) {
            Some((true, _)) => Ok(self.arith(&value)?.to_string()),
            Some((_, Some(c))) => Ok(c.apply(&value)),
            _ => Ok(value),
        }
    }

    /// `NAME+=VALUE`: added to a number, or put behind a text.
    pub fn append(&mut self, name: &str, value: String) -> Result<(), String> {
        if let Some(Ref::To(t)) = self.follow(name) {
            return if t.contains('[') { self.set_ref_elem(name, &t, value, true) } else { self.append(&t, value) };
        }
        match self.vars.get(name) {
            Some(Var { value: Some(Value::Arr(_)), .. }) => self.set_elem(name, "0", value, true),
            v if v.is_some_and(|v| v.integer) || v.is_none() && matches!(name, "RANDOM" | "SECONDS") && self.dynamic(name).is_some() => {
                let cur = self.get_str(name);
                let n = self.arith(&value)? + if cur.is_empty() { 0 } else { self.arith(&cur)? };
                self.set(name, n.to_string())
            }
            _ => {
                let cur = self.get_str(name);
                self.set(name, cur + &value)
            }
        }
    }

    /// Do something to the global variables, whatever this function and the
    /// ones around it have made local (`declare -g`).
    pub fn at_global<T>(&mut self, f: impl FnOnce(&mut Shell) -> T) -> T {
        let mut inner: Vec<(String, Option<Var>)> = Vec::new();
        for i in 0..self.locals.len() {
            for j in 0..self.locals[i].len() {
                let (name, old) = self.locals[i][j].clone();
                if !inner.iter().any(|(n, _)| *n == name) {
                    let vars = Arc::make_mut(&mut self.vars);
                    let now = vars.remove(&name);
                    if let Some(v) = old {
                        vars.insert(name.clone(), v);
                    }
                    inner.push((name, now));
                }
            }
        }
        let r = f(self);
        for (name, now) in inner {
            let vars = Arc::make_mut(&mut self.vars);
            let global = vars.remove(&name);
            if let Some(v) = now {
                vars.insert(name.clone(), v);
            }
            if let Some(e) = self.locals.iter_mut().flatten().find(|(n, _)| *n == name) {
                e.1 = global;
            }
        }
        r
    }

    /// Something was exported, or isn't any more.
    pub fn env_changed(&mut self) {
        self.env_gen = next_gen();
    }

    pub fn set_exported(&mut self, name: &str, value: impl Into<String>) -> Result<(), String> {
        self.set(name, value)?;
        self.export(name);
        Ok(())
    }

    pub fn export(&mut self, name: &str) {
        if let Some(t) = self.ref_target(name).filter(|t| !t.contains('[')) {
            return self.export(&t);
        }
        if name == "SHELLOPTS" {
            self.opts.exported = true;
            self.env_gen = next_gen();
            return;
        }
        let vars = Arc::make_mut(&mut self.vars);
        match vars.get_mut(name) {
            Some(v) => v.exported = true,
            None => {
                vars.insert(name.to_string(), Var { exported: true, ..Var::none() });
            }
        }
        self.env_gen = next_gen();
    }

    /// Unset a variable; through a nameref, the variable it names.
    pub fn unset(&mut self, name: &str) -> Result<(), String> {
        match self.ref_target(name) {
            Some(t) => match t.strip_suffix(']').and_then(|t| t.split_once('[')) {
                Some((base, key)) => self.unset_elem(base, key),
                None => self.unset_plain(&t),
            },
            None => self.unset_plain(name),
        }
    }

    /// `unset 'NAME[KEY]'`
    pub fn unset_elem(&mut self, name: &str, key: &str) -> Result<(), String> {
        let named = self.whole(name)?;
        let base = named.as_deref().unwrap_or(name);
        if self.vars.get(base).is_some_and(|v| v.readonly) {
            return Err(format!("{base}: cannot unset: readonly variable"));
        }
        let key = self.assoc_text_key(base, key);
        let key = key.as_ref();
        let all = key == "@" || key == "*";
        let n = if super::arith::ArithEnv::is_assoc(self, base) || all { 0 } else { self.arith(key)? };
        let mut bad = false;
        if matches!(self.vars.get(base).and_then(|v| v.value.as_ref()), Some(Value::Str(_))) {
            return if n == 0 { self.unset(&base.to_string()) } else { Err(format!("{base}: not an array variable")) };
        }
        if let Some(v) = Arc::make_mut(&mut self.vars).get_mut(base) {
            match &mut v.value {
                Some(Value::Arr(m)) if all => m.clear(),
                Some(Value::Arr(m)) => {
                    // Negative: from the end.
                    let n = if n < 0 { n + m.keys().next_back().map_or(0, |x| x.saturating_add(1)) } else { n };
                    bad = n < 0;
                    m.remove(&n);
                }
                Some(Value::Assoc(m)) => {
                    m.remove(key);
                }
                _ => {}
            }
        }
        if bad { Err(format!("[{key}]: bad array subscript")) } else { Ok(()) }
    }

    /// `unset NAME`: a variable that is local to a function further up, or
    /// was set for a running command (`v=x f`), goes, and what it hid is
    /// there again. One that is local to this very function stays unset.
    pub fn unset_scoped(&mut self, name: &str) -> Result<(), String> {
        let here = self.locals.len();
        if here == 0 && self.temps.is_empty() || self.namerefs && self.ref_target(name).is_some() || self.vars.get(name).is_some_and(|v| v.readonly) {
            return self.unset(name);
        }
        let find = |f: &[(String, Option<Var>)]| f.iter().position(|(n, _)| n == name);
        if self.locals.last().is_some_and(|f| find(f).is_some()) {
            // (It is still this function's.)
            let exported = self.vars.get(name).is_some_and(|v| v.exported);
            self.unset(name)?;
            Arc::make_mut(&mut self.vars).insert(name.to_string(), Var { exported, ..Var::none() });
            return Ok(());
        }
        let mut hidden = None;
        // From the inside out: what is set for a call is around its function.
        for level in (0..=here).rev() {
            if let Some(t) = self.temps.iter_mut().rev().filter(|t| t.depth == level).find_map(|t| find(&t.saved).map(|i| t.saved.remove(i).1)) {
                hidden = Some(t);
                break;
            }
            if let Some(f) = level.checked_sub(1).and_then(|i| self.locals.get_mut(i)) {
                if let Some(i) = find(f) {
                    hidden = Some(f.remove(i).1);
                    break;
                }
            }
        }
        match hidden {
            Some(old) => self.restore_vars(vec![(name.to_string(), old)]),
            None => return self.unset(name),
        }
        Ok(())
    }

    /// Unset this very variable (`unset -n` on a nameref).
    pub fn unset_plain(&mut self, name: &str) -> Result<(), String> {
        if let Some(v) = self.vars.get(name) {
            if v.readonly {
                return Err(format!("{name}: cannot unset: readonly variable"));
            }
            let exp = v.exported;
            Arc::make_mut(&mut self.vars).remove(name);
            match name {
                "IGNOREEOF" => self.opts.ignoreeof = false,
                "PATH" => lookup::path_changed(),
                "CC" | "CXX" | "FC" | organic::toolchain::VAR => self.organic_stale = true,
                _ => {}
            }
            self.touch_env(exp);
        } else if matches!(name, "RANDOM" | "SRANDOM" | "SECONDS" | "LINENO" | "BASHPID" | "BASH_SUBSHELL" | "EPOCHSECONDS" | "EPOCHREALTIME" | "HISTCMD" | "BASH_COMMAND") && !self.plain_names.iter().any(|n| n == name) {
            // An ordinary variable from now on.
            self.plain_names.push(name.to_string());
        }
        Ok(())
    }

    /// Set an array element (indexed or associative).
    pub fn set_elem(&mut self, name: &str, key: &str, value: String, append: bool) -> Result<(), String> {
        match self.follow(name) {
            Some(Ref::To(t)) if t.contains('[') => return Err(format!("`{t}': not a valid identifier")),
            Some(Ref::To(t)) => return self.set_elem(&t, key, value, append),
            Some(Ref::Empty(_)) => return Err("`': not a valid identifier".into()),
            Some(Ref::Circle) => {
                self.warn_circle(name);
                return Ok(());
            }
            None => {}
        }
        // BASH_CMDS and BASH_ALIASES are the hash table and the aliases.
        if name == "BASH_CMDS" {
            if self.opts.restricted {
                if value.contains(['/', '\\']) {
                    return Err(format!("{value}: restricted"));
                }
                if super::lookup::find_in_path(self, &value).is_none() {
                    return Err(format!("{value}: not found"));
                }
            }
            self.hashed.lock().unwrap().insert(key.to_string(), PathBuf::from(value));
            return Ok(());
        }
        if name == "BASH_ALIASES" {
            Arc::make_mut(&mut self.aliases).insert(key.to_string(), value);
            return Ok(());
        }
        let is_assoc = matches!(self.vars.get(name).and_then(|v| v.value.as_ref()), Some(Value::Assoc(_)));
        if self.vars.get(name).is_some_and(|v| v.readonly) {
            let end = match self.vars.get(name).and_then(|v| v.value.as_ref()) {
                Some(Value::Arr(a)) => a.keys().next_back().map_or(0, |k| k.saturating_add(1)),
                _ => 0,
            };
            let outside = !is_assoc && super::arith::decimal(key.trim()).is_some_and(|i| i + end < 0);
            return Err(if outside { format!("{name}[{key}]: bad array subscript") } else { format!("{name}: readonly variable") });
        }
        // declare -i: elements are arithmetic too.
        let mut value = value;
        let mut append = append;
        if self.vars.get(name).is_some_and(|v| v.integer) {
            let old = if append {
                match self.vars.get(name).and_then(|v| v.value.as_ref()) {
                    Some(Value::Assoc(m)) => m.get(key).cloned(),
                    Some(Value::Arr(a)) => super::arith::decimal(key.trim()).and_then(|k| a.get(&k).cloned()),
                    _ => None,
                }
            } else {
                None
            };
            let n = self.arith(&value)?;
            let base = match old {
                Some(o) => self.arith(&o).unwrap_or(0),
                None => 0,
            };
            value = (base + n).to_string();
            append = false;
        }
        if let Some(c) = self.vars.get(name).and_then(|v| v.case) {
            value = c.apply(&value);
        }
        let mut idx = if is_assoc || key.trim().is_empty() {
            0
        } else if let Some(n) = super::arith::decimal(key.trim()) {
            n
        } else {
            self.arith(key)?
        };
        if idx < 0 && !is_assoc {
            // From the end; before the first element is an error.
            let end = match self.vars.get(name).and_then(|v| v.value.as_ref()) {
                Some(Value::Arr(a)) => a.keys().next_back().map(|k| k.saturating_add(1)).unwrap_or(0),
                Some(Value::Str(_)) => 1,
                _ => 0,
            };
            idx += end;
            if idx < 0 {
                return Err(format!("{name}[{key}]: bad array subscript"));
            }
        }
        let vars = Arc::make_mut(&mut self.vars);
        let v = vars.entry(name.to_string()).or_insert(Var::none());
        v.declared_only = false;
        match &mut v.value {
            Some(Value::Assoc(m)) => {
                let e = m.entry(key.to_string()).or_default();
                if append { e.push_str(&value) } else { *e = value }
            }
            Some(Value::Arr(a)) => {
                let e = a.entry(idx).or_default();
                if append { e.push_str(&value) } else { *e = value }
            }
            Some(Value::Str(s)) => {
                let mut a = std::collections::BTreeMap::new();
                a.insert(0, std::mem::take(s));
                let e = a.entry(idx).or_default();
                if append { e.push_str(&value) } else { *e = value }
                v.value = Some(Value::Arr(a));
            }
            None => {
                let mut a = std::collections::BTreeMap::new();
                a.insert(idx, value);
                v.value = Some(Value::Arr(a));
            }
        }
        let e = v.exported;
        self.touch_env(e);
        Ok(())
    }

    pub fn set_array(&mut self, name: &str, items: Vec<String>) -> Result<(), String> {
        if let Some(t) = self.whole(name)? {
            return self.set_array(&t, items);
        }
        if let Some(Ref::Empty(_)) = self.follow(name) {
            self.drop_ref(name);
        }
        if self.vars.get(name).is_some_and(|v| v.readonly) {
            return Err(format!("{name}: readonly variable"));
        }
        let vars = Arc::make_mut(&mut self.vars);
        let v = vars.entry(name.to_string()).or_insert(Var::none());
        v.value = Some(Value::Arr(items.into_iter().enumerate().map(|(i, s)| (i as i64, s)).collect()));
        v.declared_only = false;
        Ok(())
    }

    /// Exported variables as (key, value), cached by generation.
    pub fn env_pairs(&mut self) -> Arc<Vec<(String, String)>> {
        self.env_now().pairs.clone()
    }

    /// The same with PATH as native programs take it.
    pub fn native_env_pairs(&mut self) -> Vec<(String, String)> {
        let mut pairs = self.env_pairs().to_vec();
        for (_, v) in pairs.iter_mut().filter(|(k, _)| k == "PATH") {
            *v = lookup::native_path_list(v);
        }
        pairs
    }

    pub fn env_block(&mut self) -> Arc<Vec<u16>> {
        let e = self.env_now();
        e.block.get_or_init(|| Arc::new(Self::native_block(&e.pairs))).clone()
    }

    fn env_now(&mut self) -> Arc<EnvCache> {
        // The last ones of all shells: a subshell's would be gone with it,
        // and the next one has the same variables.
        static LAST: Mutex<[Option<Arc<EnvCache>>; 4]> = Mutex::new([const { None }; 4]);
        if let Some(e) = self.env_cache.as_ref().filter(|e| e.at == self.env_gen) {
            return e.clone();
        }
        let known = LAST.lock().unwrap().iter().flatten().find(|e| e.at == self.env_gen).cloned();
        let e = known.unwrap_or_else(|| {
            let e = Arc::new(EnvCache { at: self.env_gen, pairs: Arc::new(self.exported_pairs()), block: Default::default() });
            let mut last = LAST.lock().unwrap();
            last.rotate_right(1);
            last[0] = Some(e.clone());
            e
        });
        self.env_cache = Some(e.clone());
        e
    }

    /// Exported variables behind a function's `local X` without a value:
    /// that doesn't hide them from programs.
    fn behind_locals(&self) -> Vec<(String, String)> {
        let mut pairs = Vec::new();
        for (i, (k, _)) in self.locals.iter().enumerate().flat_map(|(i, f)| f.iter().map(move |v| (i, v))) {
            if self.vars.get(k).is_some_and(|v| v.is_set()) || self.locals[i + 1..].iter().flatten().any(|(n, _)| n == k) {
                continue;
            }
            let outer = self.locals[..=i].iter().rev().filter_map(|f| f.iter().find(|(n, _)| n == k)?.1.as_ref()).find(|v| v.is_set());
            if let Some(v) = outer.filter(|v| v.exported).and_then(|v| v.value.as_ref()?.scalar()) {
                pairs.push((k.clone(), v.to_string()));
            }
        }
        pairs
    }

    fn exported_pairs(&self) -> Vec<(String, String)> {
        let mut pairs = self.behind_locals();
        pairs.reserve(self.vars.len());
        for (k, v) in self.vars.iter() {
            if !v.exported {
                continue;
            }
            if let Some(val) = v.value.as_ref().and_then(|v| v.scalar()) {
                pairs.push((k.clone(), val.to_string()));
            }
        }
        if self.opts.exported {
            pairs.push(("SHELLOPTS".into(), self.get_str("SHELLOPTS")));
        }
        pairs.sort();
        pairs
    }

    /// An option changed: of interest to programs after `export SHELLOPTS`.
    pub fn options_changed(&mut self) {
        if self.opts.exported {
            self.env_gen = next_gen();
        }
    }

    /// $SHELLOPTS from the shell that started this one.
    pub fn take_shellopts(&mut self) {
        let Some(list) = self.vars.get("SHELLOPTS").and_then(|v| v.value.as_ref()).and_then(|v| v.scalar()).map(str::to_string) else { return };
        Arc::make_mut(&mut self.vars).remove("SHELLOPTS");
        self.env_gen = next_gen();
        for o in list.split(':').filter(|o| !matches!(*o, "history" | "emacs" | "vi" | "monitor" | "histexpand")) {
            super::builtins::set_opt(self, o, true);
        }
        self.opts.exported = true;
    }

    /// The environment block a native program gets for these variables.
    fn native_block(pairs: &[(String, String)]) -> Vec<u16> {
        // Native programs don't know /c/x. (Scripts, make and applets get
        // PATH as the shell has it, with slashes.)
        let on = std::env::var_os("QPSH_NOARGCONV").is_none();
        let converted: Vec<(usize, String)> = {
            let native = |k: &str, v: &str| match k {
                "PATH" => Some(lookup::native_path_list(v)),
                _ if !on => None,
                // cmd takes the slashes of %TEMP%/x for options.
                "TMP" | "TEMP" if v.contains('/') => Some(lookup::convert_env(v).unwrap_or_else(|| v.to_string()).replace('/', "\\")),
                _ => lookup::convert_env(v),
            };
            pairs.iter().enumerate().filter_map(|(i, (k, v))| Some((i, native(k, v)?))).collect()
        };
        if converted.is_empty() {
            return sys::env_block(pairs);
        }
        let mut native = pairs.to_vec();
        for (i, v) in converted {
            native[i].1 = v;
        }
        sys::env_block(&native)
    }

    pub fn arith(&mut self, expr: &str) -> Result<i64, String> {
        super::arith::eval(self, expr)
    }

    // ------------------------------------------------------------ output

    pub fn stderr(&self) -> FdWriter {
        FdWriter::new(self.fds.get(2))
    }

    pub fn stdout(&self) -> FdWriter {
        FdWriter::new(self.fds.get(1))
    }

    /// Print an error message prefixed with the shell/script name.
    /// A syntax error as bash reports it in a script: the message, then
    /// the line it is on (not for an unexpected end of file).
    pub fn syntax_error(&self, e: &super::parser::ParseError, src: &str, first_line: u32) {
        // `bash -c`: "NAME: -c: line N: ..." for syntax errors.
        if !self.interactive && self.opts.invoked == Some('c') && !self.script_name.is_empty() && self.source_depth == 0 {
            let pre = format!("{}: -c: line {}", self.script_name, e.line);
            // (A message of two lines of its own: `for ((...))`.)
            for m in e.msg.split('\u{1}') {
                let _ = writeln!(self.stderr(), "{pre}: {m}");
            }
            if !e.incomplete && !e.msg.contains('\u{1}') {
                if let Some(t) = src.lines().nth(e.line.saturating_sub(first_line) as usize) {
                    let _ = writeln!(self.stderr(), "{pre}: `{t}'");
                }
            }
            return;
        }
        for m in e.msg.split('\u{1}') {
            self.error(m);
        }
        if !self.interactive && !e.incomplete && !self.script_name.is_empty() && !e.msg.contains('\u{1}') {
            if let Some(t) = src.lines().nth(e.line.saturating_sub(first_line) as usize) {
                self.error(format!("`{t}'"));
            }
        }
    }

    pub fn error(&self, msg: impl std::fmt::Display) {
        let _ = self.stderr().write_all(&qcore::bytes::into_raw(format!("{}: {msg}\n", self.error_prefix())));
    }

    /// A message that bash gives without the line.
    pub fn error_no_line(&self, msg: &str) {
        let name = if self.interactive || self.script_name.is_empty() { "qpsh" } else { &self.arg0 };
        let _ = writeln!(self.stderr(), "{name}: {msg}");
    }

    pub fn error_prefix(&self) -> String {
        if self.interactive && !self.in_rc || self.script_name.is_empty() {
            "qpsh".to_string()
        } else if self.script_name == "doas" {
            // The one command that doas runs.
            "doas".to_string()
        } else {
            // In a function: the file that defined it, whose lines these are.
            let name = match self.frames.last() {
                Some(f) if f.func && !self.cur_source.is_empty() && &*self.cur_source != "environment" => &*self.cur_source,
                _ => self.script_name.as_str(),
            };
            format!("{name}: line {}", self.lineno)
        }
    }

    // ------------------------------------------------------------ running

    /// A signal waits for this shell.
    #[inline]
    fn signalled(&self) -> bool {
        qcore::interrupted() || self.subshell == 0 && self.top_sig.pending.load(Ordering::Relaxed) != 0
    }

    /// Deal with signals that came in, if any (see [`Shell::take_signals`]).
    pub fn check_interrupt(&mut self) -> Result<(), Ctl> {
        self.take_signals().map(|_| ())
    }

    /// Deal with the signals waiting for this shell: Ctrl-C, `kill` of its
    /// job, `kill $$` from a subshell. A signal's trap runs, an empty one
    /// ignores it, otherwise the shell ends with 128+N. Returns the last
    /// signal a trap ran for (`wait` then returns 128+N), else 0.
    pub fn take_signals(&mut self) -> Result<u32, Ctl> {
        let mut trapped = 0;
        loop {
            let mut n = 0;
            if self.subshell == 0 && self.top_sig.pending.load(Ordering::Relaxed) != 0 {
                n = self.top_sig.pending.swap(0, Ordering::SeqCst);
                if let Some(w) = self.top_sig.wake.lock().unwrap().as_ref() {
                    w.store(false, Ordering::SeqCst);
                }
                // A background job without job control ignores it, whatever
                // it traps.
                if n == qcore::signals::INT && qcore::signals::ignoring_int() {
                    continue;
                }
            }
            if n == 0 {
                match qcore::signals::take() {
                    Some(s) => n = s,
                    None => {
                        // The shell around this one was told to end, which
                        // it can once this one has.
                        let own = if self.subshell == 0 { self.top_sig.wake.lock().unwrap().clone() } else { None };
                        if qcore::signals::woken(own.as_ref()) {
                            return Err(Ctl::Exit(128 + qcore::signals::TERM as i32));
                        }
                        return Ok(trapped);
                    }
                }
            }
            let name = signal_name(n);
            match self.traps.get(name).cloned() {
                Some(t) if t.is_empty() && n != 9 => {}
                Some(t) if n != 9 => {
                    trapped = n;
                    self.run_trap(&t)?;
                }
                _ if signal_ignored(n) => {}
                _ if n == qcore::signals::INT => return Err(Ctl::Interrupt),
                _ => return Err(Ctl::Exit(128 + n as i32)),
            }
        }
    }

    /// After a subshell or child shell that ran inside this one: a Ctrl-C
    /// that came meanwhile is this shell's too, unless the child handled it
    /// and went on (bash looks at how the child ended). With an INT trap
    /// the trap runs either way.
    fn after_child(&mut self, handled: qcore::signals::Handled, died: bool) -> Result<(), Ctl> {
        if !died && !self.traps.contains_key("INT") {
            qcore::signals::accept(handled);
        }
        if self.signalled() { self.check_interrupt() } else { Ok(()) }
    }

    pub fn remember_job(&mut self, pid: u32, st: i32) {
        self.waited.retain(|(p, _)| *p != pid);
        if self.waited.len() >= 1024 {
            self.waited.pop_front();
        }
        self.waited.push_back((pid, st));
        self.coproc_ended(pid);
    }

    pub fn job_ended(&self, pid: u32) -> Option<i32> {
        self.waited.iter().find(|(p, _)| *p == pid).map(|(_, s)| *s)
    }

    fn check_errexit(&mut self, st: i32) -> R {
        // A command Ctrl-C stopped: the INT trap comes before set -e.
        if st != 0 && self.signalled() {
            self.check_interrupt()?;
        }
        if st != 0 && self.opts.errexit && self.suppress_errexit == 0 {
            if let Some(t) = self.traps.get("ERR").cloned() {
                if !t.is_empty() && !self.in_err_trap {
                    self.status = st;
                    self.in_err_trap = true;
                    let r = self.run_trap(&t);
                    self.in_err_trap = false;
                    r?;
                }
            }
            return Err(Ctl::Exit(st));
        }
        if st != 0 && self.suppress_errexit == 0 {
            if let Some(t) = self.traps.get("ERR").cloned() {
                if std::mem::take(&mut self.err_returned) {
                    // The function the trap returned from (bash).
                } else if !t.is_empty() && !self.in_err_trap {
                    // $? in the trap is the failed command's status.
                    self.status = st;
                    self.in_err_trap = true;
                    let r = self.run_trap(&t);
                    self.in_err_trap = false;
                    self.err_returned = matches!(r, Err(Ctl::Return(_)));
                    r?;
                }
            }
        }
        Ok(st)
    }

    /// Before a command, with traps set: $BASH_COMMAND (only when an ERR
    /// or DEBUG trap can read it: printing every command costs) and the
    /// DEBUG trap.
    fn before_command(&mut self, n: &Node, line: u32) -> Result<(), Ctl> {
        self.before(|| super::print::command_line(n), line)
    }

    /// The same for one part of `for ((a; b; c))`.
    /// A line of `set -x`.
    pub fn trace(&mut self, text: &str) {
        let mut ps4 = self.get_str("PS4");
        if ps4.contains(['$', '`', '\\']) {
            self.opts.xtrace = false;
            let saved = (self.status, self.cmdsub_status);
            ps4 = crate::interactive::expand_prompt(self, &ps4);
            (self.status, self.cmdsub_status) = saved;
            self.opts.xtrace = true;
        }
        let first = ps4.chars().next().map(|c| c.to_string().repeat(self.trace_depth as usize)).unwrap_or_default();
        let line = format!("{first}{ps4}{text}\n");
        let to = self.get("BASH_XTRACEFD").and_then(|n| n.parse::<usize>().ok()).and_then(|n| self.fds.get(n).cloned());
        let _ = match to {
            Some(fd) => FdWriter::new(Some(&fd)).write_all(&qcore::bytes::raw(&line)),
            None => self.stderr().write_all(&qcore::bytes::raw(&line)),
        };
    }

    fn before_arith(&mut self, w: &Word, line: u32) -> Result<(), Ctl> {
        if self.traps.is_empty() || self.in_debug_trap || w.parts.is_empty() {
            return Ok(());
        }
        self.before(|| format!("(({}))", super::print::arith_text(w)), line)
    }

    fn before(&mut self, text: impl FnOnce() -> String, line: u32) -> Result<(), Ctl> {
        let debug = self.traps.get("DEBUG").filter(|t| !t.is_empty()).cloned();
        if debug.is_none() && !self.traps.contains_key("ERR") && !command_asked() {
            return Ok(());
        }
        // Inside a trap handler $BASH_COMMAND stays the command that set it
        // off (bash).
        if !self.in_trap {
            self.cur_cmd = text();
        }
        if let Some(t) = debug {
            self.lineno = line;
            self.in_debug_trap = true;
            let r = self.run_trap(&t);
            self.in_debug_trap = false;
            r?;
            if self.opts.extdebug && self.trap_status != 0 {
                if self.trap_status == 2 && (self.func_depth > 0 || self.source_depth > 0) {
                    return Err(Ctl::Return(2));
                }
                self.skip_command = true;
            }
        }
        Ok(())
    }

    /// Remove a trap for a while (see call_function).
    fn take_trap(&mut self, name: &str) -> Option<String> {
        if self.traps.contains_key(name) {
            Arc::make_mut(&mut self.traps).remove(name)
        } else {
            None
        }
    }

    /// Run a trap's command; `exit` in it ends the shell (bash), any other
    /// status is forgotten.
    pub fn run_trap(&mut self, cmd: &str) -> Result<(), Ctl> {
        let saved = self.status;
        let sub_status = self.cmdsub_status;
        let was = self.in_trap;
        self.in_trap = true;
        self.trace_depth += 1;
        let r = self.eval_string(cmd);
        self.trace_depth -= 1;
        self.in_trap = was;
        self.trap_status = *r.as_ref().unwrap_or(&0);
        self.status = saved;
        self.cmdsub_status = sub_status;
        match r {
            Err(Ctl::Exit(n)) => Err(Ctl::Exit(n)),
            Err(Ctl::Interrupt) => Err(Ctl::Interrupt),
            // `return` in a trap returns from the function it came in.
            Err(Ctl::Return(n)) if self.func_depth > 0 || self.source_depth > 0 => Err(Ctl::Return(n)),
            _ => Ok(()),
        }
    }

    /// The shell is ending (`exit`, `set -e`) and has an EXIT trap to run:
    /// functions leave their state in place, since in bash the trap still
    /// sees the function's local variables, arguments and call stack
    /// (`local d=$(mktemp -d); trap 'rm -r "$d"' EXIT`).
    fn ends_in_exit_trap(&self, r: &R) -> bool {
        (matches!(r, Err(Ctl::Exit(_))) || matches!(r, Err(Ctl::Interrupt)) && !self.interactive) && self.traps.get("EXIT").is_some_and(|t| !t.is_empty())
    }

    pub fn run_exit_trap(&mut self) {
        if let Some(t) = self.traps.get("EXIT").cloned() {
            Arc::make_mut(&mut self.traps).remove("EXIT");
            if !t.is_empty() {
                // Its lines count from 1 (BASH_LINENO in what it calls).
                self.lineno = 1;
                let st = self.status;
                self.in_trap = true;
                let saved_exit = self.exit_trap_status.replace(st);
                let r = self.eval_string(&t);
                self.exit_trap_status = saved_exit;
                self.in_trap = false;
                // `exit N` in the trap sets the shell's exit status.
                self.status = match r {
                    Err(Ctl::Exit(n)) => n,
                    _ => st,
                };
            }
        }
    }

    /// Run a string in the current shell (eval, traps, -c). Returns status;
    /// control flow (exit, return) propagates.
    pub fn eval_string(&mut self, src: &str) -> R {
        self.eval_string_as(src, None)
    }

    /// eval_string; `eval` names itself in syntax errors and, like bash,
    /// parses its text with a final newline.
    pub fn eval_string_as(&mut self, src: &str, what: Option<&str>) -> R {
        let owned;
        let src = match what {
            // (A backslash at the end stays one.)
            Some(_) if !src.ends_with('\n') && !src.ends_with('\\') => {
                owned = format!("{src}\n");
                owned.as_str()
            }
            _ => src,
        };
        let start_line = self.lineno.max(1);
        let mut p = Parser::new(src, start_line);
        if self.opts.expand_aliases {
            p.set_aliases(Some(self.aliases.clone()));
        }
        let mut st = 0;
        loop {
            p.posix = self.opts.posix;
            let next = p.parse_next();
            self.warnings(&mut p);
            match next {
                Ok(Some(node)) => {
                    st = match self.run(&node) {
                        // The rest of this line is skipped, not what comes
                        // after the eval (a subshell ends).
                        Err(Ctl::CmdFail(s)) if self.subshell == 0 => s,
                        r => r?,
                    };
                    self.status = st;
                    if self.opts.expand_aliases {
                        p.set_aliases(Some(self.aliases.clone()));
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    self.lineno = e.line;
                    let first = start_line;
                    match what {
                        Some(w) if !self.interactive && !self.script_name.is_empty() => {
                            let _ = writeln!(self.stderr(), "{}: {w}: line {}: {}", self.script_name, e.line, e.msg);
                            if !e.incomplete {
                                if let Some(t) = src.lines().nth(e.line.saturating_sub(first) as usize) {
                                    let _ = writeln!(self.stderr(), "{}: {w}: line {}: `{t}'", self.script_name, e.line);
                                }
                            }
                        }
                        _ => self.syntax_error(&e, src, first),
                    }
                    if e.recover {
                        self.status = 1;
                        st = 1;
                        p.skip_line();
                        continue;
                    }
                    // bash: a syntax error in eval fails the eval (status
                    // 2); only POSIX mode ends the shell.
                    return if self.interactive || !self.opts.posix { Ok(2) } else { Err(Ctl::Error(2)) };
                }
            }
        }
        Ok(st)
    }

    pub(super) fn warnings(&mut self, p: &mut Parser) {
        for (line, w) in p.warnings.drain(..) {
            self.lineno = line;
            self.error(format!("warning: {w}"));
        }
    }

    /// Run a whole script source; handles exit and the EXIT trap. Used for
    /// script files, `sh -c`, and recipe execution.
    pub fn run_script(&mut self, src: &str) -> i32 {
        let mut p = Parser::new(src, 1);
        loop {
            if self.opts.expand_aliases {
                p.set_aliases(Some(self.aliases.clone()));
            }
            p.posix = self.opts.posix;
            let next = p.parse_next();
            self.warnings(&mut p);
            let node = match next {
                Ok(Some(n)) => n,
                Ok(None) => break,
                Err(e) => {
                    self.lineno = e.line;
                    self.syntax_error(&e, src, 1);
                    if e.recover {
                        self.status = 1;
                        p.skip_line();
                        continue;
                    }
                    self.status = 2;
                    break;
                }
            };
            if self.opts.verbose {
                let _ = writeln!(self.stderr(), "{}", src.lines().nth((p.line as usize).saturating_sub(2)).unwrap_or(""));
            }
            if self.opts.noexec {
                continue;
            }
            self.commands += 1;
            // (set -t: one more command.)
            if self.run_top(&node) || (self.opts.onecmd && p.at_line()) {
                break;
            }
            if self.opts.history && self.opts.invoked != Some('c') && !self.interactive && p.at_line() {
                match self.run_noted(&p.rest(), p.line) {
                    Some((rest, line)) => p = Parser::new(&rest, line),
                    None => break,
                }
            }
        }
        self.end_script()
    }

    /// Run a command of the script itself. Is that the end of the script?
    pub(super) fn run_top(&mut self, node: &Node) -> bool {
        match self.run(node) {
            Ok(s) | Err(Ctl::CmdFail(s)) => self.status = s,
            // (At a prompt an error ends the line only.)
            Err(Ctl::Error(s)) if self.interactive => self.status = s,
            Err(Ctl::Exit(s) | Ctl::Error(s) | Ctl::Return(s)) => {
                self.status = s;
                return true;
            }
            Err(Ctl::Break(_) | Ctl::Continue(_)) => {}
            Err(Ctl::Interrupt) => {
                self.status = 130;
                return true;
            }
        }
        false
    }

    pub(super) fn end_script(&mut self) -> i32 {
        // A signal during the last command.
        if self.signalled() {
            match self.check_interrupt() {
                Err(Ctl::Exit(s)) => self.status = s,
                Err(Ctl::Interrupt) => self.status = 130,
                _ => {}
            }
        }
        self.run_exit_trap();
        self.save_history();
        self.status
    }

    /// End a subshell whose commands gave `r`: signals that came during the
    /// last one, its EXIT trap. Returns its status and whether SIGINT ended
    /// it.
    pub(super) fn finish(&mut self, r: R) -> (i32, bool) {
        let r = match r {
            Ok(_) | Err(Ctl::CmdFail(_) | Ctl::Return(_) | Ctl::Break(_) | Ctl::Continue(_)) if self.signalled() => self.check_interrupt().and(r),
            r => r,
        };
        let died = matches!(r, Err(Ctl::Interrupt));
        self.status = match r {
            Ok(s) | Err(Ctl::Exit(s) | Ctl::Error(s) | Ctl::CmdFail(s) | Ctl::Return(s)) => s,
            Err(Ctl::Interrupt) => 130,
            Err(_) => self.status,
        };
        self.run_exit_trap();
        (self.status, died)
    }

    pub fn run(&mut self, n: &Node) -> R {
        if self.signalled() {
            self.check_interrupt()?;
        }
        // Deep recursion (a script sourcing itself, eval loops): an error
        // instead of a stack overflow, which would end the whole process.
        if qcore::stack_low() {
            self.error("maximum nesting level exceeded (stack nearly full)");
            return Err(Ctl::Error(2));
        }
        match n {
            Node::Simple { assigns, words, redirs, line } => {
                if (!self.traps.is_empty() || command_asked()) && !self.in_debug_trap {
                    self.before_command(n, *line)?;
                    if std::mem::take(&mut self.skip_command) {
                        return Ok(0);
                    }
                }
                self.run_simple(assigns, words, redirs, *line)
            }
            Node::Pipeline { cmds, bang, timed, stderr_pipe } => self.run_pipeline(cmds, *bang, *timed, stderr_pipe),
            Node::AndOr { first, rest } => {
                self.suppress_errexit += 1;
                let r = self.run(first);
                self.suppress_errexit -= 1;
                let mut st = r?;
                self.status = st;
                let last_i = rest.len() - 1;
                for (i, (is_and, node)) in rest.iter().enumerate() {
                    if (*is_and && st != 0) || (!*is_and && st == 0) {
                        continue;
                    }
                    let last = i == last_i;
                    if !last {
                        self.suppress_errexit += 1;
                    }
                    let r = self.run(node);
                    if !last {
                        self.suppress_errexit -= 1;
                    }
                    st = r?;
                    self.status = st;
                }
                Ok(st)
            }
            Node::List(items) => {
                let mut st = self.status;
                for (node, bg) in items {
                    st = if *bg { self.run_background(node, None) } else { self.run(node)? };
                    self.status = st;
                }
                Ok(st)
            }
            Node::Subshell { body, redirs } => {
                let own = std::mem::take(&mut self.is_stage) || gives_stdin(redirs);
                self.with_redirs(redirs, |sh| {
                    let mut sub = sh.subshell();
                    sub.own_stdin = own;
                    let ((st, died), handled) = qcore::signals::nested(|| {
                        let r = sub.run(body);
                        sub.finish(r)
                    });
                    drop(sub);
                    sh.status = st;
                    sh.after_child(handled, died)?;
                    sh.check_errexit(st)
                })
            }
            Node::Group { body, redirs } => self.with_redirs(redirs, |sh| sh.run(body)),
            Node::If { clauses, else_, redirs } => self.with_redirs(redirs, |sh| {
                for (cond, body) in clauses {
                    sh.suppress_errexit += 1;
                    let r = sh.run(cond);
                    sh.suppress_errexit -= 1;
                    sh.status = r?;
                    if sh.status == 0 {
                        return sh.run(body);
                    }
                }
                match else_ {
                    Some(e) => sh.run(e),
                    None => Ok(0),
                }
            }),
            Node::Loop { until, cond, body, redirs } => self.with_redirs(redirs, |sh| {
                let mut st = 0;
                sh.loop_depth += 1;
                let r = (|| -> R {
                    loop {
                        sh.check_interrupt()?;
                        sh.suppress_errexit += 1;
                        let r = sh.run(cond);
                        sh.suppress_errexit -= 1;
                        let c = match r {
                            Ok(c) => c,
                            Err(Ctl::Break(n)) => {
                                if n > 1 {
                                    return Err(Ctl::Break(n - 1));
                                }
                                break;
                            }
                            Err(Ctl::Continue(n)) => {
                                if n > 1 {
                                    return Err(Ctl::Continue(n - 1));
                                }
                                continue;
                            }
                            Err(e) => return Err(e),
                        };
                        sh.status = c;
                        if (c == 0) == *until {
                            break;
                        }
                        match sh.run(body) {
                            Ok(s) => st = s,
                            Err(Ctl::Break(n)) => {
                                if n > 1 {
                                    return Err(Ctl::Break(n - 1));
                                }
                                break;
                            }
                            Err(Ctl::Continue(n)) => {
                                if n > 1 {
                                    return Err(Ctl::Continue(n - 1));
                                }
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    Ok(st)
                })();
                sh.loop_depth -= 1;
                r
            }),
            Node::For { var, list, body, redirs, line } => self.with_redirs(redirs, |sh| {
                sh.lineno = *line;
                if !super::parser::is_name(var) {
                    sh.error(format!("`{var}': not a valid identifier"));
                    return if sh.opts.posix && !sh.interactive { Err(Ctl::Error(1)) } else { Ok(1) };
                }
                let items = match list {
                    Some(words) => sh.expand_words(words)?,
                    None => sh.positional.clone(),
                };
                let mut st = 0;
                sh.loop_depth += 1;
                let r = (|| -> R {
                    // A nameref loop variable refers to each word in turn.
                    let is_ref = sh.namerefs && sh.vars.get(var.as_str()).is_some_and(|v| v.nameref);
                    for it in items {
                        sh.check_interrupt()?;
                        if (!sh.traps.is_empty() || command_asked()) && !sh.in_debug_trap {
                            sh.before_command(n, *line)?;
                        }
                        if sh.opts.xtrace {
                            sh.trace(&super::print::command_line(n));
                        }
                        if let Err(e) = if is_ref { sh.set_ref(var, it) } else { sh.set(var, it) } {
                            sh.error(e);
                            return if sh.opts.posix && !sh.interactive { Err(Ctl::Error(1)) } else { Ok(1) };
                        }
                        match sh.run(body) {
                            Ok(s) => st = s,
                            Err(Ctl::Break(n)) => {
                                if n > 1 {
                                    return Err(Ctl::Break(n - 1));
                                }
                                break;
                            }
                            Err(Ctl::Continue(n)) => {
                                if n > 1 {
                                    return Err(Ctl::Continue(n - 1));
                                }
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    Ok(st)
                })();
                sh.loop_depth -= 1;
                r
            }),
            Node::ArithFor { line, init, cond, step, body, redirs } => self.with_redirs(redirs, |sh| {
                let line = *line;
                sh.lineno = line;
                sh.before_arith(init, line)?;
                if sh.for_arith(init)?.is_none() {
                    return sh.check_errexit(1);
                }
                let mut st = 0;
                sh.loop_depth += 1;
                let r = (|| -> R {
                    loop {
                        sh.check_interrupt()?;
                        sh.before_arith(cond, line)?;
                        let c = if cond.parts.is_empty() || cond.as_plain().is_some_and(|t| t.trim().is_empty()) { Some(1) } else { sh.for_arith(cond)? };
                        if c.is_none() {
                            st = 1;
                        }
                        if c.unwrap_or(0) == 0 {
                            break;
                        }
                        match sh.run(body) {
                            Ok(s) => st = s,
                            Err(Ctl::Break(n)) => {
                                if n > 1 {
                                    return Err(Ctl::Break(n - 1));
                                }
                                break;
                            }
                            Err(Ctl::Continue(n)) => {
                                if n > 1 {
                                    return Err(Ctl::Continue(n - 1));
                                }
                            }
                            Err(e) => return Err(e),
                        }
                        sh.before_arith(step, line)?;
                        if sh.for_arith(step)?.is_none() {
                            st = 1;
                            break;
                        }
                    }
                    Ok(st)
                })();
                sh.loop_depth -= 1;
                r
            }),
            Node::Select { var, list, body, redirs } => self.with_redirs(redirs, |sh| sh.run_select(var, list, body)),
            Node::Coproc { name, body } => self.run_coproc(name, body),
            Node::Case { line, subject, arms, redirs } => self.with_redirs(redirs, |sh| {
                sh.lineno = *line;
                if (!sh.traps.is_empty() || command_asked()) && !sh.in_debug_trap {
                    sh.before_command(n, sh.lineno)?;
                }
                if sh.opts.xtrace {
                    sh.trace(super::print::command_line(n).trim_end());
                }
                let s = sh.expand_word_str(subject)?;
                let mut st = 0;
                let mut i = 0;
                let mut fall = false;
                while i < arms.len() {
                    let arm = &arms[i];
                    let mut hit = fall;
                    if !hit {
                        for p in &arm.patterns {
                            let pat = sh.expand_pattern(p)?;
                            let flags = qcore::FnmatchFlags { casefold: sh.opts.nocasematch, extglob: sh.opts.extglob, ..Default::default() };
                            if qcore::fnmatch(&pat, &s, flags) {
                                hit = true;
                                break;
                            }
                        }
                    }
                    if hit {
                        // `a) ;;` is 0 whatever came before.
                        st = if matches!(&arm.body, Node::List(b) if b.is_empty()) { 0 } else { sh.run(&arm.body)? };
                        match arm.term {
                            CaseTerm::Break => break,
                            CaseTerm::FallThrough => {
                                fall = true;
                            }
                            CaseTerm::Continue => {
                                fall = false;
                            }
                        }
                    }
                    i += 1;
                }
                Ok(st)
            }),
            Node::Bad { msg, line, text } => {
                let to = if self.script_name.is_empty() { "qpsh" } else { &self.script_name };
                let mut s = format!("{to}: command substitution: line {line}: {msg}\n");
                if let Some(t) = text {
                    s.push_str(&format!("{to}: command substitution: line {line}: `{t}'\n"));
                }
                let _ = self.stderr().write_all(s.as_bytes());
                Ok(2)
            }
            Node::FuncDef { name, body, line, end } => {
                if (self.opts.posix && !super::parser::is_name(name)) || name.contains(['$', '`']) {
                    self.lineno = *end;
                    self.error(format!("`{name}': not a valid identifier"));
                    return if self.interactive || !self.opts.posix { Ok(1) } else { Err(Ctl::Error(1)) };
                }
                if self.opts.posix && super::builtins::special(name).is_some() {
                    self.lineno = *end;
                    self.error(format!("`{name}': is a special builtin"));
                    return if self.interactive { Ok(2) } else { Err(Ctl::Error(2)) };
                }
                if super::builtins::func_readonly(self, name) {
                    self.lineno = *end;
                    self.error(format!("{name}: readonly function"));
                    return Ok(1);
                }
                let funcs = Arc::make_mut(&mut self.funcs);
                match crate::autoconf::instead_of(name, body) {
                    Some((ours, theirs)) => {
                        funcs.insert(theirs.to_string(), body.clone());
                        funcs.insert(name.clone(), ours);
                    }
                    None => {
                        funcs.insert(name.clone(), body.clone());
                    }
                }
                // An exported function exports its new definition.
                if self.func_exports && self.vars.contains_key(&format!("BASH_FUNC_{name}%%")) {
                    self.export_function(name);
                }
                if self.func_src.get(name) != Some(&(self.cur_source.clone(), *line)) {
                    Arc::make_mut(&mut self.func_src).insert(name.clone(), (self.cur_source.clone(), *line));
                }
                Ok(0)
            }
            Node::Arith { line, .. } | Node::Cond { line, .. } if (!self.traps.is_empty() || command_asked()) && !self.in_debug_trap && !self.debug_done => {
                self.before_command(n, *line)?;
                if std::mem::take(&mut self.skip_command) {
                    return Ok(0);
                }
                self.debug_done = true;
                let r = self.run(n);
                self.debug_done = false;
                r
            }
            Node::Arith { expr, redirs, line } => self.with_redirs(redirs, |sh| {
                sh.lineno = *line;
                // An arithmetic error fails this command (status 1); the
                // script goes on, as in bash.
                let s = sh.expand_word_str(expr)?;
                if sh.opts.xtrace {
                    sh.trace(&format!("(( {s} ))"));
                }
                let st = match sh.arith(&s) {
                    Ok(v) => (v == 0) as i32,
                    Err(e) => {
                        sh.error(format!("((: {e}"));
                        1
                    }
                };
                sh.check_errexit(st)
            }),
            Node::Cond { expr, redirs, line } => self.with_redirs(redirs, |sh| {
                sh.lineno = *line;
                sh.cond_status = 1;
                let st = match sh.eval_cond(expr) {
                    Ok(true) => 0,
                    Ok(false) => sh.cond_status,
                    Err(Ctl::Error(s)) => {
                        if sh.interactive {
                            s
                        } else {
                            return Err(Ctl::Error(s));
                        }
                    }
                    Err(e) => return Err(e),
                };
                sh.check_errexit(st)
            }),
            Node::Empty => Ok(0),
        }
    }

    /// One of the three expressions of `for ((;;))`.
    /// None: it was wrong, and said so.
    fn for_arith(&mut self, w: &Word) -> Result<Option<i64>, Ctl> {
        let s = self.expand_word_str(w)?;
        if self.opts.xtrace && !s.is_empty() {
            self.trace(&format!("(( {} ))", s.trim_start()));
        }
        Ok(self.arith(&s).map_err(|e| self.error(format!("((: {e}"))).ok())
    }

    fn run_select(&mut self, var: &str, list: &Option<Vec<Word>>, body: &Node) -> R {
        let items = match list {
            Some(w) => self.expand_words(w)?,
            None => self.positional.clone(),
        };
        if self.opts.xtrace {
            let text: Vec<String> = list.iter().flatten().map(super::print::word).collect();
            self.trace(&format!("select {var} in {}", if list.is_some() { text.join(" ") } else { "\"$@\"".into() }));
        }
        if items.is_empty() {
            return Ok(0);
        }
        let mut menu = true;
        loop {
            {
                let mut e = self.stderr();
                if menu {
                    let cols = self.get("COLUMNS").and_then(|c| c.parse().ok()).unwrap_or(80);
                    let _ = e.write_all(select_menu(&items, cols).as_bytes());
                }
                let ps3 = self.get("PS3").unwrap_or_else(|| "#? ".into());
                let _ = write!(e, "{ps3}");
            }
            let line = match read_record(self.fds.get(0), b'\n') {
                Ok(Some(l)) => qcore::bytes::text(l).trim().to_string(),
                _ => {
                    let _ = writeln!(self.stdout());
                    return Ok(1);
                }
            };
            // An empty answer shows the list again.
            menu = line.is_empty();
            if menu {
                continue;
            }
            let _ = self.set("REPLY", line.clone());
            let choice = line.parse::<usize>().ok().filter(|n| *n >= 1 && *n <= items.len());
            if let Err(e) = self.set(var, choice.map(|n| items[n - 1].clone()).unwrap_or_default()) {
                self.error(e);
                return Ok(1);
            }
            self.loop_depth += 1;
            let r = self.run(body);
            self.loop_depth -= 1;
            match r {
                Ok(_) | Err(Ctl::Continue(0 | 1)) => {}
                Err(Ctl::Break(n)) if n > 1 => return Err(Ctl::Break(n - 1)),
                Err(Ctl::Break(_)) => return Ok(0),
                Err(Ctl::Continue(n)) => return Err(Ctl::Continue(n - 1)),
                Err(e) => return Err(e),
            }
        }
    }

    /// A compound command with its redirections. One that fails is a failed
    /// command for `set -e` and the ERR trap.
    pub fn with_redirs<F: FnOnce(&mut Shell) -> R>(&mut self, redirs: &[Redir], f: F) -> R {
        self.redir_failed = false;
        let r = if gives_stdin(redirs) {
            let before = std::mem::replace(&mut self.own_stdin, true);
            let r = self.cmd_redirs(redirs, f);
            self.own_stdin = before;
            r
        } else {
            self.cmd_redirs(redirs, f)
        };
        match r {
            Ok(st) if std::mem::take(&mut self.redir_failed) => self.check_errexit(st),
            r => r,
        }
    }

    /// The same for a simple command, whose status run_simple checks.
    fn cmd_redirs<F: FnOnce(&mut Shell) -> R>(&mut self, redirs: &[Redir], f: F) -> R {
        if redirs.is_empty() {
            let r = f(self);
            // (Nor is it an earlier command's.)
            self.redir_failed = false;
            return r;
        }
        let saved = self.fds.clone();
        if let Err(st) = self.apply_redirs(redirs) {
            self.fds = saved;
            self.redir_failed = true;
            // An error in an expansion ends more than the command.
            return match self.redir_ctl.take() {
                Some(c) => Err(c),
                None => Ok(st),
            };
        }
        // {name}>file outlives the command (bash).
        let mut named: Vec<(usize, Option<Fd>)> = Vec::new();
        for name in redirs.iter().filter_map(|r| r.fd_var.as_ref()) {
            if let Some(n) = self.target_value(name).and_then(|v| v.parse::<usize>().ok()) {
                named.push((n, self.fds.get(n).cloned()));
            }
        }
        let r = f(self);
        // (Only this command's: f may have run others.)
        self.redir_failed = false;
        self.fds = saved;
        for (n, fd) in named {
            self.fds.set(n, fd);
        }
        r
    }

    /// The message for apply_redirs: said already.
    fn redir_err(&mut self, c: Ctl) -> String {
        self.redir_ctl = Some(c);
        String::new()
    }

    // ------------------------------------------------------------ redirections

    pub fn apply_redirs(&mut self, redirs: &[Redir]) -> Result<(), i32> {
        for r in redirs {
            // After `}` or `done` this is lines below the command.
            let at = std::mem::replace(&mut self.lineno, r.line);
            let done = self.apply_redir(r);
            if let Err(msg) = &done {
                if !msg.is_empty() {
                    self.error(msg);
                }
            }
            self.lineno = at;
            if done.is_err() {
                return Err(1);
            }
        }
        Ok(())
    }

    fn open_target(&mut self, target: &str, read: bool, write: bool, append: bool, truncate: bool, create: bool) -> Result<Fd, String> {
        match qcore::special_dev(target) {
            Some(qcore::Dev::Null) => return Ok(Fd::Null),
            Some(qcore::Dev::Stdin) => return self.fds.get(0).cloned().ok_or_else(|| format!("{target}: Bad file descriptor")),
            Some(qcore::Dev::Stdout) => return self.fds.get(1).cloned().ok_or_else(|| format!("{target}: Bad file descriptor")),
            Some(qcore::Dev::Stderr) => return self.fds.get(2).cloned().ok_or_else(|| format!("{target}: Bad file descriptor")),
            Some(qcore::Dev::Fd(n)) => {
                return self.fds.get(n as usize).cloned().ok_or_else(|| format!("{target}: Bad file descriptor"));
            }
            Some(qcore::Dev::Tty) => {
                let name = if write { "CONOUT$" } else { "CONIN$" };
                let f = std::fs::OpenOptions::new().read(true).write(true).open(name).map_err(|e| format!("{target}: {}", qcore::strerror(&e)))?;
                return Ok(Fd::from_file(f));
            }
            Some(qcore::Dev::Zero) | Some(qcore::Dev::Random) => {
                if read {
                    let random = qcore::special_dev(target) == Some(qcore::Dev::Random);
                    return Fd::endless(random).map_err(|e| format!("{target}: {}", qcore::strerror(&e)));
                }
                return Ok(Fd::Null);
            }
            Some(qcore::Dev::Clipboard) => {
                let r = if read && !write { qcore::clipboard::reader().map(Fd::from_file) } else { super::io::Clipboard::new(append) };
                return r.map_err(|e| format!("{target}: {}", qcore::strerror(&e)));
            }
            None => {}
        }
        let path = qcore::resolve(&self.cwd, target);
        // Pipes and devices (process substitution) can't be created or truncated.
        let (truncate, create) = if target.starts_with("//./") || target.starts_with("\\\\.\\") { (false, false) } else { (truncate, create) };
        let mut oo = std::fs::OpenOptions::new();
        oo.read(read);
        if append {
            oo.append(true);
        } else if write {
            oo.write(true);
        }
        if truncate {
            oo.truncate(true);
        }
        if create {
            oo.create(true);
        }
        // A file this creates gets 666 minus umask; with the usual 022 that
        // is the default 644 and nothing is stored.
        let mode = 0o666 & !self.umask;
        let new_file = create && mode != 0o644 && !path.exists();
        match oo.open(&path) {
            Ok(f) => {
                if new_file {
                    let _ = qcore::lxmeta::set_mode(&path, Some(0o100000 | mode));
                }
                Ok(if append { Fd::appending(f) } else { Fd::from_file(f) })
            }
            Err(e) => {
                if e.kind() == std::io::ErrorKind::PermissionDenied && path.is_dir() {
                    return Err(format!("{target}: Is a directory"));
                }
                Err(format!("{target}: {}", qcore::strerror(&e)))
            }
        }
    }

    fn apply_redir(&mut self, r: &Redir) -> Result<(), String> {
        let default_fd = match r.op {
            RedirOp::In | RedirOp::HereDoc | RedirOp::HereStr | RedirOp::DupIn | RedirOp::InOut => 0,
            _ => 1,
        };
        let mut fd = r.fd.unwrap_or(default_fd) as usize;
        if let Some(name) = &r.fd_var {
            let closing = matches!(r.op, RedirOp::DupIn | RedirOp::DupOut) && self.expand_word_str(&r.target).map_err(|c| self.redir_err(c))? == "-";
            if closing {
                // {name}>&-: close the fd the variable holds.
                let Some(n) = self.target_value(name).and_then(|v| v.parse::<usize>().ok()) else {
                    return Err(format!("{name}: ambiguous redirect"));
                };
                self.close_fd(n);
                return Ok(());
            }
            fd = (10..).find(|n| self.fds.get(*n).is_none()).unwrap_or(10);
            if let Err(e) = self.set_target(name, fd.to_string()) {
                self.error(e);
                return Err(format!("{name}: cannot assign fd to variable"));
            }
        }
        match r.op {
            RedirOp::HereDoc => {
                let body = match &r.heredoc {
                    Some(w) => self.expand_word_str(w).map_err(|c| self.redir_err(c))?,
                    None => String::new(),
                };
                self.fds.set(fd, Some(Fd::data(qcore::bytes::into_raw(body))));
            }
            RedirOp::HereStr => {
                let mut s = self.expand_word_str(&r.target).map_err(|c| self.redir_err(c))?;
                s.push('\n');
                self.fds.set(fd, Some(Fd::data(qcore::bytes::into_raw(s))));
            }
            RedirOp::DupIn | RedirOp::DupOut => {
                let fields = self.expand_redir_target(&r.target).map_err(|c| self.redir_err(c))?;
                let t = fields.join(" ");
                if t == "-" {
                    self.close_fd(fd);
                } else if let Some(n) = t.strip_suffix('-').and_then(|s| s.parse::<usize>().ok()) {
                    // n>&m- : move
                    let src = self.fds.get(n).cloned();
                    if src.is_none() {
                        return Err(format!("{}: Bad file descriptor", super::print::word(&r.target).trim_end_matches('-')));
                    }
                    self.fds.set(fd, src);
                    self.close_fd(n);
                } else if let Ok(n) = t.parse::<usize>() {
                    let src = self.fds.get(n).cloned();
                    if src.is_none() {
                        return Err(format!("{}: Bad file descriptor", super::print::word(&r.target).trim_end_matches('-')));
                    }
                    self.fds.set(fd, src);
                } else if r.op == RedirOp::DupOut && r.fd.is_none_or(|f| f == 1) && fields.len() == 1 {
                    // >&file == &>file
                    let f = self.open_target(&t, false, true, false, true, true)?;
                    self.fds.set(1, Some(f.clone()));
                    self.fds.set(2, Some(f));
                } else {
                    return Err(format!("{}: ambiguous redirect", super::print::word(&r.target)));
                }
            }
            _ if procsub_target(r).is_some() => {
                let Some((node, out)) = procsub_target(r) else { return Ok(()) };
                let f = self.procsub_fd(node, out)?;
                if matches!(r.op, RedirOp::OutErr | RedirOp::AppendErr) {
                    self.fds.set(1, Some(f.clone()));
                    self.fds.set(2, Some(f));
                } else {
                    self.fds.set(fd, Some(f));
                }
            }
            _ => {
                // Expanded like a command word (splitting, braces, globs):
                // it must give one file name (bash: "ambiguous redirect").
                let fields = self.expand_redir_target(&r.target).map_err(|c| self.redir_err(c))?;
                if fields.len() != 1 {
                    return Err(format!("{}: ambiguous redirect", super::print::word(&r.target)));
                }
                let t = fields.into_iter().next().unwrap_or_default();
                if t.is_empty() {
                    return Err(": No such file or directory".to_string());
                }
                if self.opts.restricted && !matches!(r.op, RedirOp::In) {
                    return Err(format!("{t}: restricted: cannot redirect output"));
                }
                let f = match r.op {
                    RedirOp::In => self.open_target(&t, true, false, false, false, false)?,
                    RedirOp::Out | RedirOp::Clobber | RedirOp::OutErr => {
                        if matches!(r.op, RedirOp::Out | RedirOp::OutErr) && self.opts.noclobber {
                            let p = qcore::resolve(&self.cwd, &t);
                            if p.is_file() {
                                return Err(format!("{t}: cannot overwrite existing file"));
                            }
                        }
                        self.open_target(&t, false, true, false, true, true)?
                    }
                    RedirOp::Append | RedirOp::AppendErr => self.open_target(&t, false, true, true, false, true)?,
                    RedirOp::InOut => self.open_target(&t, true, true, false, false, true)?,
                    _ => unreachable!(),
                };
                if matches!(r.op, RedirOp::OutErr | RedirOp::AppendErr) {
                    self.fds.set(1, Some(f.clone()));
                    self.fds.set(2, Some(f));
                } else {
                    self.fds.set(fd, Some(f));
                }
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------ pipelines

    /// $TIMEFORMAT for these seconds: %R %U %S (%3lR: digits, minutes), %P.
    fn time_text(&mut self, format: &str, real: f64, user: f64, sys: f64) -> String {
        let mut out = String::new();
        if format.is_empty() {
            return out;
        }
        let mut it = format.chars().peekable();
        while let Some(c) = it.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            let digits = it.next_if(|c| c.is_ascii_digit()).map_or(3, |c| (c as usize - '0' as usize).min(3));
            let long = it.next_if_eq(&'l').is_some();
            let t = match it.next() {
                Some('%') => {
                    out.push('%');
                    continue;
                }
                Some('P') => {
                    out.push_str(&format!("{:.2}", if real > 0.0 { (user + sys) * 100.0 / real } else { 0.0 }));
                    continue;
                }
                Some('R') => real,
                Some('U') => user,
                Some('S') => sys,
                other => {
                    self.error(format!("TIMEFORMAT: `{}': invalid format character", other.unwrap_or('%')));
                    return String::new();
                }
            };
            out.push_str(&if long { format!("{}m{:.digits$}s", (t / 60.0) as u64, t % 60.0) } else { format!("{t:.digits$}") });
        }
        out.push('\n');
        out
    }

    fn run_pipeline(&mut self, cmds: &[Node], bang: bool, timed: Option<bool>, stderr_pipe: &[bool]) -> R {
        let t0 = Instant::now();
        let (u0, s0) = if timed.is_some() { sys::self_times() } else { (0, 0) };
        let (cu0, cs0) = if timed.is_some() { sys::children_times() } else { (0, 0) };
        if bang {
            self.suppress_errexit += 1;
        }
        let r = if cmds.len() == 1 {
            self.run(&cmds[0])
        } else {
            self.run_pipeline_multi(cmds, stderr_pipe)
        };
        if bang {
            self.suppress_errexit -= 1;
        }
        if let Some(posix) = timed {
            let el = t0.elapsed().as_secs_f64();
            let (u1, s1) = sys::self_times();
            let (cu1, cs1) = sys::children_times();
            let user = ((u1 - u0) + (cu1 - cu0)) as f64 / 1e7;
            let sys_t = ((s1 - s0) + (cs1 - cs0)) as f64 / 1e7;
            let format = match self.get("TIMEFORMAT") {
                _ if posix => "real %2R\nuser %2U\nsys %2S".to_string(),
                Some(f) => f,
                None => "\nreal\t%3lR\nuser\t%3lU\nsys\t%3lS".to_string(),
            };
            let text = self.time_text(&format, el, user, sys_t);
            let _ = self.stderr().write_all(text.as_bytes());
        }
        let st = r?;
        let st = if bang { (st == 0) as i32 } else { st };
        if cmds.len() > 1 {
            // Its parts ran in other shells: messages and an ERR trap are
            // about this line.
            if let Some(Node::Simple { line, .. } | Node::Arith { line, .. } | Node::Cond { line, .. } | Node::For { line, .. } | Node::Case { line, .. }) = cmds.last() {
                self.lineno = *line;
            }
        }
        if cmds.len() > 1 || bang {
            if bang {
                return Ok(st);
            }
            return self.check_errexit(st);
        }
        Ok(st)
    }

    /// A command that reads nothing, waits for nothing and ends by itself:
    /// `echo` and the like, with text and plain variables only.
    fn only_writes(&self, cmd: &Node) -> bool {
        fn plain(parts: &[WordPart]) -> bool {
            parts.iter().all(|p| match p {
                WordPart::Lit(_) | WordPart::Quoted(_) => true,
                WordPart::DQuoted(p) => plain(p),
                WordPart::Param(pe) => matches!(pe.op, ParamOp::Plain) && pe.index.as_ref().is_none_or(|i| i.as_plain().is_some()),
                _ => false,
            })
        }
        let Node::Simple { assigns, words, redirs, .. } = cmd else { return false };
        let [Word { parts: name, .. }, args @ ..] = words.as_slice() else { return false };
        let [WordPart::Lit(name)] = name.as_slice() else { return false };
        matches!(name.as_str(), "echo" | "printf" | ":" | "true" | "false" | "pwd")
            && assigns.is_empty()
            && redirs.is_empty()
            && !self.funcs.contains_key(name.as_str())
            && args.iter().all(|w| plain(&w.parts))
    }

    fn run_pipeline_multi(&mut self, cmds: &[Node], stderr_pipe: &[bool]) -> R {
        let n = cmds.len();
        // The parts run in subshells, which have no DEBUG trap: it runs here.
        if self.traps.contains_key("DEBUG") && !self.in_debug_trap && !self.opts.functrace {
            for c in cmds {
                if let Node::Simple { line, .. } | Node::Arith { line, .. } | Node::Cond { line, .. } = c {
                    self.before_command(c, *line)?;
                }
            }
        }
        let mut threads: Vec<qcore::pool::Handle<i32>> = Vec::with_capacity(n - 1);
        let mut prev_read: Option<Fd> = None;
        let mut at_once = None;
        if self.only_writes(&cmds[0]) {
            // `echo "$x" | ...`: done before a thread for it would run.
            let buf = Arc::new(Mutex::new(Vec::new()));
            let mut sub = self.subshell();
            sub.fds.set(1, Some(Fd::Buffer(buf.clone())));
            if stderr_pipe.first().copied().unwrap_or(false) {
                sub.fds.set(2, Some(Fd::Buffer(buf.clone())));
            }
            // (All but the last part go on after an error if the whole may fail.)
            sub.suppress_errexit = (self.suppress_errexit > 0) as _;
            let ((st, _), _) = qcore::signals::nested(|| {
                let r = sub.run(&cmds[0]);
                sub.finish(r)
            });
            drop(sub);
            at_once = Some(st);
            prev_read = Some(Fd::data(std::mem::take(&mut *buf.lock().unwrap())));
        }
        for (i, cmd) in cmds.iter().enumerate().take(n - 1).skip(at_once.is_some() as usize) {
            let (r, w) = match sys::pipe(65536) {
                Ok(p) => p,
                Err(e) => {
                    self.error(format!("pipe: {e}"));
                    return Ok(1);
                }
            };
            let wfd = Fd::from_handle(w);
            let mut sub = self.subshell();
            if let Some(pr) = prev_read.take() {
                sub.fds.set(0, Some(pr));
                sub.own_stdin = true;
                sub.is_stage = matches!(cmd, Node::Subshell { .. });
            }
            if stderr_pipe.get(i).copied().unwrap_or(false) {
                sub.fds.set(2, Some(wfd.clone()));
            }
            sub.fds.set(1, Some(wfd));
            sub.suppress_errexit = (self.suppress_errexit > 0) as _;
            let cmd = cmd.clone();
            let view = qcore::signals::view();
            let h = qcore::pool::spawn(move || {
                qcore::signals::set_view(view);
                super::io::broken_pipe();
                let r = sub.run(&cmd);
                let (st, _) = sub.finish(r);
                drop(sub);
                flush_pending_io();
                st
            })
            .expect("thread spawn");
            threads.push(h);
            prev_read = Some(Fd::from_handle(r));
        }
        // Last stage in the current shell (lastpipe semantics).
        let saved0 = self.fds.get(0).cloned();
        self.fds.set(0, prev_read.take());
        let mut handled = None;
        let is_stage = matches!(cmds[n - 1], Node::Subshell { .. });
        let last = if self.opts.lastpipe {
            let before = std::mem::replace(&mut self.own_stdin, true);
            self.is_stage = is_stage;
            self.suppress_errexit += 1;
            let r = self.run(&cmds[n - 1]);
            self.suppress_errexit -= 1;
            self.own_stdin = before;
            r
        } else {
            let mut sub = self.subshell();
            sub.own_stdin = true;
            sub.is_stage = is_stage;
            let ((st, _), h) = qcore::signals::nested(|| {
                let r = sub.run(&cmds[n - 1]);
                sub.finish(r)
            });
            handled = Some(h);
            Ok(st)
        };
        self.fds.set(0, saved0);
        // A stage that panicked (a qpsh bug, already reported): status 70.
        let mut statuses: Vec<i32> = at_once.into_iter().chain(threads.into_iter().map(|h| h.join().unwrap_or(70))).collect();
        let last_st = match last {
            Ok(s) => s,
            Err(Ctl::Interrupt) => return Err(Ctl::Interrupt),
            Err(e) => return Err(e),
        };
        statuses.push(last_st);
        if let Some(h) = handled {
            let died = statuses.contains(&130);
            self.status = last_st;
            self.after_child(h, died)?;
        }
        let st = if self.opts.pipefail {
            statuses.iter().rev().find(|&&s| s != 0).copied().unwrap_or(0)
        } else {
            last_st
        };
        self.pipestatus = statuses;
        Ok(st)
    }

    /// `coproc NAME command`: a background job with pipes to and from it,
    /// whose ends here are NAME[0] (to read) and NAME[1] (to write).
    fn run_coproc(&mut self, name: &Word, body: &Node) -> R {
        let name = self.expand_word_str(name)?;
        if !is_name(&name) {
            self.error(format!("`{name}': not a valid identifier"));
            return Ok(1);
        }
        let (its_in, our_out, our_in, its_out) = match (sys::pipe(65536), sys::pipe(65536)) {
            (Ok((r, w)), Ok((r2, w2))) => (r, w, r2, w2),
            (Err(e), _) | (_, Err(e)) => {
                self.error(format!("pipe: {e}"));
                return Ok(1);
            }
        };
        self.run_background(body, Some((Fd::from_handle(its_in), Fd::from_handle(its_out))));
        let pid = self.last_bg.unwrap_or(0);
        let free = |sh: &Shell, from: usize| (3..=from).rev().find(|&n| sh.fds.get(n).is_none()).unwrap_or(from);
        let r = free(self, 63);
        self.fds.set(r, Some(Fd::from_handle(our_in)));
        let w = free(self, 60);
        self.fds.set(w, Some(Fd::from_handle(our_out)));
        self.coprocs.push(Coproc { name: name.clone(), pid, fds: [r, w] });
        let set = self.set_array(&name, vec![r.to_string(), w.to_string()]).and_then(|()| self.set(&format!("{name}_PID"), pid.to_string()));
        if let Err(e) = set {
            self.error(e);
            return Ok(1);
        }
        Ok(0)
    }

    /// A job ended and was waited for. For a coprocess that is the end of its
    /// variables (bash), unless there is output that wasn't read yet.
    fn coproc_ended(&mut self, pid: u32) {
        let Some(i) = self.coprocs.iter().position(|c| c.pid == pid) else { return };
        let Coproc { name, fds, .. } = &self.coprocs[i];
        let (name, fds) = (name.clone(), *fds);
        self.fds.set(fds[1], None);
        if let Some(Fd::Handle(h)) = self.fds.get(fds[0]) {
            if sys::pipe_available(h.raw()).is_some_and(|n| n > 0) {
                return;
            }
        }
        self.fds.set(fds[0], None);
        self.coprocs.remove(i);
        for v in [name.clone(), format!("{name}_PID")] {
            if let Err(e) = self.unset_scoped(&v) {
                self.error(e);
            }
        }
    }

    /// After a `wait` for everything.
    pub fn coprocs_ended(&mut self) {
        for pid in self.coprocs.iter().map(|c| c.pid).collect::<Vec<_>>() {
            self.coproc_ended(pid);
        }
    }

    /// `n>&-`. A coprocess's array shows -1 for it then.
    fn close_fd(&mut self, n: usize) {
        self.fds.set(n, None);
        if let Some((name, i)) = self.coprocs.iter().find_map(|c| Some((c.name.clone(), c.fds.iter().position(|&f| f == n)?))) {
            let _ = self.set_elem(&name, &i.to_string(), "-1".into(), false);
        }
    }

    /// `ends`: the pipes that a coprocess gets as its input and output.
    fn run_background(&mut self, node: &Node, ends: Option<(Fd, Fd)>) -> i32 {
        // A subshell's `kill $$` must be able to stop this shell's
        // foreground command.
        if self.subshell == 0 {
            self.top_sig.listen();
        }
        let mut sub = self.subshell();
        let sub_pid = sub.own_pid();
        sub.starts_job = true;
        // Its copy would keep a coprocess waiting for more input.
        for c in std::mem::take(&mut sub.coprocs) {
            sub.fds.set(c.fds[1], None);
        }
        if let Some((r, w)) = ends {
            sub.fds.set(0, Some(r));
            sub.fds.set(1, Some(w));
        } else if !self.interactive && !self.own_stdin {
            // It can't read what the script reads. (A pipe or a file that was
            // given to the commands around it is for it as well.)
            sub.fds.set(0, Some(Fd::Null));
        }
        let cmdtext = super::print::job(node);
        // Simple external command: spawn directly so $! is a real PID.
        if let Node::Simple { assigns, words, redirs, .. } = node {
            if assigns.is_empty() && !words.is_empty() {
                if let Ok(argv) = sub.expand_words(words) {
                    if !argv.is_empty() {
                        let what = sub.resolve(&argv[0]);
                        // (A script runs in here: see new_child.)
                        sub.is_job = matches!(what, Resolved::External(_) | Resolved::Builtin(_));
                        if let Resolved::External(path) = what {
                            if sub.apply_redirs(redirs).is_ok() {
                                if let Ok(child) = sub.spawn_external(&path, &argv) {
                                    let pid = child.pid;
                                    self.add_job(pid, cmdtext, JobKind::Proc(Arc::new(child)));
                                    self.last_bg = Some(pid);
                                    return 0;
                                }
                            }
                        }
                    }
                }
            }
        }
        sub.starts_job = false;
        let node = node.clone();
        let signal = Arc::new(qcore::signals::Signal::new());
        let view = qcore::signals::view().background(signal.clone(), self.interactive || self.opts.monitor);
        let h = std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(move || {
                qcore::signals::set_view(view);
                // `( ... ) &` is one subshell, not one in another.
                let r = match &node {
                    Node::Subshell { body, redirs } => {
                        sub.own_stdin = false;
                        sub.with_redirs(redirs, |s| s.run(body))
                    }
                    n => sub.run(n),
                };
                let (st, _) = sub.finish(r);
                drop(sub);
                flush_pending_io();
                st
            })
            .expect("thread spawn");
        let pid = sub_pid;
        self.add_job(pid, cmdtext, JobKind::Thread(Some(h), signal));
        self.last_bg = Some(pid);
        0
    }

    /// A process substitution: `wait $!` finds it, `jobs` doesn't.
    pub(super) fn add_procsub(&mut self, pid: u32, kind: JobKind) {
        let owner = PROCSUB | self.shell_id;
        let mut jobs = global().jobs.lock().unwrap();
        jobs.retain_mut(|j| j.owner != owner || j.poll().is_none());
        jobs.push(Job { id: 0, pid, owner, cmd: String::new(), kind, status: None, reported: true, controlled: false });
        self.last_bg = Some(pid);
    }

    fn add_job(&mut self, pid: u32, cmd: String, kind: JobKind) {
        self.started_jobs = true;
        let mut jobs = global().jobs.lock().unwrap();
        // Disowned jobs that have ended.
        jobs.retain_mut(|j| j.owner != 0 || j.poll().is_none());
        let owner = self.shell_id;
        let id = jobs.iter().filter(|j| j.owner == owner).map(|j| j.id).max().unwrap_or(0) + 1;
        if self.interactive {
            let _ = writeln!(self.stderr(), "[{id}] {pid}");
        }
        let controlled = self.interactive || self.opts.monitor;
        jobs.push(Job { id, pid, owner, cmd, kind, status: None, reported: false, controlled });
    }

    // ------------------------------------------------------------ simple commands

    fn run_simple(&mut self, assigns: &[Assign], words: &[Word], redirs: &[Redir], line: u32) -> R {
        self.lineno = line;
        if crate::status::active() {
            crate::status::at(self, line);
        }
        // set -k: assignments behind the command count as well.
        if self.opts.keyword && words.len() > 1 {
            let (mut set, mut rest) = (assigns.to_vec(), vec![words[0].clone()]);
            for w in &words[1..] {
                match Parser::late_assignment(w, line) {
                    Some(a) => set.push(a),
                    None => rest.push(w.clone()),
                }
            }
            if rest.len() < words.len() {
                return self.run_simple(&set, &rest, redirs, line);
            }
        }
        self.cmdsub_status = None;
        self.refresh_libraries();
        // Declaration builtins with array literals: `local a=(x y)`.
        if words.iter().any(|w| w.parts.iter().any(|p| matches!(p, WordPart::ArrayLit(_)))) {
            // For these two it is text: `let a=(5 + 3)`, `eval a=(x y)`.
            let cmd = words[0].as_plain().unwrap_or_default();
            if cmd == "let" || cmd == "eval" {
                let text = |w: &Word| -> Word {
                    if !w.parts.iter().any(|p| matches!(p, WordPart::ArrayLit(_))) {
                        return w.clone();
                    }
                    let t = super::print::word(w);
                    let parts = match Parser::parse_arith_word(&t, line) {
                        Ok(a) if cmd == "let" => vec![WordPart::DQuoted(a.parts)],
                        _ => vec![WordPart::Quoted(t)],
                    };
                    Word { raw: None, parts }
                };
                let words: Vec<Word> = words.iter().map(text).collect();
                return self.run_simple(assigns, &words, redirs, line);
            }
            return self.run_decl_arrays(assigns, words, redirs, line);
        }
        let argv = self.expand_words(words)?;
        // `exec` with only redirections makes them permanent.
        // (So does `command exec`.)
        let only = |a: &[String]| matches!(a, [e] if e == "exec") || matches!(a, [e, d] if e == "exec" && d == "--");
        if !redirs.is_empty() && (only(&argv) && !matches!(self.resolve("exec"), Resolved::Function(_)) || argv.first().is_some_and(|a| matches!(a.as_str(), "command" | "builtin")) && only(&argv[1..])) {
            // A failed redirection fails exec (status 1); only POSIX mode
            // ends the shell, as for a special builtin.
            return match self.apply_redirs(redirs) {
                Ok(()) => {
                    self.holds_procsub |= redirs.iter().any(|r| r.target.parts.iter().any(|p| matches!(p, WordPart::ProcSub(..))));
                    Ok(0)
                }
                Err(s) => {
                    if let Some(c) = self.redir_ctl.take() {
                        return Err(c);
                    }
                    if self.interactive || self.subshell > 0 || !self.opts.posix {
                        Ok(s)
                    } else {
                        Err(Ctl::Error(s))
                    }
                }
            };
        }
        if argv.is_empty() {
            for a in assigns {
                if self.opts.xtrace {
                    self.trace_assign = matches!(a.value, AssignValue::Scalar(_));
                    if !self.trace_assign {
                        self.trace(&super::print::assign(a));
                    }
                }
                let done = self.do_assign(a);
                self.trace_assign = false;
                if let Err(e) = done {
                    if let Some(msg) = e {
                        self.error(msg);
                    }
                    if let Some(c) = self.assign_fatal.take() {
                        return Err(c);
                    }
                    return if self.interactive { Ok(1) } else { Err(self.soft_err()) };
                }
            }
            if !redirs.is_empty() {
                let saved = self.fds.clone();
                let r = self.apply_redirs(redirs);
                self.fds = saved;
                if let Err(s) = r {
                    return match self.redir_ctl.take() {
                        Some(c) => Err(c),
                        None => self.check_errexit(s),
                    };
                }
            }
            let st = self.cmdsub_status.take().unwrap_or(0);
            return self.check_errexit(st);
        }
        let mut traced = Vec::new();
        if self.opts.xtrace {
            // Each value is expanded here once, for the command as well.
            // (With the ones before it: a=1 b=$a.)
            let mut set = assigns.to_vec();
            let mut saved = Vec::new();
            for a in &mut set {
                if let AssignValue::Scalar(w) = &mut a.value {
                    let v = match self.expand_word_str(w) {
                        Ok(v) => v,
                        Err(c) => {
                            self.restore_vars(saved);
                            return Err(c);
                        }
                    };
                    if assigns.len() > 1 {
                        saved.push((a.name.clone(), self.vars.get(&a.name).cloned()));
                        let _ = self.set(&a.name, v.clone());
                    }
                    self.trace(&format!("{}{}={}", a.name, if a.append { "+" } else { "" }, if v.is_empty() { String::new() } else { quote_for_trace(&v) }));
                    *w = Word { raw: None, parts: vec![WordPart::Quoted(v)] };
                }
            }
            self.restore_vars(saved);
            let args: Vec<String> = argv.iter().map(|a| quote_for_trace(a)).collect();
            self.trace(&args.join(" "));
            traced = set;
        }
        let assigns = if self.opts.xtrace && !assigns.is_empty() { &traced } else { assigns };
        let st = self.exec_argv(&argv, assigns, redirs)?;
        if let Some(l) = argv.last() {
            self.last_arg.clone_from(l);
        }
        self.status = st;
        self.pipestatus.clear();
        self.pipestatus.push(st);
        self.check_errexit(st)
    }

    /// Perform an assignment. Err(None) = error already reported.
    /// `declare/local/export/readonly/typeset NAME=(...)`: run the builtin
    /// with just the names, then assign the arrays (readonly: before).
    fn run_decl_arrays(&mut self, assigns: &[Assign], words: &[Word], redirs: &[Redir], line: u32) -> R {
        // `local a=(1 2) b=("${a[@]}") c=$x`: from left to right, but each array
        // is there at once and the others are set after all of them.
        let options = words.iter().skip(1).take_while(|w| w.as_plain().is_some_and(|p| p.starts_with(['-', '+']))).count() + 1;
        // (One array with nothing behind it that may use it: all at once.)
        let is_array = |w: &Word| w.parts.iter().any(|p| matches!(p, WordPart::ArrayLit(_)));
        let quick = options == 1 && assigns.is_empty() && redirs.is_empty() && self.only_local(&words[0]);
        if quick {
            // (The command's own status is of the names that are no arrays.)
            let (mut st, mut argv) = (0, vec![words[0].as_plain().unwrap_or_default()]);
            for w in &words[1..] {
                if !is_array(w) {
                    argv.extend(self.expand_words(std::slice::from_ref(w))?);
                } else if !self.local_array(w)? {
                    st = st.max(self.decl_arrays(assigns, &[words[0].clone(), w.clone()], redirs, line)?);
                }
            }
            if argv.len() > 1 {
                st = st.max(super::builtins::declare_impl(self, &argv, true)?);
                self.last_arg = argv.pop().unwrap_or_default();
            }
            return Ok(st);
        }
        self.decl_arrays(assigns, words, redirs, line)
    }

    /// The same with all that `declare` can do.
    fn decl_arrays(&mut self, assigns: &[Assign], words: &[Word], redirs: &[Redir], line: u32) -> R {
        let options = words.iter().skip(1).take_while(|w| w.as_plain().is_some_and(|p| p.starts_with(['-', '+']))).count() + 1;
        let is_array = |w: &Word| w.parts.iter().any(|p| matches!(p, WordPart::ArrayLit(_)));
        let simple = words.iter().skip(options).skip_while(|w| !is_array(w)).skip(1).all(|w| w.as_plain().is_some());
        if words.len() > options + 1 && redirs.is_empty() && !simple {
            let (options, names) = words.split_at(options);
            let (mut st, mut others) = (0, options.to_vec());
            for w in names {
                if is_array(w) {
                    let one: Vec<Word> = options.iter().chain([w]).cloned().collect();
                    st = st.max(self.run_simple(assigns, &one, redirs, line)?);
                } else {
                    others.extend(self.expand_words(std::slice::from_ref(w))?.into_iter().map(|t| Word { raw: None, parts: vec![WordPart::Quoted(t)] }));
                }
            }
            if others.len() > options.len() {
                st = st.max(self.run_simple(assigns, &others, redirs, line)?);
            }
            return Ok(st);
        }
        let mut plain: Vec<Word> = Vec::with_capacity(words.len());
        let mut arrays: Vec<Assign> = Vec::new();
        for w in words {
            let lit = w.parts.iter().position(|p| matches!(p, WordPart::ArrayLit(_)));
            match (lit, w.parts.first()) {
                (Some(i), Some(WordPart::Lit(head))) if i == 1 => {
                    let (name, append) = match head.strip_suffix("+=") {
                        Some(n) => (n.to_string(), true),
                        None => (head.trim_end_matches('=').to_string(), false),
                    };
                    if let WordPart::ArrayLit(elems) = &w.parts[1] {
                        arrays.push(Assign { raw: None, name: name.clone(), index: None, append, value: AssignValue::Array(elems.clone()) });
                    }
                    plain.push(Word { raw: None, parts: vec![WordPart::Lit(name)] });
                }
                _ => plain.push(w.clone()),
            }
        }
        let cmd = plain.first().and_then(|w| w.as_plain()).unwrap_or_default();
        let before = cmd == "readonly";
        // An array can't be a reference: said, and it is just an array.
        let mut refs = false;
        for w in plain.iter_mut().skip(1) {
            let Some(p) = w.as_plain().filter(|p| p.starts_with('-') && p.len() > 1 && p != "--" && cmd != "readonly" && cmd != "export") else { break };
            if p.contains('n') {
                refs = true;
                let rest: String = p.chars().filter(|&c| c != 'n').collect();
                *w = Word::lit(if rest == "-" { "-a" } else { &rest });
            }
        }
        // `local a=("${a[@]}" x)`: the one before is meant.
        if matches!(cmd.as_str(), "local" | "declare" | "typeset") {
            let assoc = plain.iter().skip(1).map_while(|w| w.as_plain().filter(|p| p.starts_with('-') && p != "--")).any(|p| p.contains('A'));
            for a in &mut arrays {
                let assoc = assoc || matches!(self.var(&a.name).and_then(|v| v.value.as_ref()), Some(Value::Assoc(_)));
                if let AssignValue::Array(elems) = &mut a.value {
                    *elems = self.expand_elems(elems, assoc)?;
                }
            }
        }
        for a in arrays.iter().filter(|_| refs) {
            self.lineno = line;
            self.error(format!("{cmd}: {}: reference variable cannot be an array", a.name));
        }
        // declare/local/typeset -r NAME=(...): declare without -r, assign
        // the arrays, then make them readonly.
        let mut make_ro = false;
        if !before {
            let mut kept = Vec::with_capacity(plain.len());
            for (i, w) in plain.into_iter().enumerate() {
                match w.as_plain() {
                    Some(p) if i > 0 && p.starts_with('-') && p.len() > 1 && p != "--" && p.contains('r') => {
                        make_ro = true;
                        let rest: String = p.chars().filter(|&c| c != 'r').collect();
                        if rest != "-" {
                            kept.push(Word::lit(&rest));
                        }
                    }
                    _ => kept.push(w),
                }
            }
            plain = kept;
        }
        if before {
            let assoc = plain.iter().skip(1).map_while(|w| w.as_plain().filter(|p| p.starts_with('-') && p != "--")).any(|p| p.contains('A'));
            for a in arrays.iter().filter(|_| assoc) {
                let v = Arc::make_mut(&mut self.vars).entry(a.name.clone()).or_insert(Var::none());
                if v.value.is_none() {
                    v.value = Some(Value::Assoc(Default::default()));
                }
            }
            for a in &arrays {
                if let Err(e) = self.do_assign(a) {
                    if let Some(c) = self.assign_fatal.take() {
                        return Err(c);
                    }
                    if let Some(m) = e {
                        self.error(m);
                        return Ok(1);
                    }
                }
            }
        }
        if self.opts.xtrace {
            for a in &arrays {
                if let AssignValue::Array(elems) = &a.value {
                    let quoted = |w: &Word| w.as_plain().map_or_else(|| super::print::word(w), |t| format!("'{t}'"));
                    let text: Vec<String> = elems.iter().map(|el| el.key.as_ref().map_or(String::new(), |k| format!("[{}]=", super::print::word(k))) + &quoted(&el.value)).collect();
                    self.trace(&format!("{}{}=({})", a.name, if a.append { "+" } else { "" }, text.join(" ")));
                }
            }
        }
        let st = self.run_simple(assigns, &plain, redirs, line)?;
        let global = !self.locals.is_empty() && plain.iter().skip(1).map_while(|w| w.as_plain().filter(|p| p.starts_with('-'))).any(|p| p.contains('g'));
        if !before && st == 0 {
            for a in &arrays {
                if let Err(e) = if global { self.at_global(|sh| sh.do_assign(a)) } else { self.do_assign(a) } {
                    if let Some(c) = self.assign_fatal.take() {
                        return Err(c);
                    }
                    if let Some(m) = e {
                        self.error(m);
                        return Ok(1);
                    }
                }
            }
        }
        if make_ro {
            let vars = Arc::make_mut(&mut self.vars);
            for a in &arrays {
                if let Some(v) = vars.get_mut(&a.name) {
                    v.readonly = true;
                }
            }
        }
        Ok(st)
    }

    /// Is this command `local` (or `declare` in a function), with nothing set that
    /// asks for more than making a variable?
    fn only_local(&self, cmd: &Word) -> bool {
        let o = &self.opts;
        !self.locals.is_empty()
            && !(o.xtrace || o.allexport || o.localvar_inherit || self.namerefs)
            && self.temps.is_empty()
            && matches!(&cmd.parts[..], [WordPart::Lit(c)] if matches!(c.as_str(), "local" | "declare" | "typeset") && !self.funcs.contains_key(c.as_str()))
    }

    /// `local a=(x "$y")` the short way, which most of them can go: a new local
    /// variable, and only words in it. False if it isn't one of those; nothing
    /// was done then.
    fn local_array(&mut self, w: &Word) -> Result<bool, Ctl> {
        let [WordPart::Lit(head), WordPart::ArrayLit(elems)] = &w.parts[..] else { return Ok(false) };
        let Some(name) = head.strip_suffix('=').filter(|n| super::parser::is_name(n)) else { return Ok(false) };
        let taken = self.locals.last().is_none_or(|f| f.iter().any(|(n, _)| n == name)) || self.vars.get(name).is_some_and(|v| v.readonly);
        if taken || elems.iter().any(|e| e.key.is_some()) {
            return Ok(false);
        }
        // (The words may use the variable of that name outside.)
        let mut list = std::collections::BTreeMap::new();
        for e in elems {
            if let [WordPart::Lit(s)] = &e.value.parts[..] {
                if !s.contains(['*', '?', '[', '{', '~']) {
                    list.insert(list.len() as i64, s.clone());
                    continue;
                }
            }
            for s in self.expand_words(std::slice::from_ref(&e.value))? {
                list.insert(list.len() as i64, s);
            }
        }
        if super::builtins::make_local(self, name, false).is_err() {
            return Ok(false);
        }
        if let Some(v) = Arc::make_mut(&mut self.vars).get_mut(name) {
            v.value = Some(Value::Arr(list));
        }
        self.last_arg.clear();
        self.last_arg.push_str(name);
        Ok(true)
    }

    /// The words in `(...)` as what they stand for.
    fn expand_elems(&mut self, elems: &[ArrayElem], assoc: bool) -> Result<Vec<ArrayElem>, Ctl> {
        let known = |s: String| Word { raw: None, parts: if s.is_empty() { vec![WordPart::DQuoted(Vec::new())] } else { vec![WordPart::Quoted(s)] } };
        let simple = |w: &Word| w.parts.iter().all(|p| matches!(p, WordPart::Lit(s) if !s.contains(['*', '?', '[', '{', '~'])) || matches!(p, WordPart::Quoted(_)));
        let mut out = Vec::with_capacity(elems.len());
        for el in elems {
            if simple(&el.value) && el.key.as_ref().is_none_or(simple) || el.key.is_some() && super::expand::has_braces(&el.value) {
                out.push(el.clone());
            } else if let Some(k) = &el.key {
                let key = if simple(k) { k.clone() } else { known(self.expand_word_str(k)?) };
                out.push(ArrayElem { key: Some(key), value: known(self.expand_word_str(&el.value)?), append: el.append });
            } else {
                let words = if assoc { vec![self.expand_word_str(&el.value)?] } else { self.expand_words(std::slice::from_ref(&el.value))? };
                out.extend(words.into_iter().map(|w| ArrayElem { key: None, value: known(w), append: false }));
            }
        }
        Ok(out)
    }

    /// An expansion error in an assignment: fatal ones (set -u, ${x?},
    /// interrupt) are kept for the caller, which ends the shell with them.
    fn assign_err(&mut self, c: Ctl) -> Option<String> {
        if matches!(c, Ctl::Error(_) | Ctl::Exit(_) | Ctl::Interrupt) {
            self.assign_fatal = Some(c);
        }
        None
    }

    pub fn do_assign(&mut self, a: &Assign) -> Result<(), Option<String>> {
        // An assigned array is no longer just declared.
        if matches!(a.value, AssignValue::Array(_)) {
            if let Some(v) = Arc::make_mut(&mut self.vars).get_mut(&a.name) {
                v.declared_only = false;
            }
        }
        // Through a nameref to the variable it names.
        match self.follow(&a.name) {
            Some(Ref::To(t)) if !t.contains('[') => {
                if t.starts_with(HIDDEN) {
                    self.warn_circle(&a.name);
                }
                let mut a2 = a.clone();
                a2.name = t;
                return self.do_assign(&a2);
            }
            // (An element: only a value can go there.)
            Some(Ref::To(t)) => {
                let (AssignValue::Scalar(w), None) = (&a.value, &a.index) else {
                    return Err(Some(format!("`{t}': not a valid identifier")));
                };
                let v = self.expand_word_str(w).map_err(|c| self.assign_err(c))?;
                return self.set_ref_elem(&a.name, &t, v, a.append).map_err(Some);
            }
            _ => {}
        }
        match &a.value {
            AssignValue::Scalar(w) => {
                let v = self.expand_word_str(w).map_err(|c| self.assign_err(c))?;
                if std::mem::take(&mut self.trace_assign) {
                    let index = a.index.as_ref().map(|w| format!("[{}]", super::print::word(w))).unwrap_or_default();
                    let v = if v.is_empty() { v.clone() } else { quote_for_trace(&v) };
                    self.trace(&format!("{}{index}{}={v}", a.name, if a.append { "+" } else { "" }));
                }
                let r = match &a.index {
                    Some(iw) => {
                        let k = self.expand_word_str(iw).map_err(|c| self.assign_err(c))?;
                        let assoc = matches!(self.var(&a.name).and_then(|v| v.value.as_ref()), Some(Value::Assoc(_)));
                        if ((k == "*" || k == "@") && !assoc) || (k.is_empty() && (assoc || iw.parts.is_empty())) {
                            return Err(Some(format!("{}[{}]: bad array subscript", a.name, super::print::word(iw))));
                        }
                        self.set_elem(&a.name, &k, v, a.append)
                    }
                    None => {
                        if a.append { self.append(&a.name, v) } else { self.set(&a.name, v) }
                    }
                };
                r.map_err(Some)
            }
            AssignValue::Array(elems) => {
                if let Some(iw) = &a.index {
                    let k = self.expand_word_str(iw).map_err(|c| self.assign_err(c))?;
                    return Err(Some(format!("{}[{k}]: cannot assign list to array member", a.name)));
                }
                let is_assoc = matches!(self.var(&a.name).and_then(|v| v.value.as_ref()), Some(Value::Assoc(_)));
                // Expand every element first: `a=(0 "${a[@]}")` reads the
                // old array.
                let mut items: Vec<(Option<String>, Vec<String>, bool)> = Vec::with_capacity(elems.len());
                for el in elems {
                    match &el.key {
                        // (With braces it is an ordinary word.)
                        Some(kw) if !is_assoc && super::expand::has_braces(&el.value) && super::expand::brace_expand(&el.value).len() > 1 => {
                            let mut parts = vec![WordPart::Lit("[".into())];
                            parts.extend(kw.parts.iter().cloned());
                            parts.push(WordPart::Lit(if el.append { "]+=" } else { "]=" }.into()));
                            parts.extend(el.value.parts.iter().cloned());
                            items.push((None, self.expand_words(&[Word { raw: None, parts }]).map_err(|c| self.assign_err(c))?, false));
                        }
                        Some(kw) => {
                            let key = self.expand_word_str(kw).map_err(|c| self.assign_err(c))?;
                            let val = self.expand_word_str(&el.value).map_err(|c| self.assign_err(c))?;
                            let what = if key.is_empty() && (is_assoc || kw.parts.is_empty()) {
                                "bad array subscript"
                            } else if matches!(key.as_str(), "*" | "@") && !is_assoc {
                                "cannot assign to non-numeric index"
                            } else {
                                ""
                            };
                            if !what.is_empty() {
                                self.error(format!("[{}]={}: {what}", super::print::word(kw), super::print::word(&el.value)));
                                continue;
                            }
                            items.push((Some(key), vec![val], el.append));
                        }
                        // (Keys and values of an associative one stay whole.)
                        None if is_assoc => items.push((None, vec![self.expand_word_str(&el.value).map_err(|c| self.assign_err(c))?], false)),
                        None => match el.value.parts.as_slice() {
                            [WordPart::Quoted(s)] => items.push((None, vec![s.clone()], false)),
                            _ => items.push((None, self.expand_words(std::slice::from_ref(&el.value)).map_err(|c| self.assign_err(c))?, false)),
                        },
                    }
                }
                if !a.append {
                    if is_assoc {
                        let vars = Arc::make_mut(&mut self.vars);
                        if let Some(v) = vars.get_mut(&a.name) {
                            v.value = Some(Value::Assoc(Default::default()));
                        }
                    } else {
                        self.set_array(&a.name, Vec::new()).map_err(Some)?;
                    }
                } else if let Some(cur) = match self.var(&a.name).and_then(|v| v.value.as_ref()) {
                    Some(Value::Str(s)) => Some(s.clone()),
                    _ => None,
                } {
                    // s+=(x y) on a string keeps it as element 0 (looked at
                    // without copying an array: a+=(x) in a loop).
                    self.set_array(&a.name, vec![cur]).map_err(Some)?;
                }
                // An associative literal of plain words is key/value pairs
                // (bash 5.1); mixed with [k]=v, the plain words are ignored.
                if is_assoc {
                    let all_plain = items.iter().all(|(k, _, _)| k.is_none());
                    let words: Vec<String> = items.iter().filter(|(k, _, _)| k.is_none()).flat_map(|(_, v, _)| v.clone()).collect();
                    items.retain(|(k, _, _)| k.is_some());
                    if !all_plain {
                        for w in &words {
                            self.error(format!("{}: {w}: must use subscript when assigning associative array", a.name));
                        }
                    }
                    if all_plain {
                        for pair in words.chunks(2) {
                            if pair[0].is_empty() {
                                self.error("\"\": bad array subscript");
                                continue;
                            }
                            items.push((Some(pair[0].clone()), vec![pair.get(1).cloned().unwrap_or_default()], false));
                        }
                    }
                }
                let mut next: i64 = match self.var(&a.name).and_then(|v| v.value.as_ref()) {
                    Some(Value::Arr(m)) => m.keys().next_back().map(|k| k.saturating_add(1)).unwrap_or(0),
                    _ => 0,
                };
                for (k, vals, append) in items {
                    match k {
                        Some(mut key) => {
                            // (Worked out once: [i++]=x.)
                            if !is_assoc && !key.trim().is_empty() {
                                let mut n = self.arith(&key).map_err(Some)?;
                                if n < 0 {
                                    n += match self.var(&a.name).and_then(|v| v.value.as_ref()) {
                                        Some(Value::Arr(m)) => m.keys().next_back().map(|k| k.saturating_add(1)).unwrap_or(0),
                                        _ => 0,
                                    };
                                }
                                if n < 0 {
                                    self.error(format!("[{key}]={}: bad array subscript", vals.concat()));
                                    continue;
                                }
                                next = n + 1;
                                key = n.to_string();
                            }
                            let val = vals.into_iter().next().unwrap_or_default();
                            self.set_elem(&a.name, &key, val, append).map_err(Some)?;
                        }
                        None => {
                            for v in vals {
                                self.set_elem(&a.name, &next.to_string(), v, false).map_err(Some)?;
                                next += 1;
                            }
                        }
                    }
                }
                Ok(())
            }
        }
    }

    pub fn resolve(&mut self, name: &str) -> Resolved {
        lookup::resolve(self, name)
    }

    /// `set -r`, which nothing takes back.
    pub fn restrict(&mut self) {
        self.opts.restricted = true;
        for n in ["PATH", "SHELL", "HISTFILE", "ENV", "BASH_ENV"] {
            let v = Arc::make_mut(&mut self.vars).entry(n.to_string()).or_insert(Var::none());
            v.readonly = true;
        }
    }

    /// Execute an expanded argv with prefix assignments and redirections.
    pub fn exec_argv(&mut self, argv: &[String], assigns: &[Assign], redirs: &[Redir]) -> R {
        if self.opts.restricted && argv.first().is_some_and(|a| a.contains(['/', '\\'])) {
            self.error(format!("{}: restricted: cannot specify `/' in command names", argv[0]));
            return Ok(1);
        }
        let name = argv[0].as_str();
        let resolved = self.resolve(name);
        // PATH=dir:$PATH cmd: cmd is looked up in that PATH.
        if assigns.iter().any(|a| a.name == "PATH") && !matches!(resolved, Resolved::Special(_) | Resolved::Function(_) | Resolved::Builtin(_)) {
            return self.with_temp_assigns(assigns, |sh| sh.exec_argv(argv, &[], redirs));
        }
        match resolved {
            // bash: assignments before a special builtin last for that
            // command and reach the program `exec` starts; in POSIX mode
            // they stay afterwards (and stay exported).
            Resolved::Special(f) if !self.opts.posix => self.with_env(assigns, redirs, |sh| sh.run_builtin(f, argv)),
            Resolved::Special(f) => {
                for a in assigns {
                    if let Err(e) = self.do_assign(a) {
                        if let Some(m) = e {
                            self.error(m);
                        }
                        if let Some(c) = self.assign_fatal.take() {
                            return Err(c);
                        }
                        return if self.interactive { Ok(1) } else { Err(Ctl::Error(1)) };
                    }
                    if self.vars.contains_key(&a.name) {
                        self.export(&a.name);
                    }
                }
                self.cmd_redirs(redirs, |sh| f(sh, argv))
            }
            Resolved::Function(body) => {
                if assigns.is_empty() {
                    return self.cmd_redirs(redirs, |sh| sh.call_function(name, &body, argv));
                }
                self.with_temp_scope(assigns, true, |sh| sh.cmd_redirs(redirs, |sh| sh.call_function(name, &body, argv)))
            }
            Resolved::Builtin(f) => self.with_env(assigns, redirs, |sh| sh.run_builtin(f, argv)),
            // (What fails before a program starts fails in its process.)
            Resolved::Applet(f, canon) => {
                let r = self.with_env(assigns, redirs, |sh| Ok(crate::host::run_applet(sh, f, canon, argv)));
                if std::mem::take(&mut self.redir_failed) { Ok(1) } else { r }
            }
            Resolved::External(path) => {
                let r = self.with_env(assigns, redirs, |sh| Ok(sh.run_external(&path, argv)));
                if std::mem::take(&mut self.redir_failed) { Ok(1) } else { r }
            }
            Resolved::NotFound if crate::envimport::auto_import(self, name, None) => self.exec_argv(argv, assigns, redirs),
            Resolved::NotFound => self.with_env(assigns, redirs, |sh| {
                if name.contains('/') || (name.contains('\\') && name != "\\") {
                    sh.error(format!("{name}: No such file or directory"));
                } else {
                    sh.error(format!("{name}: command not found"));
                    if let Some(h) = crate::typed::hint(name).filter(|_| sh.fds.get(2).is_some_and(|f| f.is_console()) || sh.opts.invoked == Some('c')) {
                        let _ = writeln!(sh.stderr(), "qpsh: {h}");
                    }
                }
                Ok(127)
            }),
        }
    }

    /// Run `f` with a command's assignments and redirections. What the
    /// redirections expand doesn't see the assignments, whose own commands
    /// write to where the shell does: IFS=: read x <<< $*, a=$(b) c 2> d.
    fn with_env<F: FnOnce(&mut Shell) -> R>(&mut self, assigns: &[Assign], redirs: &[Redir], f: F) -> R {
        if assigns.is_empty() || redirs.is_empty() {
            return self.with_temp_assigns(assigns, |sh| sh.cmd_redirs(redirs, f));
        }
        let before = self.fds.clone();
        self.cmd_redirs(redirs, |sh| {
            let inside = std::mem::replace(&mut sh.fds, before);
            sh.with_temp_assigns(assigns, |sh| {
                sh.fds = inside;
                f(sh)
            })
        })
    }

    /// A built-in command that writes to a pipe nobody reads gets SIGPIPE,
    /// which is the shell's: `while :; do echo x; done | head -1` must end.
    fn run_builtin(&mut self, f: BuiltinFn, argv: &[String]) -> R {
        super::io::broken_pipe();
        let r = f(self, argv);
        if !super::io::broken_pipe() || (self.interactive && self.subshell == 0) {
            return r;
        }
        match self.traps.get("PIPE").cloned() {
            None => return r.and(Err(Ctl::Exit(141))),
            Some(t) if !t.is_empty() => {
                self.run_trap(&t)?;
            }
            _ => {}
        }
        r.map(|_| 1)
    }

    pub fn with_temp_assigns<F: FnOnce(&mut Shell) -> R>(&mut self, assigns: &[Assign], f: F) -> R {
        if assigns.is_empty() {
            return f(self);
        }
        self.with_temp_scope(assigns, false, f)
    }

    /// [`Shell::with_temp_assigns`]; `call`: the command is a function.
    fn with_temp_scope<F: FnOnce(&mut Shell) -> R>(&mut self, assigns: &[Assign], call: bool, f: F) -> R {
        let mut saved: Vec<(String, Option<Var>)> = Vec::with_capacity(assigns.len());
        for a in assigns {
            if a.index.is_some() {
                self.error(format!("`{}[{}]': not a valid identifier", a.name, a.index.as_ref().map(super::print::word).unwrap_or_default()));
                continue;
            }
            // (Through a nameref it is that variable which comes back.)
            let name = self.ref_target(&a.name).filter(|t| !t.contains('[')).unwrap_or_else(|| a.name.clone());
            let old = self.vars.get(&name).cloned();
            // A reference without a variable is an ordinary one meanwhile.
            if old.as_ref().is_some_and(|v| v.nameref && v.value.is_none()) {
                Arc::make_mut(&mut self.vars).insert(name.clone(), Var::none());
            }
            saved.push((name, old));
            let r = match &a.value {
                // bash passes an array literal as its text: B=(b b) cmd
                // gives cmd B='(b b)'.
                AssignValue::Array(elems) if a.index.is_none() => {
                    let mut parts = Vec::with_capacity(elems.len());
                    let mut failed = false;
                    for el in elems {
                        let (Ok(v), key) = (self.expand_word_str(&el.value), el.key.as_ref().map(|kw| self.expand_word_str(kw))) else {
                            failed = true;
                            break;
                        };
                        parts.push(match key {
                            Some(Ok(k)) => format!("[{k}]={v}"),
                            _ => v,
                        });
                    }
                    if failed { Err(None) } else { self.set(&a.name, format!("({})", parts.join(" "))).map_err(Some) }
                }
                _ => self.do_assign(a),
            };
            if let Err(e) = r {
                // bash: a readonly variable keeps its value and the command
                // still runs (not in POSIX mode).
                let ro = e.as_deref().is_some_and(|m| m.ends_with(": readonly variable"));
                // An expansion that failed ends the whole line.
                let said = e.is_none();
                if let Some(m) = e {
                    self.error(m);
                }
                if ro && !self.opts.posix {
                    continue;
                }
                self.restore_vars(saved);
                if let Some(c) = self.assign_fatal.take() {
                    return Err(c);
                }
                // (POSIX mode: the rest of what was read with it isn't run.)
                return if said { Err(self.soft_err()) } else { Err(Ctl::CmdFail(1)) };
            }
            self.export(&a.name);
        }
        // CC=gcc ./configure: gcc's libraries, for that command.
        self.refresh_libraries();
        self.temps.push(Temp { depth: self.locals.len(), call, saved });
        let level = self.temps.len();
        let r = f(self);
        if self.ends_in_exit_trap(&r) {
            return r;
        }
        self.temps.truncate(level);
        let saved = self.temps.pop().map(|t| t.saved).unwrap_or_default();
        if saved.iter().any(|(n, _)| matches!(n.as_str(), "CC" | "CXX" | "FC" | organic::toolchain::VAR)) {
            self.organic_stale = true;
        }
        self.restore_vars(saved);
        self.refresh_libraries();
        r
    }

    /// Look the libraries up again if they may be others now.
    #[inline]
    pub fn refresh_libraries(&mut self) {
        if self.organic_stale || self.organic_gen != organic::generation() {
            crate::envimport::organic_refresh(self);
        }
    }

    fn restore_vars(&mut self, saved: Vec<(String, Option<Var>)>) {
        let vars = Arc::make_mut(&mut self.vars);
        for (name, old) in saved.into_iter().rev() {
            match old {
                Some(v) => {
                    vars.insert(name.clone(), v);
                }
                None => {
                    vars.remove(&name);
                }
            }
            if name == "PATH" {
                lookup::path_changed();
            }
        }
        self.env_gen = next_gen();
    }

    /// Run a command line, containing a panic (a qpsh bug): the panic hook
    /// has reported it; the shell gets back the file descriptors, function
    /// and loop state it had, and the command's status is 70.
    pub fn eval_contained(&mut self, src: &str) -> R {
        let fds = self.fds.clone();
        let (positional, depth, loops, frames, names, cur) = (self.positional.clone(), self.func_depth, self.loop_depth, self.locals.len(), self.frames.len(), self.cur_source.clone());
        let temps = self.temps.len();
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.eval_string(src))) {
            Ok(r) => r,
            Err(_) => {
                self.temps.truncate(temps);
                while self.locals.len() > frames {
                    if let Some(frame) = self.locals.pop() {
                        self.restore_vars(frame);
                    }
                }
                self.frames.truncate(names);
                self.cur_source = cur;
                self.fds = fds;
                self.positional = positional;
                self.func_depth = depth;
                self.loop_depth = loops;
                let _ = writeln!(self.stderr(), "qpsh: that command hit an internal error (a qpsh bug; please report it); the shell keeps running");
                Ok(70)
            }
        }
    }

    pub fn call_function(&mut self, name: &str, body: &Arc<Node>, argv: &[String]) -> R {
        // FUNCNEST as in bash; without it 4000 (bash has no limit and
        // crashes).
        let own = self.get("FUNCNEST").and_then(|v| v.trim().parse::<u32>().ok()).filter(|&n| n > 0);
        let limit = own.unwrap_or(4000);
        if self.func_depth >= limit {
            self.error(format!("{name}: maximum function nesting level exceeded ({limit})"));
            return Err(if own.is_some() { self.discard_err() } else { Ctl::Error(1) });
        }
        let call_line = self.lineno;
        let saved_pos = std::mem::replace(&mut self.positional, argv[1..].to_vec());
        let saved_loop = self.loop_depth;
        self.loop_depth = 0;
        self.func_depth += 1;
        self.locals.push(Vec::new());
        let (src, def_line) = self.func_src.get(name).cloned().unwrap_or_else(|| (self.cur_source.clone(), self.lineno));
        self.frames.push(Frame { name: name.to_string(), src: src.clone(), line: self.lineno, func: true, args: if self.opts.extdebug { argv[1..].to_vec() } else { Vec::new() } });
        let saved_src = std::mem::replace(&mut self.cur_source, src);
        // getopts' place inside a cluster (-xyz), kept for the caller when
        // the function makes OPTIND local (bash 4.4+).
        let getopts_saved = (self.getopts_sub, self.vars.get("\u{1}getopts_ind").cloned());
        // Traps a function doesn't inherit: ERR without set -E, RETURN
        // without set -T (bash). Back afterwards unless it set its own.
        let (hidden_err, hidden_ret) = if self.traps.is_empty() {
            (None, None)
        } else {
            (if self.opts.errtrace { None } else { self.take_trap("ERR") }, if self.opts.functrace { None } else { self.take_trap("RETURN") })
        };
        let hidden_dbg = if !self.traps.is_empty() && !self.opts.functrace { self.take_trap("DEBUG") } else { None };
        // bash runs an inherited DEBUG trap once on entry, at the line
        // where the function was defined ($BASH_COMMAND is still the call).
        if !self.in_debug_trap {
            if let Some(t) = self.traps.get("DEBUG").filter(|t| !t.is_empty()).cloned() {
                self.lineno = def_line;
                self.in_debug_trap = true;
                let e = self.run_trap(&t);
                self.in_debug_trap = false;
                self.lineno = call_line;
                if let Err(c) = e {
                    self.frames.pop();
                    self.cur_source = saved_src;
                    self.locals.pop();
                    self.func_depth -= 1;
                    self.loop_depth = saved_loop;
                    self.positional = saved_pos;
                    return Err(c);
                }
            }
        }
        let mut r = self.run(body);
        if self.ends_in_exit_trap(&r) {
            return r;
        }
        // Not when an exit or an error ends the function.
        if matches!(r, Ok(_) | Err(Ctl::Return(_))) {
            if let Some(t) = self.traps.get("RETURN").filter(|t| !t.is_empty() && !self.in_return_trap && !self.in_debug_trap).cloned() {
                self.in_return_trap = true;
                // ($LINENO is where the function begins.)
                let line = std::mem::replace(&mut self.lineno, def_line);
                if let Err(e) = self.run_trap(&t) {
                    r = Err(e);
                }
                self.lineno = line;
                self.in_return_trap = false;
            }
        }
        for (name, t) in [("ERR", hidden_err), ("RETURN", hidden_ret), ("DEBUG", hidden_dbg)] {
            if let Some(t) = t {
                if !self.traps.contains_key(name) {
                    Arc::make_mut(&mut self.traps).insert(name.to_string(), t);
                }
            }
        }
        self.frames.pop();
        self.cur_source = saved_src;
        let depth = self.locals.len();
        if let Some(mut frame) = self.locals.pop() {
            if self.namerefs {
                let vars = Arc::make_mut(&mut self.vars);
                for (name, old) in &mut frame {
                    if let Some(v) = vars.remove(&hidden_name(depth, name)) {
                        *old = Some(v);
                    }
                }
            }
            let optind_local = frame.iter().any(|(k, _)| k == "OPTIND");
            if !frame.is_empty() {
                self.restore_vars(frame);
            }
            if optind_local {
                self.getopts_sub = getopts_saved.0;
                let vars = Arc::make_mut(&mut self.vars);
                match getopts_saved.1 {
                    Some(v) => {
                        vars.insert("\u{1}getopts_ind".into(), v);
                    }
                    None => {
                        vars.remove("\u{1}getopts_ind");
                    }
                }
            }
        }
        while let Some((_, opts)) = self.local_opts.pop_if(|(depth, _)| *depth == self.func_depth) {
            self.opts = opts;
        }
        self.func_depth -= 1;
        self.loop_depth = saved_loop;
        self.positional = saved_pos;
        // Back at the call: a failure is reported there.
        self.lineno = call_line;
        match r {
            Ok(s) => Ok(s),
            Err(Ctl::Return(s)) => Ok(s),
            Err(e) => Err(e),
        }
    }

    // ------------------------------------------------------------ external programs

    /// POSIX mode. Aliases are always expanded then, as in bash.
    pub fn set_posix(&mut self, on: bool) {
        self.opts.posix = on;
        self.opts.expand_aliases = on || self.interactive;
    }

    /// Run an external file (native program or script) and wait.
    /// The same for a build tool that started the linker itself: what it would
    /// still do, by its dry run, has the command that failed.
    fn build_hint(&self, path: &Path, argv: &[String]) -> Option<String> {
        let (argv, dir) = crate::runtimes::dry_run(path, argv, &self.cwd)?;
        let mut sub = self.subshell();
        let out = Arc::new(Mutex::new(Vec::new()));
        sub.cwd = dir.clone();
        sub.fds.set(0, Some(Fd::Null));
        sub.fds.set(1, Some(Fd::Buffer(out.clone())));
        sub.fds.set(2, Some(Fd::Null));
        sub.set("QMAKE_HINTS", "0").ok()?;
        let Resolved::External(program) = sub.resolve(&argv[0]) else { return None };
        sub.run_external(&program, &argv);
        let t = String::from_utf8_lossy(&out.lock().unwrap()).into_owned();
        let lib = self.get_str("LIB");
        t.lines().flat_map(crate::runtimes::commands).find_map(|c| crate::runtimes::hint(&c, &dir, &lib))
    }

    pub fn run_external(&mut self, path: &Path, argv: &[String]) -> i32 {
        let set = |name: &str, value: &str| Assign { raw: None, name: name.into(), index: None, append: false, value: AssignValue::Scalar(Word::lit(value)) };
        if crate::envimport::keeps_gcc(self, argv) {
            return self.with_temp_assigns(&[set("CC", "gcc"), set("CXX", "g++")], |sh| Ok(sh.run_external(path, argv))).unwrap_or(1);
        }
        let mut imported = crate::envimport::auto_import(self, &argv[0], Some(path));
        // Compiler wrappers (`ccache cl`, `sccache cl`, FFmpeg's `mscl cl.exe`)
        // start the toolchain themselves: give them its environment too.
        if !imported {
            if let Some(a) = argv.get(1) {
                let b = a.rsplit(['/', '\\']).next().unwrap_or(a).to_ascii_lowercase();
                let b = b.strip_suffix(".exe").unwrap_or(&b);
                let tool = match b {
                    "cl" | "link" | "lib" | "clang-cl" | "lld-link" | "ml64" | "rc" => Some("cl"),
                    "icx" | "icpx" | "ifx" | "icx-cl" => Some(b),
                    _ => None,
                };
                if let Some(t) = tool {
                    imported = crate::envimport::auto_import(self, t, None);
                }
            }
            // `uvx meson setup b`, `uv tool run conan@2 build .`
            if path.file_stem().is_some_and(|s| ["uv", "uvx", "pipx"].iter().any(|n| s.eq_ignore_ascii_case(n))) {
                let tool = |a: &String| ["meson", "cmake", "conan", "ninja"].into_iter().find(|t| a.split(['@', '=', '>', '<', '~']).next() == Some(t));
                if argv[1..].iter().find_map(tool).is_some() {
                    imported = crate::envimport::auto_import(self, "meson", Some(path));
                }
            }
        }
        if imported {
            lookup::clear_cache();
        }
        if crate::envimport::meson_wants_lld(self, argv) {
            return self.with_temp_assigns(&[set("CC_LD", "lld"), set("CXX_LD", "lld")], |sh| Ok(sh.run_external(path, argv))).unwrap_or(1);
        }
        if let Some(p) = crate::envimport::path_with_pkg_config(self, argv) {
            return self.with_temp_assigns(&[set("PATH", &p)], |sh| Ok(sh.run_external(path, argv))).unwrap_or(1);
        }
        // A mode stored by chmod without any x bit: not runnable, as on
        // Unix (files without a stored mode run as Windows allows).
        if qcore::lxmeta::get_mode(path).is_some_and(|m| m & 0o111 == 0) {
            self.error(format!("{}: Permission denied", argv[0]));
            return 126;
        }
        match lookup::classify_file(path) {
            lookup::FileKind::Native => match self.spawn_external(path, argv) {
                Ok(child) => {
                    let st = self.wait_program(&child, &argv[0], Some(path));
                    if st == 0 {
                        crate::depfile::tidy(path, argv, &self.cwd);
                    }
                    if st != 0 && !qcore::interrupted() && self.get("QMAKE_HINTS").as_deref() != Some("0") {
                        if let Some(h) = crate::runtimes::hint(argv, &self.cwd, &self.get_str("LIB")).or_else(|| self.build_hint(path, argv)) {
                            let _ = writeln!(self.stderr(), "qpsh: hint: {h}");
                        }
                    }
                    st
                }
                Err(e) => match (e.raw_os_error(), lookup::classify_content(path)) {
                    (Some(193 | 216), lookup::FileKind::Script(Some(i))) => self.run_script_file(path, argv, Some(i)),
                    _ => self.spawn_error(&argv[0], &e),
                },
            },
            lookup::FileKind::Batch => {
                let comspec = self.get("ComSpec").or_else(|| self.get("COMSPEC")).unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".into());
                let mut cmd = String::from("/d /s /c \"");
                sys::quote_cmd_arg(&mut cmd, &path.to_string_lossy().replace('/', "\\"));
                for a in &argv[1..] {
                    cmd.push(' ');
                    sys::quote_cmd_arg(&mut cmd, a);
                }
                cmd.push('"');
                let mut line = String::new();
                sys::quote_arg(&mut line, &comspec, false);
                line.push(' ');
                line.push_str(&cmd);
                match self.spawn_raw(Path::new(&comspec), &line) {
                    Ok(child) => {
                        let before = qcore::signals::CONSOLE.count();
                        let st = self.wait_child(&child, &argv[0]);
                        // cmd ends a batch file Ctrl-C stopped with status
                        // 0: the signal is still this shell's.
                        if st == 0 && qcore::signals::CONSOLE.count() != before && !qcore::signals::shielded() {
                            qcore::signals::unclear_console(before);
                            return 130;
                        }
                        st
                    },
                    Err(e) => self.spawn_error(&argv[0], &e),
                }
            }
            lookup::FileKind::PowerShell => {
                let ps = lookup::find_in_path(self, "pwsh").or_else(|| lookup::find_in_path(self, "powershell"));
                match ps {
                    Some(ps) => {
                        let mut v = vec![ps.to_string_lossy().into_owned(), "-NoProfile".into(), "-ExecutionPolicy".into(), "RemoteSigned".into(), "-File".into(), path.to_string_lossy().into_owned()];
                        v.extend(argv[1..].iter().cloned());
                        match self.spawn_external(&ps, &v) {
                            Ok(child) => self.wait_child(&child, &argv[0]),
                            Err(e) => self.spawn_error(&argv[0], &e),
                        }
                    }
                    None => {
                        self.error(format!("{}: PowerShell not found", argv[0]));
                        127
                    }
                }
            }
            lookup::FileKind::Script(interp) => self.run_script_file(path, argv, interp),
            lookup::FileKind::Missing => {
                self.error(format!("{}: No such file or directory", argv[0]));
                127
            }
            lookup::FileKind::Directory => {
                self.error(format!("{}: Is a directory", argv[0]));
                126
            }
            lookup::FileKind::Unreadable => {
                self.error(format!("{}: Permission denied", argv[0]));
                126
            }
        }
    }

    fn spawn_error(&self, name: &str, e: &std::io::Error) -> i32 {
        match e.raw_os_error() {
            Some(2) | Some(3) => {
                self.error(format!("{name}: No such file or directory"));
                127
            }
            // Not a program, or one for another processor.
            Some(193 | 216) => {
                self.error(format!("{name}: cannot execute binary file: Exec format error"));
                126
            }
            Some(5) => {
                self.error(format!("{name}: Permission denied"));
                126
            }
            Some(740) => {
                self.error(format!("{name}: The requested operation requires elevation (doas {name} runs it as administrator)"));
                126
            }

            _ => {
                self.error(format!("{name}: {}", qcore::strerror(e)));
                126
            }
        }
    }

    pub fn wait_child(&mut self, child: &sys::Child, name: &str) -> i32 {
        self.wait_program(child, name, None)
    }

    /// Wait for a program; `exe` is its file, if known.
    fn wait_program(&mut self, child: &sys::Child, name: &str, exe: Option<&Path>) -> i32 {
        use qcore::signals;
        let before = signals::CONSOLE.count();
        // MSBuild gives its compilers up to 5 seconds to stop. A second Ctrl-C
        // ends them at once. (Not for others: in Python or Node, two are normal.)
        let builder = exe.and_then(|e| e.file_stem()).is_some_and(|n| ["cmake", "msbuild", "devenv"].iter().any(|b| n.eq_ignore_ascii_case(b)));
        let code = if builder && !signals::can_be_killed() {
            let mut told = None;
            loop {
                if let Some(c) = child.wait_timeout(50) {
                    break c;
                }
                match signals::CONSOLE.count() - before {
                    0 => {}
                    1 => {
                        let since = told.get_or_insert_with(|| Some(std::time::Instant::now()));
                        if since.is_some_and(|t| t.elapsed().as_millis() > 1000) {
                            *since = None;
                            if self.fds.get(2).is_some_and(|f| f.is_console()) {
                                let _ = writeln!(self.stderr(), "qpsh: {name} is still stopping what it runs; Ctrl-C again ends it at once");
                            }
                        }
                    }
                    _ => {
                        child.end_tree();
                        break child.wait();
                    }
                }
            }
        } else if !signals::can_be_killed() {
            child.wait()
        } else {
            // Poll so `kill` can stop the program with the job.
            loop {
                if let Some(c) = child.wait_timeout(50) {
                    break c;
                }
                if let Some(n) = signals::pending_kill() {
                    child.signal(n);
                    break match child.wait_timeout(3000) {
                        Some(c) => c,
                        None => {
                            child.terminate(n);
                            child.wait()
                        }
                    };
                }
            }
        };
        // It got the Ctrl-C too, dealt with it and ended normally: the
        // script goes on, as in bash. (Many Windows programs end with some
        // other status when interrupted: then the script stops.)
        if code == 0 && signals::CONSOLE.count() != before && !self.traps.contains_key("INT") {
            signals::clear_console();
        }
        let (st, msg) = sys::map_exit_code(code);
        if let Some(m) = msg {
            let why = exe.filter(|_| matches!(code, 0xC0000135 | 0xC0000139)).and_then(|e| crate::dlls::problem(e, &lookup::split_path_list(&self.get_str("PATH"))));
            let m = why.as_deref().unwrap_or(m);
            self.error(format!("{name}: {m} (exit code 0x{code:08X})"));
        }
        st
    }

    /// Script with a shebang (or none): run in-process when it is a shell
    /// script, else via the interpreter named in the shebang.
    fn run_script_file(&mut self, path: &Path, argv: &[String], interp: Option<(String, Vec<String>)>) -> i32 {
        // A script without #! runs in this shell, not in sh.
        let named = interp.is_some();
        let (iname, iargs) = match interp {
            None => ("sh".to_string(), Vec::new()),
            Some(x) => x,
        };
        let base = iname.rsplit(['/', '\\']).next().unwrap_or(&iname).to_ascii_lowercase();
        let base = base.trim_end_matches(".exe").to_string();
        if matches!(base.as_str(), "sh" | "bash" | "dash" | "ash" | "ksh" | "qpsh" | "mksh" | "posh") {
            let src = match std::fs::read(path) {
                Ok(b) => decode_script(b),
                Err(e) => {
                    self.error(format!("{}: {}", argv[0], qcore::strerror(&e)));
                    return 126;
                }
            };
            let mut sh = self.new_child();
            sh.is_bash = base == "bash";
            sh.set_posix(named && posix_name(&base));
            if sh.is_bash {
                sh.set_shell_vars();
            }
            // Found on PATH: $0 and BASH_SOURCE are the path found, as in
            // bash (scripts find their files from it).
            let name = if argv[0].contains(['/', '\\']) { argv[0].clone() } else { qcore::display_path(path) };
            sh.arg0 = name.clone();
            crate::autoconf::prepare(&mut sh, &name, &src);
            sh.script_name = name.clone();
            sh.base_source = Some(name.clone());
            sh.cur_source = Arc::from(name.as_str());
            sh.positional = argv[1..].to_vec();
            for a in &iargs {
                apply_shebang_opt(&mut sh, a);
            }
            let _following = crate::status::follow(&sh, &name, &src);
            return run_child_shell(self, &mut sh, |sh| sh.run_script(&src));
        }
        // Other interpreter: builtin/applet (awk, sed...) or PATH program.
        let mut full: Vec<String> = Vec::new();
        full.push(iname.rsplit(['/', '\\']).next().unwrap_or(&iname).to_string());
        full.extend(iargs);
        full.push(qcore::display_path(path));
        full.extend(argv[1..].iter().cloned());
        let r = self.resolve(&full[0].clone());
        match r {
            Resolved::Applet(f, canon) => crate::host::run_applet(self, f, canon, &full),
            Resolved::External(p) => {
                full[0] = p.to_string_lossy().into_owned();
                // The interpreter may itself be a #! script (a pyenv-style
                // shim), as Linux allows.
                if let lookup::FileKind::Script(inner) = lookup::classify_file(&p) {
                    if self.func_depth < 40 {
                        self.func_depth += 1;
                        let st = self.run_script_file(&p, &full, inner);
                        self.func_depth -= 1;
                        return st;
                    }
                }
                let vars = if base.starts_with("perl") { crate::autoconf::perl_env(&argv[0], |v| self.get(v)) } else { Vec::new() };
                let saved: Vec<(String, Option<Var>)> = vars.iter().map(|(k, _)| (k.to_string(), self.vars.get(*k).cloned())).collect();
                for (k, v) in vars {
                    let _ = self.set_exported(k, v);
                }
                let st = match self.spawn_external(&p, &full) {
                    Ok(child) => self.wait_child(&child, &argv[0]),
                    Err(e) => self.spawn_error(&argv[0], &e),
                };
                if !saved.is_empty() {
                    self.restore_vars(saved);
                }
                st
            }
            Resolved::Builtin(f) | Resolved::Special(f) => f(self, &full).unwrap_or(1),
            _ => {
                self.error(format!("{}: {}: bad interpreter: No such file or directory", argv[0], iname));
                126
            }
        }
    }

    /// Build the command line for a native program and spawn it.
    pub fn spawn_external(&mut self, path: &Path, argv: &[String]) -> std::io::Result<sys::Child> {
        let conv = std::env::var_os("QPSH_NOARGCONV").is_none();
        let libtool = if conv { super::gnuld::libtool_args(path, argv, &self.cwd) } else { None };
        let argv = libtool.as_deref().unwrap_or(argv);
        let with_libs = if conv { super::gnuld::msvc_args(path, argv, &self.cwd, |v| self.get(v)).or_else(|| super::gnuld::windres_args(path, argv)).or_else(|| lookup::library_args(path, argv, &self.cwd, |v| self.get(v))) } else { None };
        let argv = with_libs.as_deref().unwrap_or(argv);
        let plain = if conv { super::gnuld::without_cygwin(path, argv).or_else(|| super::gnuld::newer_cxx(path, argv)).or_else(|| super::gnuld::cl_args(path, argv)).or_else(|| super::gnuld::llvm_args(path, argv)) } else { None };
        let argv = plain.as_deref().unwrap_or(argv);
        let runtime = if conv { super::gnuld::runtime_args(path, argv, || self.get("LIB")) } else { None };
        let argv = runtime.as_deref().unwrap_or(argv);
        let builtins = if conv { super::gnuld::builtins_args(path, argv, || self.get("CMPLR_ROOT")) } else { None };
        let argv = builtins.as_deref().unwrap_or(argv);
        let mut line = String::with_capacity(256);
        let app = path.to_string_lossy().replace('/', "\\");
        sys::quote_arg(&mut line, &app, false);
        // Windows' own tools (findstr, more, fc...) take the slashes in
        // C:/Users/x for options. And what wsl runs has Linux' paths.
        let own = app.to_ascii_lowercase().rsplit_once('\\').filter(|(d, _)| d.ends_with("\\system32")).map(|(_, n)| n.to_string());
        let linux = matches!(own.as_deref(), Some("wsl.exe" | "bash.exe"));
        for a in &argv[1..] {
            line.push(' ');
            if conv && !linux {
                // (MSYS2's programs would take NUL for a file's name.)
                let theirs = a.ends_with("/dev/null") && crate::dlls::is_cygwin(path);
                if let Some(mut t) = lookup::convert_arg(a).filter(|_| !theirs) {
                    if own.is_some() && !t.starts_with('/') {
                        t = t.replace('/', "\\");
                    }
                    sys::quote_arg(&mut line, &t, false);
                    continue;
                }
            }
            sys::quote_arg(&mut line, a, false);
        }
        let env = self.env_for(path, argv);
        if line.len() > 32000 {
            if let Some(rsp) = lookup::response_file(path, argv)? {
                let mut l2 = String::new();
                sys::quote_arg(&mut l2, &app, false);
                l2.push_str(" @");
                sys::quote_arg(&mut l2, &rsp.to_string_lossy(), false);
                let r = self.spawn_env(path, &l2, env.clone());
                // The file is removed when the child has had time to read it:
                // schedule deletion after the process ends.
                if let Ok(c) = &r {
                    let h = sys::dup(sys::raw(&c.handle)).ok();
                    std::thread::spawn(move || {
                        if let Some(h) = h {
                            let ch = sys::Child::new(h, 0);
                            ch.wait();
                        }
                        let _ = std::fs::remove_file(rsp);
                    });
                }
                return r;
            }
            // Windows' limit is 32767 with the NUL at the end.
            if line.encode_utf16().count() > 32766 {
                return Err(std::io::ErrorKind::ArgumentListTooLong.into());
            }
        }
        self.spawn_env(path, &line, env)
    }

    /// The environment for a program: this shell's, with what some need to
    /// find the right compiler or the right DLLs.
    fn env_for(&mut self, path: &Path, argv: &[String]) -> Arc<Vec<u16>> {
        if self.get("VCToolsInstallDir").is_some() && lookup::cmake_needs_cl(path, argv, |v| self.get(v)) && !organic::family_from(&self.cwd, &crate::envimport::family_env(self)).0.mingw() {
            let mut pairs = self.env_pairs().to_vec();
            pairs.retain(|(k, _)| k != "CC" && k != "CXX");
            pairs.extend(["CC", "CXX"].map(|v| (v.to_string(), "cl".to_string())));
            pairs.sort();
            return Arc::new(Self::native_block(&pairs));
        }
        if path.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("perl")) {
            let gnu = || argv.iter().skip(1).any(|a| a.starts_with("mingw")) || organic::family_from(&self.cwd, &crate::envimport::family_env(self)).0.mingw();
            if let Some(v) = crate::autoconf::slashes(self.get("PERL5OPT")).filter(|_| gnu()) {
                let mut pairs = self.env_pairs().to_vec();
                pairs.retain(|(k, _)| k != "PERL5OPT");
                pairs.push(("PERL5OPT".into(), v));
                pairs.sort();
                return Arc::new(Self::native_block(&pairs));
            }
        }
        // The toolchain's own DLLs, not those of another program in PATH.
        let new = if let Some(bin) = lookup::mingw_inner(path) {
            let bin = qcore::display_path(&bin);
            let list = self.get("PATH").unwrap_or_default();
            let first = list.split(';').next().unwrap_or("").replace('\\', "/");
            (!first.trim_end_matches('/').eq_ignore_ascii_case(&bin)).then(|| format!("{bin};{list}"))
        } else if lookup::starts_compilers(path) {
            // The gcc that it will find: $CC, else the first.
            let cc = self.get("CC").filter(|c| !c.is_empty()).unwrap_or_else(|| "gcc".into());
            let gcc = match self.resolve(&cc) {
                Resolved::External(p) => lookup::mingw_inner(&p),
                _ => None,
            };
            gcc.and_then(|bin| lookup::path_for_gcc(&self.get("PATH")?, &qcore::display_path(&bin)))
        } else {
            None
        };
        let Some(new) = new else { return self.env_block() };
        let mut pairs = self.env_pairs().to_vec();
        for (_, v) in pairs.iter_mut().filter(|(k, _)| k == "PATH") {
            v.clone_from(&new);
        }
        Arc::new(Self::native_block(&pairs))
    }

    /// Spawn with this shell's fds, cwd and environment.
    pub fn spawn_raw(&mut self, app: &Path, cmdline: &str) -> std::io::Result<sys::Child> {
        let env = self.env_block();
        self.spawn_env(app, cmdline, env)
    }

    fn spawn_env(&mut self, app: &Path, cmdline: &str, env: Arc<Vec<u16>>) -> std::io::Result<sys::Child> {
        let ChildStd { mut handles, mut keep, threads } = self.child_std()?;
        // Cygwin's and MSYS2's programs take a handle that can only append for
        // one they can't write to: theirs can write, from the end on.
        let appends = |i: usize| matches!(self.fds.get(i), Some(Fd::Handle(h)) if h.append);
        if (appends(1) || appends(2)) && crate::dlls::is_cygwin(app) {
            let both = handles[1] == handles[2];
            for i in [1, 2] {
                if i == 2 && both {
                    handles[2] = handles[1];
                } else if let Some(h) = handles[i].filter(|_| appends(i)) {
                    let w = sys::writable_at_end(h)?;
                    handles[i] = Some(sys::raw(&w));
                    keep.push(w);
                }
            }
        }
        let req = sys::SpawnReq {
            app,
            cmdline,
            env: Some(&env),
            cwd: &self.cwd,
            stdin: handles[0],
            stdout: handles[1],
            stderr: handles[2],
            // Ctrl-C isn't for background jobs, nor under trap '' INT.
            new_group: self.starts_job || qcore::signals::shielded(),
            execs: app.file_stem().is_some_and(|s| s.to_string_lossy().to_ascii_lowercase().starts_with("perl")),
        };
        let follows = crate::status::active() && [1, 2].iter().any(|&n| self.fds.get(n).is_some_and(|f| f.is_console()));
        if follows {
            drop(crate::status::output());
        }
        let r = sys::spawn(&req);
        if let (true, Ok(c)) = (follows, &r) {
            crate::status::child(c);
        }
        drop(keep); // close our pipe ends so EOF propagates
        if threads.is_empty() {
            return r;
        }
        match r {
            Ok(child) => {
                // Tie the I/O threads to the child: wait in a guard.
                let h = sys::dup(sys::raw(&child.handle))?;
                let waiter = std::thread::spawn(move || {
                    let c = sys::Child::new(h, 0);
                    c.wait();
                    for t in threads {
                        let _ = t.join();
                    }
                });
                PENDING_IO.with(|p| p.borrow_mut().push(waiter));
                Ok(child)
            }
            Err(e) => {
                for t in threads {
                    let _ = t.join();
                }
                Err(e)
            }
        }
    }

    /// Handles for another process's fds 0-2: real handles as they are,
    /// memory buffers and data through pipes served by threads. `keep`
    /// holds our ends of those pipes until the process has its copies.
    pub fn child_std(&self) -> std::io::Result<ChildStd> {
        let mut keep: Vec<std::os::windows::io::OwnedHandle> = Vec::new();
        let mut threads: Vec<std::thread::JoinHandle<()>> = Vec::new();
        let mut handles: [Option<sys::HANDLE>; 3] = [None, None, None];
        let mut shared_buf: Option<(Arc<Mutex<Vec<u8>>>, sys::HANDLE)> = None;
        for i in 0..3 {
            let fd = self.fds.get(i);
            let buffer = match fd {
                Some(Fd::Buffer(b)) => Some(b),
                Some(Fd::Clipboard(c)) => Some(&c.0),
                _ => None,
            };
            match fd {
                None | Some(Fd::Null) => {}
                Some(Fd::Handle(h)) => handles[i] = Some(h.raw()),
                Some(Fd::Buffer(_)) | Some(Fd::Clipboard(_)) => {
                    let Some(b) = buffer else { continue };
                    if let Some((sb, sh)) = &shared_buf {
                        if Arc::ptr_eq(sb, b) {
                            handles[i] = Some(*sh);
                            continue;
                        }
                    }
                    let (r, w) = sys::pipe(65536)?;
                    let b2 = b.clone();
                    let rh = r;
                    threads.push(std::thread::spawn(move || {
                        let mut buf = vec![0u8; 65536];
                        loop {
                            match sys::read(sys::raw(&rh), &mut buf) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => b2.lock().unwrap().extend_from_slice(&buf[..n]),
                            }
                        }
                    }));
                    handles[i] = Some(sys::raw(&w));
                    shared_buf = Some((b.clone(), sys::raw(&w)));
                    keep.push(w);
                }
                Some(Fd::Data(d)) => handles[i] = Some(d.pipe()?),
            }
        }
        Ok(ChildStd { handles, keep, threads })
    }

    // ------------------------------------------------------------ substitution

    pub fn command_subst(&mut self, node: &Node) -> Result<String, Ctl> {
        // $(< file): the file's contents.
        if let Some(r) = only_input_redir(node) {
            let t = self.expand_word_str(&r.target)?;
            let p = qcore::resolve(&self.cwd, &t);
            return match std::fs::read(&p) {
                Ok(b) => {
                    let mut s = qcore::bytes::text(b);
                    while s.ends_with('\n') {
                        s.pop();
                        if s.ends_with('\r') {
                            s.pop();
                        }
                    }
                    Ok(s)
                }
                Err(e) => {
                    self.error(format!("{t}: {}", qcore::strerror(&e)));
                    Ok(String::new())
                }
            };
        }
        let buf = Arc::new(Mutex::new(Vec::new()));
        let mut sub = self.subshell();
        // bash: a command substitution doesn't inherit set -e, unless
        // inherit_errexit or POSIX mode.
        if !(sub.opts.posix || super::builtins::shopt_on(&mut sub, "inherit_errexit")) {
            sub.opts.errexit = false;
        }
        sub.trace_depth += 1;
        sub.fds.set(1, Some(Fd::Buffer(buf.clone())));
        let ((st, died), handled) = qcore::signals::nested(|| {
            let r = sub.run(node);
            sub.finish(r)
        });
        drop(sub);
        flush_pending_io();
        self.cmdsub_status = Some(st);
        self.status = st;
        self.after_child(handled, died)?;
        let mut out = std::mem::take(&mut *buf.lock().unwrap());
        if out.contains(&b'\r') && std::env::var_os("QPSH_KEEPCR").is_none() {
            // CRLF from native tools: normalise to LF.
            let mut v = Vec::with_capacity(out.len());
            let mut i = 0;
            while i < out.len() {
                if out[i] == b'\r' && i + 1 < out.len() && out[i + 1] == b'\n' {
                    i += 1;
                    continue;
                }
                v.push(out[i]);
                i += 1;
            }
            if v.last() == Some(&b'\r') {
                v.pop();
            }
            out = v;
        }
        while out.last() == Some(&b'\n') {
            out.pop();
        }
        // NUL bytes can't be in a shell string: dropped, as bash does.
        if out.contains(&0) {
            out.retain(|&b| b != 0);
            self.error("warning: command substitution: ignored null byte in input");
        }
        Ok(qcore::bytes::text(out))
    }
}

thread_local! {
    static PENDING_IO: std::cell::RefCell<Vec<std::thread::JoinHandle<()>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Wait for I/O pump threads of finished children (command substitution
/// must see all output before it returns).
pub fn flush_pending_io() {
    let v: Vec<_> = PENDING_IO.with(|p| std::mem::take(&mut *p.borrow_mut()));
    for t in v {
        let _ = t.join();
    }
}

impl super::arith::ArithEnv for Shell {
    fn get_var(&mut self, name: &str, index: Option<&Index>) -> Option<String> {
        let Some(index) = index else {
            return match self.ref_target(name) {
                Some(t) if t.contains('[') => self.target_value(&t),
                _ => self.get(name),
            };
        };
        let target = self.ref_target(name);
        match (self.vars.get(target.as_deref().unwrap_or(name)).and_then(|v| v.value.as_ref())?, index) {
            (_, Index::Key(k)) if k.is_empty() => {
                self.error(format!("{name}[]: bad array subscript"));
                None
            }
            (Value::Arr(a), &Index::Num(i)) => {
                let i = if i < 0 { a.keys().next_back().map(|k| k.saturating_add(1)).unwrap_or(0) + i } else { i };
                a.get(&i).cloned()
            }
            (Value::Assoc(m), Index::Key(k)) => m.get(k).cloned(),
            (Value::Assoc(m), Index::Num(i)) => m.get(&i.to_string()).cloned(),
            (Value::Str(s), Index::Num(0)) => Some(s.clone()),
            _ => None,
        }
    }
    fn get_number(&mut self, name: &str) -> Option<i64> {
        match self.vars.get(name)? {
            Var { value: Some(Value::Str(s)), nameref: false, .. } => super::arith::decimal(s),
            _ => None,
        }
    }
    fn set_number(&mut self, name: &str, n: i64) -> bool {
        // (Only names that nobody has to hear of. `set` does the others.)
        if self.opts.allexport || !name.bytes().any(|c| c.is_ascii_lowercase()) && !matches!(name.as_bytes(), [b'A'..=b'Z']) {
            return false;
        }
        match Arc::make_mut(&mut self.vars).get_mut(name) {
            Some(Var { value: Some(Value::Str(s)), nameref: false, readonly: false, exported: false, case: None, .. }) => {
                use std::fmt::Write;
                s.clear();
                let _ = write!(s, "{n}");
                true
            }
            _ => false,
        }
    }
    fn set_var(&mut self, name: &str, index: Option<&Index>, value: i64) -> Result<(), String> {
        match index {
            None => self.set(name, value.to_string()),
            Some(Index::Num(i)) => self.set_elem(name, &i.to_string(), value.to_string(), false),
            Some(Index::Key(k)) if k.is_empty() => Err(format!("`{name}[]': not a valid identifier")),
            Some(Index::Key(k)) => self.set_elem(name, k, value.to_string(), false),
        }
    }
    fn is_assoc(&self, name: &str) -> bool {
        let target = self.ref_target(name);
        matches!(self.vars.get(target.as_deref().unwrap_or(name)).and_then(|v| v.value.as_ref()), Some(Value::Assoc(_)))
    }
    fn expand_index(&mut self, text: &str) -> Result<String, String> {
        // Only parameters: a variable's value must not be able to run
        // commands because it is used in arithmetic.
        let runs = text.contains('`') || text.match_indices("$(").any(|(i, _)| !text[i + 2..].starts_with('('));
        if !runs {
            if let Ok(w) = super::parser::Parser::parse_subscript(text, self.lineno) {
                return self.expand_word_str(&w).map_err(|_| format!("{text}: bad array subscript"));
            }
        }
        Err(format!("syntax error: invalid arithmetic operator (error token is \"{text}]\")"))
    }
    fn depth(&mut self) -> &mut u32 {
        &mut self.arith_depth
    }
    fn expand_once(&self) -> bool {
        self.vars.get("\u{1}shopt_assoc_expand_once").is_some_and(|v| v.value.as_ref().and_then(|v| v.scalar()) == Some("1"))
    }
    fn nounset(&self) -> bool {
        self.opts.nounset
    }
}

pub fn apply_shebang_opt(sh: &mut Shell, a: &str) {
    if let Some(flags) = a.strip_prefix('-') {
        for c in flags.chars() {
            match c {
                'e' => sh.opts.errexit = true,
                'x' => sh.opts.xtrace = true,
                'u' => sh.opts.nounset = true,
                'v' => sh.opts.verbose = true,
                'f' => sh.opts.noglob = true,
                'a' => sh.opts.allexport = true,
                'n' => sh.opts.noexec = true,
                _ => {}
            }
        }
    }
}

/// Uppercase drive letter, forward slashes, no trailing slash (except root).
pub fn normalize_cwd(p: &str) -> String {
    let mut s = qcore::normalize(p);
    let b = s.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_lowercase() {
        let up = (b[0] as char).to_ascii_uppercase();
        s.replace_range(0..1, &up.to_string());
    }
    if s.len() == 2 && s.as_bytes()[1] == b':' {
        s.push('/');
    }
    s
}

pub fn quote_for_trace(s: &str) -> String {
    if s == "'" {
        return "\\'".into();
    }
    // As bash: nothing the shell would read as something else.
    let odd = |c: char| matches!(c, ' ' | '\'' | '"' | '\\' | '|' | '&' | ';' | '(' | ')' | '<' | '>' | '!' | '{' | '}' | '*' | '[' | '?' | ']' | '^' | '$' | '`');
    if s.contains(|c: char| c.is_control() && !matches!(c, '\n' | '\t')) && !s.contains(odd) {
        super::builtins::ansi_c_quote(s)
    } else if !s.contains(['\n', '\t']) && !s.is_empty() && !s.contains(odd) && !s.starts_with(['~', '#']) && !s.contains("=~") && !s.contains(":~") {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}
