//! qpsh — a native POSIX shell and userland for Windows.
//!
//! One executable: invoked as `qpsh`/`sh`/`bash` it is the shell; as
//! `make` it is GNU-compatible make; as `ls`, `grep`, `sed`, `awk`... it
//! is that tool (the installer hardlinks these names to the binary).

// (AddressSanitizer has to see each block: bench/asan.sh.)
#[cfg(not(qpsh_asan))]
#[global_allocator]
static ALLOC: qcore::alloc::Small = qcore::alloc::Small;

mod applets;
mod autoconf;
mod cpu;
mod depfile;
mod dlls;
mod doas;
mod envimport;
mod highlight;
mod host;
mod interactive;
mod lineedit;
mod makeworker;
mod osc;
mod runtimes;
mod shell;
mod status;
mod sys;
mod typed;
mod zigcc;

use shell::exec::{Ctl, Shell};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() {
    // DLLs come from System32 only, also those that are loaded when something first needs
    // them (/DELAYLOAD in build.rs): what lies next to qpsh.exe can be anybody's.
    unsafe extern "system" {
        fn SetDefaultDllDirectories(flags: u32) -> i32;
        fn GetErrorMode() -> u32;
        fn SetErrorMode(mode: u32) -> u32;
    }
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
    // SAFETY: a plain call.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
    // A program that lacks a DLL or crashes ends, and no window waits for a click that
    // never comes in a script. Programs inherit this; as from MSYS2's shell.
    const SEM_FAILCRITICALERRORS_NOGPFAULTERRORBOX: u32 = 3;
    // SAFETY: plain calls.
    unsafe { SetErrorMode(GetErrorMode() | SEM_FAILCRITICALERRORS_NOGPFAULTERRORBOX) };
    std::panic::set_hook(Box::new(|info| {
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            s.to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "unknown panic".into()
        };
        let loc = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
        let mut e = std::io::stderr();
        let _ = writeln!(e, "qpsh: internal error: {msg}{loc}");
    }));
    let args: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
    if let Some(st) = args.first().and_then(|a| zigcc::main(&prog_name(a), &args[1..])) {
        exit(st);
    }
    // Deeply recursive scripts need a big stack; the main thread's is 1 MB.
    let t = std::thread::Builder::new().name("qpsh".into()).stack_size(256 << 20).spawn(move || real_main(args));
    let code = match t {
        Ok(h) => h.join().unwrap_or(70),
        Err(_) => 70,
    };
    if code != 130 {
        shell::exec::wait_background();
    }
    sys::restore_console_cp();
    exit(code);
}

/// Leave at once. The build that counts for profile-guided optimization
/// (bench/pgo.sh) saves its counts first: that is normally done by an
/// `atexit` handler, and `ExitProcess` doesn't run those.
pub fn exit(code: i32) -> ! {
    #[cfg(qpsh_profile)]
    {
        unsafe extern "C" {
            fn __llvm_profile_write_file() -> i32;
        }
        // SAFETY: LLVM's profile runtime, linked into such a build.
        unsafe { __llvm_profile_write_file() };
    }
    std::process::exit(code)
}

fn prog_name(a0: &str) -> String {
    let base = a0.rsplit(['/', '\\']).next().unwrap_or(a0);
    let base = base.to_ascii_lowercase();
    base.strip_suffix(".exe").unwrap_or(&base).to_string()
}

