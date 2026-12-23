//! Multi-call binary: `qutils APPLET [ARGS]...`, or copy/link this exe as
//! `ls.exe`, `sort.exe`, ... to run that applet directly.

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use qcore::{ChildReader, ChildWriter, Host, RunOpts};

unsafe extern "system" {
    fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
}

unsafe extern "system" fn on_ctrl(kind: u32) -> i32 {
    // CTRL_C_EVENT / CTRL_BREAK_EVENT
    if kind <= 1 {
        qcore::signals::CONSOLE.raise(qcore::signals::INT);
        1
    } else {
        0
    }
}

/// Host used by the standalone binary: applets and programs run as child
/// processes (applets via this same executable).
struct ProcHost {
    env: Vec<(String, String)>,
    cwd: PathBuf,
}

fn find_in_path(name: &str, env: &[(String, String)], cwd: &Path) -> Option<PathBuf> {
    let get = |k: &str| env.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str());
    let exts: Vec<String> = get("PATHEXT").unwrap_or(".COM;.EXE;.BAT;.CMD").split(';').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
    let try_base = |base: PathBuf| -> Option<PathBuf> {
        if base.extension().is_some() && base.is_file() {
            return Some(base);
        }
        for e in &exts {
            let mut s = base.clone().into_os_string();
            s.push(e);
            let p = PathBuf::from(s);
            if p.is_file() {
                return Some(p);
            }
        }
        None
    };
    if name.contains('/') || name.contains('\\') {
        return try_base(qcore::resolve(cwd, name));
    }
    for d in qutils::paths_list(get("PATH").unwrap_or("")) {
        if let Some(p) = try_base(qcore::resolve(cwd, &d).join(name)) {
            return Some(p);
        }
    }
    None
}

impl ProcHost {
    fn command(&self, argv: &[String], opts: &RunOpts) -> Option<Command> {
        let env = opts.env.as_ref().unwrap_or(&self.env);
        let cwd = opts.cwd.clone().unwrap_or_else(|| self.cwd.clone());
        let mut c = if qutils::find(&argv[0]).is_some() {
            let mut c = Command::new(std::env::current_exe().ok()?);
            c.arg(&argv[0]);
            c
        } else {
            Command::new(find_in_path(&argv[0], env, &cwd)?)
        };
        c.args(&argv[1..]).env_clear().envs(env.iter().map(|(k, v)| (k, v))).current_dir(cwd);
        if opts.stdin_null {
            c.stdin(Stdio::null());
        }
        Some(c)
    }

    fn shell(&self, cmd: &str) -> Command {
        for sh in ["qpsh", "sh", "bash"] {
            if let Some(p) = find_in_path(sh, &self.env, &self.cwd) {
                let mut c = Command::new(p);
                c.arg("-c").arg(cmd).current_dir(&self.cwd);
                return c;
            }
        }
        let mut c = Command::new("cmd");
        c.arg("/C").arg(cmd).current_dir(&self.cwd);
        c
    }
}

fn wait_child(mut child: Child, opts: &RunOpts) -> i32 {
    let deadline = opts.timeout.map(|t| Instant::now() + t);
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.code().unwrap_or(1),
            Ok(None) => {}
            Err(_) => return 1,
        }
        if qcore::interrupted() {
            let _ = child.kill();
            let _ = child.wait();
            return 130;
        }
        if let Some(d) = deadline {
            if Instant::now() >= d {
                let _ = child.kill();
                let _ = child.wait();
                opts.sent.set(9);
                return 137;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

struct PipeReader(Child);
impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.0.stdout.as_mut() {
            Some(s) => s.read(buf),
            None => Ok(0),
        }
    }
}
impl ChildReader for PipeReader {
    fn wait(mut self: Box<Self>) -> i32 {
        drop(self.0.stdout.take());
        self.0.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1)
    }
}

struct PipeWriter(Child);
impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self.0.stdin.as_mut() {
            Some(s) => s.write(buf),
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self.0.stdin.as_mut() {
            Some(s) => s.flush(),
            None => Ok(()),
        }
    }
}
impl ChildWriter for PipeWriter {
    fn wait(mut self: Box<Self>) -> i32 {
        drop(self.0.stdin.take());
        self.0.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1)
    }
}

impl Host for ProcHost {
    fn system(&self, cmd: &str) -> i32 {
        match self.shell(cmd).spawn() {
            Ok(c) => wait_child(c, &RunOpts::default()),
            Err(_) => 127,
        }
    }
    fn run(&self, argv: &[String], opts: &RunOpts) -> i32 {
        if argv.is_empty() {
            return 0;
        }
        let Some(mut c) = self.command(argv, opts) else {
            eprintln!("{}: command not found", argv[0]);
            return 127;
        };
        match c.spawn() {
            Ok(child) => wait_child(child, opts),
            Err(e) => {
                eprintln!("{}: {}", argv[0], qcore::strerror(&e));
                if e.kind() == std::io::ErrorKind::PermissionDenied { 126 } else { 127 }
            }
        }
    }
    fn popen_read(&self, cmd: &str) -> std::io::Result<Box<dyn ChildReader>> {
        let child = self.shell(cmd).stdout(Stdio::piped()).spawn()?;
        Ok(Box::new(PipeReader(child)))
    }
    fn popen_write(&self, cmd: &str) -> std::io::Result<Box<dyn ChildWriter>> {
        let child = self.shell(cmd).stdin(Stdio::piped()).spawn()?;
        Ok(Box::new(PipeWriter(child)))
    }
    fn term_width(&self) -> Option<usize> {
        qutils::console_width()
    }
}

fn main() {
    // SAFETY: registering a plain extern "system" handler.
    unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) };
    let mut args: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
    let stem = args
        .first()
        .and_then(|a| Path::new(a).file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()))
        .unwrap_or_default();
    if qutils::find(&stem).is_none() || stem == "qutils" {
        args.remove(0);
        match args.first().map(|s| s.as_str()) {
            None | Some("--help") | Some("-h") | Some("--list") => {
                let mut names: Vec<&str> = qutils::APPLETS.iter().map(|(n, _)| *n).collect();
                names.sort_unstable();
                println!("Usage: qutils APPLET [ARGS]...\nApplets: {}", names.join(" "));
                std::process::exit(if args.is_empty() { 1 } else { 0 });
            }
            _ => {}
        }
    }
    let Some(f) = qutils::find(&args[0]) else {
        eprintln!("qutils: unknown applet '{}'", args[0]);
        std::process::exit(127);
    };
    let env: Vec<(String, String)> = std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let host = ProcHost { env: env.clone(), cwd: cwd.clone() };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();
    let (stdin_tty, stdout_tty) = (stdin.is_terminal(), stdout.is_terminal());
    let mut sin = stdin.lock();
    let mut sout = stdout.lock();
    let mut serr = stderr.lock();
    let code = {
        let mut ctx = qcore::Ctx {
            stdin: &mut sin,
            stdout: &mut sout,
            stderr: &mut serr,
            cwd: &cwd,
            env: &env,
            stdout_tty,
            stdin_tty,
            host: &host,
        };
        f(&args, &mut ctx)
    };
    let _ = sout.flush();
    std::process::exit(code);
}