/// Started by Perl (PERL5SHELL) to run a command. Perl quotes the command
/// only if it has spaces and no quotes: any other is there as it is, as
/// cmd.exe takes it, and has to be read from the command line itself.
/// `system LIST` comes this way too when Windows can't start the program
/// (a script); `words` are its arguments.
fn perl_command(line: &str, words: &[String]) -> Vec<String> {
    let run = |c: &str| vec!["qpsh".to_string(), "-c".into(), c.to_string()];
    let list = |w: &[String]| [run("\"$@\""), vec!["qpsh".into()], w.to_vec()].concat();
    let raw = line.split_once(" --perl -c ").map_or("", |(_, r)| r);
    match raw.matches('"').count() {
        0 if words.len() > 1 => list(words),
        // The command in quotes, or a program's name given with them.
        2 if raw.starts_with('"') && raw.ends_with('"') => {
            let inner = &raw[1..raw.len() - 1];
            if Path::new(inner).is_file() { list(&[inner.to_string()]) } else { run(inner) }
        }
        _ => run(raw),
    }
}

fn real_main(mut args: Vec<String>) -> i32 {
    cpu::check();
    if args.len() > 3 && args[1] == "--perl" && args[2] == "-c" {
        args = perl_command(&sys::command_line(), &args[3..]);
    }
    if args.get(1).is_some_and(|a| a == "--elevated") {
        // Started by `doas` through Windows' consent prompt. (Before the
        // Ctrl-C handler: joining another console removes it.)
        args = match doas::elevated(&args) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("doas: {e}");
                return 1;
            }
        };
        args[0] = "qpsh".into();
    }
    sys::install_ctrl_handler();
    sys::install_crash_filter();
    let name = prog_name(args.first().map(|s| s.as_str()).unwrap_or("qpsh"));
    // Holds a hidden console for a qpsh started without one, until that
    // qpsh has joined it (sys::ensure_console).
    if args.get(1).is_some_and(|a| a == "--console-holder") {
        std::thread::sleep(std::time::Duration::from_secs(30));
        return 0;
    }
    if let Some(st) = (name == "qpsh").then(|| own_option(&args)).flatten() {
        return st;
    }
    // Whatever the name: make.exe starts itself for this.
    if args.len() == 2 && args[1] == "--make-worker" {
        sys::set_isolated();
        return makeworker::worker_main();
    }
    sys::set_utf8_console();
    let mut sh = Shell::new();
    import_env(&mut sh, &name);
    envimport::organic_refresh(&mut sh);
    match name.as_str() {
        "qpsh" | "sh" | "bash" | "dash" | "ash" | "ksh" => {
            sh.is_bash = name == "bash";
            sh.set_posix(shell::exec::posix_name(&name));
            sh.set_shell_vars();
            let st = run_shell_args(&mut sh, &args, true);
            shell::exec::flush_pending_io();
            st
        }
        "make" | "gmake" | "mingw32-make" => {
            let mut a = args.clone();
            a[0] = "make".into();
            host::run_make(&mut sh, &a)
        }
        _ => {
            if let Some((f, canon)) = applets::find(&name) {
                let st = host::run_applet(&mut sh, f, canon, &args);
                shell::exec::flush_pending_io();
                st
            } else if let Some(b) = shell::builtins::regular(&name) {
                // Builtins usable as programs (cd is pointless, but echo,
                // printf, test, kill... are fine).
                let mut a = args.clone();
                a[0] = name.clone();
                match b(&mut sh, &a) {
                    Ok(s) | Err(Ctl::Exit(s)) | Err(Ctl::Error(s)) | Err(Ctl::CmdFail(s)) | Err(Ctl::Return(s)) => s,
                    Err(_) => 1,
                }
            } else if let Some(script) = script_beside() {
                sh.set_shell_vars();
                let mut a = args.clone();
                a[0] = qcore::display_path(&script);
                let st = sh.run_external(&script, &a);
                shell::exec::flush_pending_io();
                st
            } else {
                // Unknown name (qpsh-0.2.exe): behave as the shell.
                if let Some(st) = own_option(&args) {
                    return st;
                }
                sh.set_shell_vars();
                run_shell_args(&mut sh, &args, true)
            }
        }
    }
}

/// What only qpsh has, not another shell it stands in for.
fn own_option(args: &[String]) -> Option<i32> {
    match args.get(1)?.as_str() {
        "--agent-guide" => {
            // How AI agents should drive qpsh, matching this build.
            let _ = std::io::stdout().write_all(include_str!("../../../docs/agents.md").as_bytes());
            Some(0)
        }
        "--install" => Some(install(&args[2..])),
        _ => None,
    }
}

/// qpsh linked as `NAME.exe` next to a script `NAME`: Windows' own programs
/// (Perl, CMake, Python...) can only start the former. organic makes these
/// links for the scripts of the libraries it builds.
fn script_beside() -> Option<PathBuf> {
    let script = shell::exec::global().exe.with_extension("");
    matches!(shell::lookup::classify_file(&script), shell::lookup::FileKind::Script(Some(_))).then_some(script)
}

/// Import the process environment into the shell and fill in the POSIX
/// variables Windows does not set.
fn import_env(sh: &mut Shell, prog: &str) {
    let g = shell::exec::global();
    let mut path: Option<String> = None;
    {
        let vars = Arc::make_mut(&mut sh.vars);
        for (k, v) in sys::process_env() {
            if k.is_empty() || k.starts_with('=') {
                continue;
            }
            if k.eq_ignore_ascii_case("PATH") {
                path = Some(v);
                continue;
            }
            vars.insert(k, shell::vars::Var::exported(v));
        }
    }
    // PATH: our bin dir first so `sh`, `make`, coreutils resolve to us.
    let bin = qcore::display_path(&g.bin_dir);
    let mut p = path.unwrap_or_default();
    let present = shell::lookup::split_path_list(&p).iter().any(|d| {
        let d = d.replace('\\', "/");
        d.trim_end_matches('/').eq_ignore_ascii_case(bin.trim_end_matches('/'))
    });
    if !present && !bin.is_empty() {
        p = if p.is_empty() { bin.replace('/', "\\") } else { format!("{};{}", bin.replace('/', "\\"), p) };
    }
    let _ = sh.set_exported("PATH", shell::lookup::spaceless_tools(shell::lookup::shell_path_list(&p)));
    let get = |sh: &Shell, k: &str| sh.get(k).filter(|v| !v.is_empty());
    if get(sh, "HOME").is_none() {
        if let Some(up) = get(sh, "USERPROFILE") {
            let _ = sh.set_exported("HOME", qcore::to_slash(&up));
        }
    } else if let Some(h) = get(sh, "HOME") {
        // MSYS-style /c/Users/x or backslashes → C:/Users/x.
        let h2 = qcore::posix_to_windows(&h).unwrap_or(h.clone());
        let h2 = qcore::to_slash(&h2);
        if h2 != h {
            let _ = sh.set_exported("HOME", h2);
        }
    }
    if get(sh, "USER").is_none() {
        let _ = sh.set_exported("USER", g.user.clone());
    }
    if get(sh, "LOGNAME").is_none() {
        let _ = sh.set_exported("LOGNAME", g.user.clone());
    }
    let _ = sh.set("HOSTNAME", g.host.clone());
    // The same for the temp folder: scripts pass paths in it through eval,
    // which takes backslashes away (FFmpeg's configure). Programs get TMP
    // and TEMP with backslashes again (Shell::env_block).
    for k in ["TMPDIR", "TMP", "TEMP"] {
        if let Some(v) = get(sh, k) {
            let s = qcore::to_slash(&qcore::posix_to_windows(&v).unwrap_or(v.clone()));
            if s != v {
                let _ = sh.set_exported(k, s);
            }
        }
    }
    if get(sh, "TMPDIR").is_none() {
        let _ = sh.set_exported("TMPDIR", qcore::display_path(&qcore::temp_dir()));
    }
    if matches!(prog, "qpsh" | "sh" | "bash" | "dash" | "ash" | "ksh") || get(sh, "SHELL").is_none() {
        // SHELL points at the shell binary itself (make, editors use it).
        if get(sh, "SHELL").is_none() || get(sh, "SHELL").is_some_and(|s| s.contains("msys") || s == "/bin/bash" || s == "/usr/bin/bash" || s == "/bin/sh") {
            let _ = sh.set_exported("SHELL", qcore::display_path(&g.exe));
        }
    }
    if get(sh, "TERM").is_none() {
        let _ = sh.set_exported("TERM", "xterm-256color");
    }
    if get(sh, "PERL5SHELL").is_none() {
        // Windows perl runs system(), backticks and pipes through
        // cmd.exe; scripts run from a POSIX shell (autom4te, automake,
        // build helpers) are written for sh. Perl splits this value at
        // spaces, so spaces in the path are escaped.
        let exe = qcore::display_path(&g.exe).replace(' ', "\\ ");
        let _ = sh.set_exported("PERL5SHELL", format!("{exe} --perl -c"));
    }
    let lvl: i64 = get(sh, "SHLVL").and_then(|s| s.parse().ok()).unwrap_or(0);
    let _ = sh.set_exported("SHLVL", (lvl + 1).to_string());
    let _ = sh.set_exported("QPSH", qcore::display_path(&g.exe));
    let _ = sh.set_exported("PWD", qcore::display_path(&sh.cwd));
}

fn usage(out: &mut dyn Write) {
    let _ = write!(
        out,
        "qpsh {VERSION} — native POSIX shell for Windows\n\
usage: qpsh [-abefhimnuvxC] [-o option] [-c command [name [args...]]]\n\
       qpsh [options] [script [args...]]\n\
       qpsh [options] -s [args...]\n\
\n\
options:\n\
  -c CMD      run CMD\n\
  -s          read commands from stdin\n\
  -i          interactive\n\
  -l, --login read ~/.profile first\n\
  --norc      do not read ~/.qpshrc\n\
  --posix     POSIX mode\n\
  --version   print version\n\
  -e -u -x -v -f -n -a -C -o NAME  as for `set`\n\
\n\
  qpsh --install [--all] [DIR]   install qpsh, sh, make and the built-in commands\n\
  qpsh --agent-guide             how AI agents should use qpsh\n"
    );
}

/// Run the shell with command-line arguments `argv` (argv[0] = name).
/// Used for the process entry point and for in-process `sh`/`bash`.
pub fn run_shell_args(sh: &mut Shell, argv: &[String], toplevel: bool) -> i32 {
    let mut i = 1;
    let mut command: Option<String> = None;
    let mut want_c = false;
    let mut read_stdin = false;
    let mut force_interactive = false;
    sh.take_shellopts();
    let mut login = false;
    let mut restricted = false;
    let mut norc = false;
    let mut rcfile: Option<String> = None;
    while i < argv.len() {
        let a = &argv[i];
        if a == "--" {
            i += 1;
            break;
        }
        if a == "-" {
            i += 1;
            break;
        }
        if let Some(long) = a.strip_prefix("--") {
            match long {
                "version" => {
                    let commit = env!("QPSH_COMMIT");
                    let sep = if commit.is_empty() { "" } else { ", " };
                    let _ = writeln!(sh.stdout(), "qpsh {VERSION} (x86_64-pc-windows-msvc{sep}{commit})");
                    return 0;
                }
                "help" => {
                    usage(&mut sh.stdout());
                    return 0;
                }
                "login" => login = true,
                "norc" | "noprofile" | "noediting" => norc = norc || long == "norc",
                "posix" => sh.set_posix(true),
                "rcfile" | "init-file" => {
                    i += 1;
                    rcfile = argv.get(i).cloned();
                }
                "restricted" => restricted = true,
                "debug" | "dump-strings" | "verbose" => {}
                _ => {
                    sh.error(format!("--{long}: invalid option"));
                    usage(&mut sh.stderr());
                    return 2;
                }
            }
            i += 1;
            continue;
        }
        let on = a.starts_with('-');
        if !(a.starts_with('-') || a.starts_with('+')) || a.len() < 2 {
            break;
        }
        let chars: Vec<char> = a[1..].chars().collect();
        for c in chars {
            match c {
                'c' => want_c = true,
                's' if on => read_stdin = true,
                'i' if on => force_interactive = true,
                'l' if on => login = true,
                'O' => {
                    i += 1;
                    if let Some(n) = argv.get(i) {
                        let _ = shell::builtins::shopt_set(sh, n, on);
                    }
                }
                'r' if on => restricted = true,
                'r' | 'D' | 'p' => {}
                'o' => {
                    i += 1;
                    if let Some(n) = argv.get(i) {
                        if !shell::builtins::set_opt(sh, n, on) {
                            sh.error(format!("{n}: invalid option name"));
                            return 2;
                        }
                    }
                }
                _ => {
                    if !shell::builtins::set_opt(sh, &c.to_string(), on) {
                        sh.error(format!("-{c}: invalid option"));
                        usage(&mut sh.stderr());
                        return 2;
                    }
                }
            }
        }
        i += 1;
    }
    let rest = &argv[i.min(argv.len())..];
    if want_c {
        let Some(cmd) = rest.first() else {
            sh.error("-c: option requires an argument");
            return 2;
        };
        command = Some(cmd.clone());
        // $0 defaults to the name we were started as (`qpsh`, `sh`, `bash`),
        // not the full path Windows passes, so messages read "qpsh: line 1: ...".
        sh.arg0 = rest.get(1).cloned().unwrap_or_else(|| {
            let a = &argv[0];
            let base = a.rsplit(['/', '\\']).next().unwrap_or(a);
            base.strip_suffix(".exe").or_else(|| base.strip_suffix(".EXE")).unwrap_or(base).to_string()
        });
        sh.positional = rest.get(2..).map(|r| r.to_vec()).unwrap_or_default();
    }
    if login {
        if let Some(home) = sh.get("HOME") {
            let p = PathBuf::from(&home).join(".profile");
            if p.is_file() {
                source_file(sh, &p);
            }
        }
    }
    // (A prompt reads its settings first.)
    sh.opts.rbash = restricted;
    if restricted && (command.is_some() || !read_stdin && !rest.is_empty()) {
        sh.restrict();
    }
    if let Some(cmd) = command {
        sh.script_name = sh.arg0.clone();
        sh.opts.invoked = Some('c');
        if force_interactive {
            interactive::prepare(sh, norc, rcfile);
            sh.opts.histexpand = false;
        }
        return sh.run_script(&cmd);
    }
    if !read_stdin && !rest.is_empty() {
        // Script file.
        let name = &rest[0];
        let path = match find_script(sh, name) {
            Some(p) => p,
            None => {
                sh.error(format!("{name}: No such file or directory"));
                return 127;
            }
        };
        let src = match std::fs::read(&path) {
            // (A NUL in the first line, and no UTF-16.)
            Ok(b) if !b.starts_with(&[0xFF, 0xFE]) && !b.starts_with(&[0xFE, 0xFF]) && b.iter().take(80).take_while(|c| **c != b'\n').any(|c| *c == 0) => {
                sh.error(format!("{name}: cannot execute binary file"));
                return 126;
            }
            Ok(b) => shell::exec::decode_script(b),
            Err(e) => {
                sh.error(format!("{name}: {}", qcore::strerror(&e)));
                return 126;
            }
        };
        sh.arg0 = name.clone();
        autoconf::prepare(sh, &name, &src);
        sh.script_name = name.clone();
        sh.base_source = Some(name.clone());
        sh.cur_source = std::sync::Arc::from(name.as_str());
        sh.positional = rest[1..].to_vec();
        // A shebang with options (#!/bin/sh -e) applies when run as `sh file`? No:
        // only when executed directly. Plain `sh file` ignores it, like bash.
        let _following = status::follow(sh, &name, &src);
        return sh.run_script(&src);
    }
    if read_stdin {
        sh.positional = rest.to_vec();
    }
    sh.opts.invoked = Some('s');
    let stdin_console = sh.fds.get(0).is_some_and(|f| f.is_console());
    let stdout_console = sh.fds.get(2).is_some_and(|f| f.is_console());
    if force_interactive || (stdin_console && stdout_console) {
        let base = argv[0].rsplit(['/', '\\']).next().unwrap_or(&argv[0]);
        sh.arg0 = base.strip_suffix(".exe").or_else(|| base.strip_suffix(".EXE")).unwrap_or(base).to_string();
        return interactive::run(sh, toplevel, norc, rcfile);
    }
    let base = argv[0].rsplit(['/', '\\']).next().unwrap_or(&argv[0]);
    sh.arg0 = base.strip_suffix(".exe").or_else(|| base.strip_suffix(".EXE")).unwrap_or(base).to_string();
    sh.script_name = sh.arg0.clone();
    if restricted {
        sh.restrict();
    }
    sh.run_stdin()
}

/// Locate a script argument: as given (relative to cwd), else on PATH like
/// bash does for names without a slash.
fn find_script(sh: &Shell, name: &str) -> Option<PathBuf> {
    let p = qcore::resolve(&sh.cwd, name);
    if p.is_file() {
        return Some(p);
    }
    if !name.contains(['/', '\\']) {
        for d in shell::lookup::split_path_list(&sh.get("PATH").unwrap_or_default()) {
            let c = Path::new(&d).join(name);
            if c.is_file() {
                return Some(c);
            }
        }
    }
    None
}

/// Source a file into the shell, ignoring errors (startup files).
pub fn source_file(sh: &mut Shell, p: &Path) {
    if let Ok(b) = std::fs::read(p) {
        let src = shell::exec::decode_script(b);
        let saved = std::mem::replace(&mut sh.script_name, qcore::display_path(p));
        let saved_line = sh.lineno;
        sh.lineno = 1;
        let in_rc = std::mem::replace(&mut sh.in_rc, true);
        let r = sh.eval_string(&src);
        sh.in_rc = in_rc;
        match r {
            Ok(s) => sh.status = s,
            Err(Ctl::Exit(s)) => exit(s),
            Err(_) => {}
        }
        sh.lineno = saved_line;
        sh.script_name = saved;
    }
}

/// `qpsh --install [--all] [DIR]`: put qpsh.exe and hardlinks for sh,
/// bash, make and every applet into DIR (default %USERPROFILE%\.qpsh\bin).
fn install(args: &[String]) -> i32 {
    let mut all = false;
    let mut dir: Option<PathBuf> = None;
    for a in args {
        match a.as_str() {
            "--all" => all = true,
            _ => dir = Some(PathBuf::from(a)),
        }
    }
    let dir = dir.unwrap_or_else(|| {
        let home = std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into());
        PathBuf::from(home).join(".qpsh").join("bin")
    });
    let mut out = std::io::stdout();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        let _ = writeln!(out, "qpsh: cannot create {}: {e}", dir.display());
        return 1;
    }
    let exe = shell::exec::global().exe.clone();
    let target = dir.join("qpsh.exe");
    let same = std::fs::canonicalize(&exe).ok() == std::fs::canonicalize(&target).ok();
    if !same {
        // Replace a running copy: rename it away first (Windows allows that).
        if target.exists() {
            let old = dir.join("qpsh.old.exe");
            let _ = std::fs::remove_file(&old);
            let _ = std::fs::rename(&target, &old);
        }
        if let Err(e) = std::fs::copy(&exe, &target) {
            let _ = writeln!(out, "qpsh: cannot copy to {}: {e}", target.display());
            return 1;
        }
    }
    let sys32 = PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())).join("System32");
    let mut names: Vec<&str> = vec!["sh", "bash", "make", "gmake", "doas"];
    names.extend(applets::names());
    names.extend(envimport::PROVIDED_TOOLS.iter().map(|(c, _)| *c));
    let (mut linked, mut skipped) = (0, Vec::new());
    for n in names {
        // link.exe would shadow MSVC's linker for CMake, meson, ... And a
        // perl.exe that only gets one makes others believe that there is one.
        if shell::lookup::WEAK_APPLETS.contains(&n) || envimport::PROVIDED_TOOLS.iter().any(|(c, _)| *c == n) {
            // Early versions did install it.
            let old = dir.join(format!("{n}.exe"));
            if std::fs::read(&old).is_ok_and(|b| b.windows(14).any(|w| w == b"QPSH_NOARGCONV")) {
                let _ = std::fs::remove_file(&old);
            }
            continue;
        }
        if !all && sys32.join(format!("{n}.exe")).exists() {
            // Keep Windows' own find/sort/timeout/... for cmd scripts;
            // inside qpsh the applet is used anyway.
            skipped.push(n);
            continue;
        }
        let link = dir.join(format!("{n}.exe"));
        if link.exists() {
            let old = dir.join(format!("{n}.old.exe"));
            let _ = std::fs::remove_file(&old);
            if std::fs::remove_file(&link).is_err() {
                let _ = std::fs::rename(&link, &old);
            }
        }
        if std::fs::hard_link(&target, &link).is_err() && std::fs::copy(&target, &link).is_err() {
            let _ = writeln!(out, "qpsh: warning: could not create {}", link.display());
            continue;
        }
        linked += 1;
    }
    // What an earlier version had in another place comes along now, not when
    // the first shell starts.
    organic::conda::cache_root();
    let d = dir.display();
    let _ = writeln!(out, "Installed qpsh to {d} ({linked} commands linked).");
    if !skipped.is_empty() {
        let _ = writeln!(out, "Not linked (would shadow Windows tools for cmd scripts; use --all to force): {}", skipped.join(" "));
    }
    let on_path = std::env::var("PATH").unwrap_or_default().split(';').any(|p| Path::new(p) == dir.as_path());
    if !on_path {
        let _ = writeln!(out, "\nAdd it to your user PATH (appending keeps Windows tools first outside qpsh):");
        let _ = writeln!(out, "  [Environment]::SetEnvironmentVariable('Path', [Environment]::GetEnvironmentVariable('Path','User') + ';{d}', 'User')");
    }
    let _ = writeln!(out, "\nWindows Terminal profile (Settings > Open JSON file > profiles.list):");
    let _ = writeln!(out, "  {{ \"name\": \"qpsh\", \"commandline\": \"{}\", \"icon\": \"\\u2328\", \"startingDirectory\": \"%USERPROFILE%\" }}", target.display().to_string().replace('\\', "\\\\"));
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_from_perl() {
        let run = |line: &str| perl_command(&format!("C:/q/qpsh.exe --perl -c {line}"), &[]);
        let c = |s: &str| vec!["qpsh".to_string(), "-c".into(), s.into()];
        // system("echo a | cat"): Perl puts the command in quotes.
        assert_eq!(run(r#""echo a | cat""#), c("echo a | cat"));
        assert_eq!(run(r#"echo "$HOME" x | cat"#), c(r#"echo "$HOME" x | cat"#));
        // A program's own name in quotes.
        let me = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        assert_eq!(run(&format!("\"{me}\"")), ["qpsh", "-c", "\"$@\"", "qpsh", &me]);
        // system("./x", "a b"): a list.
        let words = ["./x".to_string(), "a b".into()];
        assert_eq!(perl_command("qpsh.exe --perl -c ./x a b", &words), ["qpsh", "-c", "\"$@\"", "qpsh", "./x", "a b"]);
    }
}
