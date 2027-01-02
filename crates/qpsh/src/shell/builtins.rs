//! Shell builtins.

use super::exec::{global, BuiltinFn, Ctl, Ref, Shell, R};
use super::io::{read_record, Fd};
use super::lookup::{self, Resolved};
use super::parser::is_name;
use super::vars::{Case, Value, Var};
use std::io::{Read, Write};
use std::sync::Arc;

pub fn special(name: &str) -> Option<BuiltinFn> {
    Some(match name {
        ":" => b_true,
        "." | "source" => b_source,
        "break" => b_break,
        "continue" => b_continue,
        "eval" => b_eval,
        "exec" => b_exec,
        "exit" => b_exit,
        "logout" => b_logout,
        "export" => b_export,
        "readonly" => b_readonly,
        "return" => b_return,
        "set" => b_set,
        "shift" => b_shift,
        "times" => b_times,
        "trap" => b_trap,
        "unset" => b_unset,
        _ => return None,
    })
}

/// bash's internal_getopt check: an option letter not in `valid` (a
/// letter followed by `:` takes an argument) gives "NAME: -X: invalid
/// option" and the usage line, status 2. `--` and a lone `-` end options.
fn check_opts(sh: &Shell, argv: &[String], valid: &str, usage: &str) -> Result<(), i32> {
    let mut i = 1;
    while let Some(a) = argv.get(i) {
        if a == "--" || !a.starts_with('-') || a.len() < 2 {
            break;
        }
        let cs: Vec<char> = a[1..].chars().collect();
        let mut k = 0;
        while k < cs.len() {
            let c = cs[k];
            match valid.find(c) {
                Some(at) if valid[at + 1..].starts_with(':') => {
                    if k + 1 == cs.len() {
                        i += 1;
                    }
                    break;
                }
                Some(_) => k += 1,
                None => {
                    sh.error(format!("{}: -{c}: invalid option", argv[0]));
                    usage_line(sh, &argv[0], usage);
                    return Err(2);
                }
            }
        }
        i += 1;
    }
    Ok(())
}

/// "NAME: usage: ..." on stderr, without the script/line prefix (bash).
fn usage_line(sh: &Shell, name: &str, usage: &str) {
    if !usage.is_empty() {
        let _ = writeln!(sh.stderr(), "{name}: usage: {usage}");
    }
}

pub fn regular(name: &str) -> Option<BuiltinFn> {
    Some(match name {
        "true" => b_true,
        "false" => b_false,
        "__qpsh_test_panic" => b_test_panic,
        "echo" => b_echo,
        "printf" => b_printf,
        "test" | "[" => b_test,
        "cd" | "chdir" => b_cd,
        "pwd" => b_pwd,
        "read" => b_read,
        "alias" => b_alias,
        "unalias" => b_unalias,
        "type" => b_type,
        "command" => b_command,
        "doas" => crate::doas::doas,
        "builtin" => b_builtin,
        "hash" => b_hash,
        "getopts" => b_getopts,
        "wait" => b_wait,
        "jobs" => b_jobs,
        "fg" => b_fg,
        "bg" => b_bg,
        "enable" => b_enable,
        "disown" => b_disown,
        "kill" => b_kill,
        "umask" => b_umask,
        "ulimit" => b_ulimit,
        "local" => b_local,
        "declare" | "typeset" => b_declare,
        "let" => b_let,
        "shopt" => b_shopt,
        "history" => b_history,
        "fc" => b_fc,
        "pushd" => b_pushd,
        "popd" => b_popd,
        "dirs" => b_dirs,
        "mapfile" | "readarray" => b_mapfile,
        "help" => b_help,
        "caller" => b_caller,
        "sh" | "bash" | "qpsh" | "dash" | "ash" => b_sh,
        "make" | "gmake" | "mingw32-make" => b_make,
        "vsenv" | "vcvars" | "msvc" => b_vsenv,
        "oneapi" | "setvars" => b_oneapi,
        "batenv" => b_batenv,
        "cygpath" => b_cygpath,
        "complete" => super::complete::b_complete,
        "compgen" => super::complete::b_compgen,
        "compopt" => super::complete::b_compopt,
        "bind" | "suspend" => b_true,
        _ => return None,
    })
}

pub const BUILTIN_NAMES: &[&str] = &[
    ":", ".", "source", "break", "continue", "eval", "exec", "exit", "logout", "export", "readonly", "return", "set",
    "shift", "times", "trap", "unset", "true", "false", "echo", "printf", "test", "[", "cd", "pwd", "read", "alias",
    "unalias", "type", "command", "doas", "builtin", "hash", "getopts", "wait", "jobs", "fg", "bg", "disown", "kill", "umask",
    "ulimit", "local", "declare", "typeset", "let", "shopt", "history", "fc", "pushd", "popd", "dirs", "mapfile", "readarray",
    "help", "caller", "enable", "sh", "bash", "qpsh", "make", "vsenv", "oneapi", "batenv", "cygpath", "complete", "compgen", "compopt",
    "bind", "suspend",
];

fn out(sh: &Shell, s: &str) -> i32 {
    let mut w = sh.stdout();
    match w.write_all(&qcore::bytes::raw(s)) {
        Ok(_) => 0,
        Err(e) => {
            if !qcore::is_broken_pipe(&e) {
                sh.error(format!("write error: {}", qcore::strerror(&e)));
            }
            1
        }
    }
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || "-_./=:,+@%".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn b_true(_sh: &mut Shell, _a: &[String]) -> R {
    Ok(0)
}

fn b_false(_sh: &mut Shell, _a: &[String]) -> R {
    Ok(1)
}

// ------------------------------------------------------------ echo / printf / test

fn b_echo(sh: &mut Shell, argv: &[String]) -> R {
    let mut i = 1;
    let mut newline = true;
    let mut esc = sh.opts.xpg_echo;
    while i < argv.len() {
        let a = &argv[i];
        if a.len() > 1 && a.starts_with('-') && a[1..].chars().all(|c| "neE".contains(c)) {
            for c in a[1..].chars() {
                match c {
                    'n' => newline = false,
                    'e' => esc = true,
                    _ => esc = false,
                }
            }
            i += 1;
        } else {
            break;
        }
    }
    let mut buf: Vec<u8> = Vec::with_capacity(64);
    let mut stop = false;
    for (k, a) in argv[i..].iter().enumerate() {
        if k > 0 {
            buf.push(b' ');
        }
        if esc {
            if echo_escapes(&qcore::bytes::raw(a), &mut buf) {
                stop = true;
                break;
            }
        } else {
            buf.extend_from_slice(&qcore::bytes::raw(a));
        }
    }
    if newline && !stop {
        buf.push(b'\n');
    }
    let mut w = sh.stdout();
    match w.write_all(&buf) {
        Ok(_) => Ok(0),
        Err(e) => {
            if !qcore::is_broken_pipe(&e) {
                sh.error(format!("echo: write error: {}", qcore::strerror(&e)));
            }
            Ok(1)
        }
    }
}

/// Returns true if `\c` was seen (stop output).
fn echo_escapes(b: &[u8], out: &mut Vec<u8>) -> bool {
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 >= b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        i += 1;
        let c = b[i];
        i += 1;
        match c {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'a' => out.push(7),
            b'b' => out.push(8),
            b'e' | b'E' => out.push(0x1b),
            b'f' => out.push(12),
            b'v' => out.push(11),
            b'\\' => out.push(b'\\'),
            b'c' => return true,
            b'0' => {
                let mut v = 0u32;
                let mut k = 0;
                while k < 3 && i < b.len() && (b'0'..=b'7').contains(&b[i]) {
                    v = v * 8 + (b[i] - b'0') as u32;
                    i += 1;
                    k += 1;
                }
                out.push(v as u8);
            }
            b'x' => {
                let mut v = 0u32;
                let mut k = 0;
                while k < 2 && i < b.len() && b[i].is_ascii_hexdigit() {
                    v = v * 16 + (b[i] as char).to_digit(16).unwrap();
                    i += 1;
                    k += 1;
                }
                if k == 0 {
                    out.extend_from_slice(b"\\x");
                } else {
                    out.push(v as u8);
                }
            }
            b'u' | b'U' => {
                let max = if c == b'u' { 4 } else { 8 };
                let mut v = 0u32;
                let mut k = 0;
                while k < max && i < b.len() && b[i].is_ascii_hexdigit() {
                    v = v * 16 + (b[i] as char).to_digit(16).unwrap();
                    i += 1;
                    k += 1;
                }
                if let Some(ch) = char::from_u32(v) {
                    let mut tmp = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut tmp).as_bytes());
                }
            }
            other => {
                out.push(b'\\');
                out.push(other);
            }
        }
    }
    false
}

fn applet(sh: &mut Shell, name: &str, argv: &[String]) -> i32 {
    match crate::applets::find(name) {
        Some((f, canon)) => crate::host::run_applet(sh, f, canon, argv),
        None => {
            sh.error(format!("{name}: applet not available"));
            2
        }
    }
}

/// The same for a tool that is a built-in command in bash.
fn builtin_applet(sh: &mut Shell, name: &str, argv: &[String]) -> i32 {
    sh.as_builtin = true;
    let st = applet(sh, name, argv);
    sh.as_builtin = false;
    st
}

impl Shell {
    pub fn run_test(&mut self, argv: &[String]) -> i32 {
        builtin_applet(self, "test", argv)
    }
}

/// Hidden: panics on purpose, to test that a panic stays contained
/// (`access-violation`: a real crash, for the crash message).
fn b_test_panic(_sh: &mut Shell, argv: &[String]) -> R {
    if argv.get(1).map(|s| s.as_str()) == Some("access-violation") {
        crate::sys::raise_access_violation();
    }
    panic!("test panic ({})", argv.get(1).map(|s| s.as_str()).unwrap_or("no reason"));
}

/// `[ -n "$x" ]`, `[ "$a" = b ]`, `[ $i -lt 5 ]`: most tests there are.
/// None: something else, or a number that isn't plain.
fn quick_test(argv: &[String]) -> Option<bool> {
    let args = match argv[1..].split_last() {
        Some((end, a)) if argv[0] == "[" => {
            if end != "]" {
                return None;
            }
            a
        }
        _ => &argv[1..],
    };
    let number = super::arith::decimal;
    match args {
        [op, a] => match op.as_str() {
            "-n" => Some(!a.is_empty()),
            "-z" => Some(a.is_empty()),
            _ => None,
        },
        [l, op, r] => Some(match op.as_str() {
            "=" | "==" => l == r,
            "!=" => l != r,
            "-eq" => number(l)? == number(r)?,
            "-ne" => number(l)? != number(r)?,
            "-lt" => number(l)? < number(r)?,
            "-le" => number(l)? <= number(r)?,
            "-gt" => number(l)? > number(r)?,
            "-ge" => number(l)? >= number(r)?,
            _ => return None,
        }),
        _ => None,
    }
}

fn b_test(sh: &mut Shell, argv: &[String]) -> R {
    if let Some(v) = quick_test(argv) {
        return Ok(!v as i32);
    }
    // -v needs the shell's variables (arrays too): evaluate it here and
    // give test an operand with the same truth.
    let mut args = argv.to_vec();
    let end = if argv[0] == "[" && args.last().is_some_and(|a| a == "]") { args.len() - 1 } else { args.len() };
    let mut i = 1;
    while i + 1 < end {
        let unary_pos = i == 1 || matches!(args[i - 1].as_str(), "!" | "-a" | "-o" | "(");
        if args[i] == "-o" && unary_pos && end - 1 > i && (i + 2 == end || matches!(args[i + 2].as_str(), "-a" | "-o" | ")")) {
            let on = sh.option_on(&args[i + 1].clone());
            args[i] = "-n".into();
            args[i + 1] = if on { "1".into() } else { String::new() };
            i += 2;
            continue;
        }
        if args[i] == "-v" && unary_pos && end - 1 > i {
            let set = sh.is_set_expr(&args[i + 1].clone());
            args[i] = "-n".into();
            args[i + 1] = if set { "1".into() } else { String::new() };
            i += 2;
            continue;
        }
        i += 1;
    }
    Ok(builtin_applet(sh, if argv[0] == "[" { "[" } else { "test" }, &args))
}

fn b_printf(sh: &mut Shell, argv: &[String]) -> R {
    const USAGE: &str = "printf [-v var] format [arguments]";
    if argv.get(1).is_some_and(|a| a != "--help" && a != "--version") {
        if let Err(st) = check_opts(sh, argv, "v:", USAGE) {
            return Ok(st);
        }
    }
    if argv.len() < 2 || (argv[1] == "-v" && argv.len() < 4) {
        if argv.len() == 2 {
            sh.error("printf: -v: option requires an argument");
        }
        usage_line(sh, "printf", USAGE);
        return Ok(2);
    }
    if argv.len() >= 3 && argv[1] == "-v" {
        let var = argv[2].clone();
        if !sh.valid_target(&var) {
            sh.error(format!("printf: `{var}': not a valid identifier"));
            return Ok(2);
        }
        let buf = Arc::new(std::sync::Mutex::new(Vec::new()));
        let saved = sh.fds.get(1).cloned();
        sh.fds.set(1, Some(Fd::Buffer(buf.clone())));
        let mut args = vec!["printf".to_string()];
        args.extend(argv[3..].iter().cloned());
        let st = builtin_applet(sh, "printf", &args);
        sh.fds.set(1, saved);
        let st = printf_counts(sh, st);
        let v = qcore::bytes::text(std::mem::take(&mut *buf.lock().unwrap()));
        if let Err(e) = sh.set_target(&var, v) {
            sh.error(from_builtin("printf", e));
            return Ok(1);
        }
        return Ok(st);
    }
    let st = builtin_applet(sh, "printf", argv);
    Ok(printf_counts(sh, st))
}

/// What `%n` counted, into its variables.
fn printf_counts(sh: &mut Shell, st: i32) -> i32 {
    let mut st = st;
    for (name, n) in qutils::printf::take_counts() {
        if !sh.valid_target(&name) {
            sh.error(format!("printf: `{name}': not a valid identifier"));
            st = 1;
        } else if let Err(e) = sh.set_target(&name, n.to_string()) {
            sh.error(e);
        }
    }
    st
}

// ------------------------------------------------------------ cd / pwd / dirs

/// The name of the builtin that changes the directory, for its messages.
struct Cd<'a> {
    name: &'a str,
    /// -P: the path without symbolic links.
    physical: bool,
    print: bool,
}

const CD: Cd = Cd { name: "cd", physical: false, print: false };

/// Whether every folder that a `..` of `t` leaves is there: `cd nope/..`
/// fails, although the path without the two parts is fine.
fn dots_ok(cwd: &std::path::Path, t: &str) -> bool {
    let t = qcore::to_slash(t);
    let mut at = 0;
    while let Some(i) = t[at..].find("..") {
        let i = at + i;
        at = i + 2;
        let whole = (i == 0 || t.as_bytes()[i - 1] == b'/') && t.as_bytes().get(i + 2).is_none_or(|&c| c == b'/');
        if whole && !t[..i].trim_end_matches('/').is_empty() && !qcore::resolve(cwd, &t[..i]).is_dir() {
            return false;
        }
    }
    true
}

/// `t` from `cwd` with symbolic links followed at each step.
fn physical_path(cwd: &std::path::Path, t: &str) -> Option<std::path::PathBuf> {
    let t = qcore::to_slash(t);
    if qcore::is_absolute(&t) && !t.contains("..") {
        return std::fs::canonicalize(qcore::resolve(cwd, &t)).ok();
    }
    let (mut p, rest) = if qcore::is_absolute(&t) {
        let root = qcore::resolve(cwd, &t).ancestors().last()?.to_path_buf();
        (root, t.find('/').map_or("", |i| &t[i..]).to_string())
    } else {
        (std::fs::canonicalize(cwd).ok()?, t)
    };
    for c in rest.split('/').filter(|c| !c.is_empty() && *c != ".") {
        if c == ".." {
            p.pop();
        } else {
            p = std::fs::canonicalize(p.join(c)).ok()?;
        }
    }
    Some(p)
}

fn change_dir(sh: &mut Shell, target: &str, cd: &Cd) -> R {
    let mut t = target.to_string();
    let b = t.as_bytes();
    if b.len() == 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        t.push('/');
    }
    let mut print = cd.print;
    let mut cand = None;
    if !t.is_empty() && !qcore::is_absolute(&t) && !t.starts_with("./") && !t.starts_with("../") && t != "." && t != ".." {
        if let Some(cdpath) = sh.get("CDPATH") {
            for d in lookup::split_path_list(&cdpath) {
                let p = qcore::resolve(&qcore::resolve(&sh.cwd, &d), &t);
                if p.is_dir() {
                    cand = Some(p);
                    print = true;
                    break;
                }
            }
        }
    }
    let mut p = cand.unwrap_or_else(|| qcore::resolve(&sh.cwd, &t));
    if cd.physical {
        if let Some(q) = physical_path(&sh.cwd, &p.to_string_lossy()).filter(|_| print).or_else(|| physical_path(&sh.cwd, &t)) {
            p = q;
        }
    }
    let new = super::exec::normalize_cwd(&qcore::display_path(&p));
    // The working directory as it is on disk (a:b is a\u{F03A}b there).
    let new_fs = qcore::to_fs_path(std::path::PathBuf::from(&new));
    let what = match crate::sys::file_attributes(&new_fs) {
        Some(_) if t.contains("..") && !dots_ok(&sh.cwd, &t) => "No such file or directory",
        Some(a) if a & crate::sys::FILE_ATTRIBUTE_DIRECTORY != 0 => "",
        Some(_) => "Not a directory",
        None => "No such file or directory",
    };
    if !what.is_empty() {
        sh.error(format!("{}: {target}: {what}", cd.name));
        return Ok(1);
    }
    let old = qcore::display_path(&sh.cwd);
    sh.cwd = new_fs;
    let _ = sh.set_exported("OLDPWD", old);
    let _ = sh.set_exported("PWD", new.clone());
    crate::envimport::organic_refresh(sh);
    if print {
        out(sh, &format!("{new}\n"));
    }
    Ok(0)
}

/// In a restricted shell: says that `what` isn't allowed.
fn restricted(sh: &Shell, what: &str) -> bool {
    if sh.opts.restricted {
        sh.error(format!("{what}: restricted"));
    }
    sh.opts.restricted
}

fn b_cd(sh: &mut Shell, argv: &[String]) -> R {
    if restricted(sh, "cd") {
        return Ok(1);
    }
    if let Err(st) = check_opts(sh, argv, "LPe@", "cd [-L|[-P [-e]] [-@]] [dir]") {
        return Ok(st);
    }
    let mut args = &argv[1..];
    let mut cd = Cd { physical: sh.opts.physical, ..CD };
    while let Some(a) = args.first().filter(|a| a.starts_with('-') && a.len() > 1) {
        args = &args[1..];
        if a == "--" {
            break;
        }
        if let Some(c) = a.chars().rev().find(|c| matches!(c, 'L' | 'P')) {
            cd.physical = c == 'P';
        }
    }
    if args.len() > 1 {
        sh.error("cd: too many arguments");
        return Ok(1);
    }
    let var = match args.first().map(String::as_str) {
        None => "HOME",
        Some("-") => {
            cd.print = true;
            "OLDPWD"
        }
        Some(a) => return change_dir(sh, a, &cd),
    };
    match sh.get(var) {
        Some(d) => change_dir(sh, &d, &cd),
        None => {
            sh.error(format!("cd: {var} not set"));
            Ok(1)
        }
    }
}

fn b_pwd(sh: &mut Shell, argv: &[String]) -> R {
    let mut p = qcore::display_path(&sh.cwd);
    let last = argv[1..].iter().filter(|a| a.starts_with('-')).flat_map(|a| a.chars()).rfind(|c| matches!(c, 'L' | 'P'));
    if last.map_or(sh.opts.physical, |c| c == 'P') {
        if let Ok(c) = std::fs::canonicalize(&sh.cwd) {
            p = qcore::display_path(&c);
        }
    }
    Ok(out(sh, &format!("{p}\n")))
}

/// +N and -N of pushd, popd and dirs: which entry of the list (0 is the
/// current directory).
fn stack_index(a: &str, len: usize) -> Option<Result<usize, ()>> {
    let n: usize = a.get(1..).filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))?.parse().unwrap_or(usize::MAX);
    match a.as_bytes()[0] {
        b'+' => Some(if n < len { Ok(n) } else { Err(()) }),
        b'-' => Some(if n < len { Ok(len - 1 - n) } else { Err(()) }),
        _ => None,
    }
}

/// No such entry: bash's two messages.
fn stack_error(sh: &Shell, name: &str, a: &str) -> i32 {
    if sh.dirstack.is_empty() {
        sh.error(format!("{name}: directory stack empty"));
    } else {
        sh.error(format!("{name}: {a}: directory stack index out of range"));
    }
    1
}

const PUSHD_USAGE: &str = "pushd [-n] [+N | -N | dir]";
const POPD_USAGE: &str = "popd [-n] [+N | -N]";

fn b_pushd(sh: &mut Shell, argv: &[String]) -> R {
    let len = sh.dirstack.len() + 1;
    let (mut stay, mut i, mut turn) = (false, 1, None);
    while let Some(a) = argv.get(i) {
        match stack_index(a, len) {
            Some(Ok(n)) => turn = Some(n),
            Some(Err(())) => return Ok(stack_error(sh, "pushd", a)),
            None if a == "-n" => stay = true,
            None if a == "--" => {
                i += 1;
                break;
            }
            None if a.starts_with('-') && a.len() > 1 => {
                sh.error(format!("pushd: {a}: invalid number"));
                usage_line(sh, "pushd", PUSHD_USAGE);
                return Ok(2);
            }
            None => break,
        }
        i += 1;
    }
    if argv.len() > i + 1 {
        sh.error("pushd: too many arguments");
        return Ok(1);
    }
    let cur = sh.cwd.clone();
    match (argv.get(i), turn) {
        (Some(d), _) if stay => sh.dirstack.push(std::path::PathBuf::from(d)),
        (Some(d), _) => {
            let st = change_dir(sh, d, &Cd { name: "pushd", physical: sh.opts.physical, ..CD })?;
            if st != 0 {
                return Ok(st);
            }
            sh.dirstack.push(cur);
        }
        // Entry N becomes the current directory, the ones before it go to
        // the other end.
        (None, Some(n)) => {
            let mut all: Vec<std::path::PathBuf> = std::iter::once(cur).chain(sh.dirstack.iter().rev().cloned()).collect();
            all.rotate_left(n);
            if !stay {
                let st = change_dir(sh, &qcore::display_path(&all[0]), &Cd { name: "pushd", physical: sh.opts.physical, ..CD })?;
                if st != 0 {
                    return Ok(st);
                }
            }
            sh.dirstack = all[1..].iter().rev().cloned().collect();
        }
        (None, None) => {
            let Some(top) = sh.dirstack.last().cloned() else {
                sh.error("pushd: no other directory");
                return Ok(1);
            };
            if !stay {
                let st = change_dir(sh, &qcore::display_path(&top), &Cd { name: "pushd", physical: sh.opts.physical, ..CD })?;
                if st != 0 {
                    return Ok(st);
                }
                sh.dirstack.pop();
                sh.dirstack.push(cur);
            }
        }
    }
    b_dirs(sh, &["dirs".into()])
}

fn b_popd(sh: &mut Shell, argv: &[String]) -> R {
    let len = sh.dirstack.len() + 1;
    let (mut stay, mut at) = (false, 0);
    for a in &argv[1..] {
        match stack_index(a, len) {
            Some(Ok(n)) => at = n,
            Some(Err(())) => return Ok(stack_error(sh, "popd", a)),
            None if a == "-n" => stay = true,
            None if a == "--" => break,
            None => {
                sh.error(format!("popd: {a}: invalid {}", if a.starts_with('-') { "number" } else { "argument" }));
                usage_line(sh, "popd", POPD_USAGE);
                return Ok(2);
            }
        }
    }
    let Some(top) = sh.dirstack.last().cloned() else {
        sh.error("popd: directory stack empty");
        return Ok(1);
    };
    if at == 0 && !stay {
        let st = change_dir(sh, &qcore::display_path(&top), &Cd { name: "popd", physical: sh.opts.physical, ..CD })?;
        if st != 0 {
            return Ok(st);
        }
    }
    let k = sh.dirstack.len() - at.max(1);
    sh.dirstack.remove(k);
    b_dirs(sh, &["dirs".into()])
}

fn b_dirs(sh: &mut Shell, argv: &[String]) -> R {
    let (mut long, mut lines, mut numbered, mut pick) = (false, false, false, None::<usize>);
    for a in &argv[1..] {
        match a.as_str() {
            "-c" => {
                sh.dirstack.clear();
                return Ok(0);
            }
            "-l" => long = true,
            "-p" => lines = true,
            "-v" => {
                lines = true;
                numbered = true;
            }
            _ => match stack_index(a, sh.dirstack.len() + 1) {
                Some(Ok(n)) => pick = Some(n),
                Some(Err(())) => return Ok(stack_error(sh, "dirs", &a[1..])),
                None => {
                    sh.error(format!("dirs: {a}: invalid {}", if a.starts_with('-') { "number" } else { "option" }));
                    usage_line(sh, "dirs", "dirs [-clpv] [+N] [-N]");
                    return Ok(2);
                }
            },
        }
    }
    // ~ for $HOME and paths under it (not for a mere name prefix).
    let home = qcore::to_slash(&sh.get("HOME").unwrap_or_default()).trim_end_matches('/').to_string();
    let abbrev = |p: &str| -> String {
        if long || home.is_empty() {
            return p.to_string();
        }
        let (pl, hl) = (p.to_ascii_lowercase(), home.to_ascii_lowercase());
        if pl == hl {
            "~".into()
        } else if pl.starts_with(&hl) && pl.as_bytes().get(hl.len()) == Some(&b'/') {
            format!("~{}", &p[home.len()..])
        } else {
            p.to_string()
        }
    };
    let mut v = vec![abbrev(&qcore::display_path(&sh.cwd))];
    for d in sh.dirstack.iter().rev() {
        v.push(abbrev(&qcore::display_path(d)));
    }
    if let Some(d) = pick.and_then(|n| v.get(n)) {
        let s = format!("{d}\n");
        return Ok(out(sh, &s));
    }
    let s = if numbered {
        v.iter().enumerate().map(|(i, d)| format!("{i:2}  {d}\n")).collect()
    } else if lines {
        v.iter().map(|d| format!("{d}\n")).collect()
    } else {
        format!("{}\n", v.join(" "))
    };
    Ok(out(sh, &s))
}

// ------------------------------------------------------------ read / mapfile

/// Split a line read by `read` (chars with their "escaped" flag: an
/// escaped char never separates or gets trimmed). The last of `nvars`
/// variables gets the rest of the line, trailing IFS whitespace removed,
/// and a single trailing IFS delimiter too when it is the only one left.
fn split_read(chars: &[(char, bool)], ifs: &str, nvars: usize) -> Vec<String> {
    let is_ws = |(c, e): (char, bool)| !e && (c == ' ' || c == '\t' || c == '\n') && ifs.contains(c);
    let is_sep = |(c, e): (char, bool)| !e && ifs.contains(c);
    let text = |s: &[(char, bool)]| s.iter().map(|(c, _)| *c).collect::<String>();
    let mut i = 0;
    while i < chars.len() && is_ws(chars[i]) {
        i += 1;
    }
    let mut fields = Vec::new();
    while i < chars.len() {
        if fields.len() + 1 == nvars {
            // One more field and what separates it: that field. More: all of
            // it, but for blanks at the end.
            let mut end = i;
            while end < chars.len() && !is_sep(chars[end]) {
                end += 1;
            }
            let mut next = end;
            while next < chars.len() && is_ws(chars[next]) {
                next += 1;
            }
            if next < chars.len() && is_sep(chars[next]) {
                next += 1;
                while next < chars.len() && is_ws(chars[next]) {
                    next += 1;
                }
            }
            if next < chars.len() {
                end = chars.len();
                while end > i && is_ws(chars[end - 1]) {
                    end -= 1;
                }
            }
            fields.push(text(&chars[i..end]));
            return fields;
        }
        let st = i;
        // A drive's colon (C:/x) is part of the field, as in expansion.
        let drive = |i: usize| chars[i].0 == ':' && i == st + 1 && chars[st].0.is_ascii_alphabetic() && matches!(chars.get(i + 1), Some(('/', _)) | Some(('\\', _)));
        while i < chars.len() && (!is_sep(chars[i]) || drive(i)) {
            i += 1;
        }
        fields.push(text(&chars[st..i]));
        // The separator: whitespace, at most one other delimiter, whitespace.
        while i < chars.len() && is_ws(chars[i]) {
            i += 1;
        }
        if i < chars.len() && is_sep(chars[i]) && !is_ws(chars[i]) {
            i += 1;
            while i < chars.len() && is_ws(chars[i]) {
                i += 1;
            }
        }
    }
    fields
}

/// How many bytes follow the first byte of a character.
fn rest_of_char(b: u8) -> usize {
    match b {
        0xC0..=0xDF => 1,
        0xE0..=0xEF => 2,
        0xF0..=0xF7 => 3,
        _ => 0,
    }
}

fn b_read(sh: &mut Shell, argv: &[String]) -> R {
    let mut raw = false;
    let mut prompt: Option<String> = None;
    let mut delim = b'\n';
    let mut nchars: Option<usize> = None;
    let mut exact = false;
    let mut array: Option<String> = None;
    let mut fdn = 0usize;
    let mut silent = false;
    let mut timeout_zero = false;
    let mut timeout: Option<std::time::Duration> = None;
    let mut i = 1;
    while i < argv.len() {
        let a = &argv[i];
        if !a.starts_with('-') || a == "-" {
            break;
        }
        if a == "--" {
            i += 1;
            break;
        }
        let mut chars = a[1..].chars().peekable();
        while let Some(c) = chars.next() {
            let mut val = || -> Option<String> {
                let rest: String = chars.by_ref().collect();
                if !rest.is_empty() {
                    Some(rest)
                } else {
                    i += 1;
                    argv.get(i).cloned()
                }
            };
            match c {
                'r' => raw = true,
                's' => silent = true,
                'e' => {}
                'p' => prompt = val(),
                'd' => delim = val().and_then(|s| qcore::bytes::raw(&s).first().copied()).unwrap_or(0),
                'n' => {
                    let v = val().unwrap_or_default();
                    let Ok(n) = v.parse() else {
                        sh.error(format!("read: {v}: invalid number"));
                        return Ok(1);
                    };
                    nchars = Some(n);
                }
                'N' => {
                    nchars = val().and_then(|s| s.parse().ok());
                    exact = true;
                }
                'a' => array = val(),
                'u' => {
                    let v = val().unwrap_or_default();
                    let Ok(n) = v.parse() else {
                        sh.error(format!("read: {v}: invalid file descriptor specification"));
                        return Ok(1);
                    };
                    fdn = n;
                }
                't' => {
                    let t = val();
                    match t.as_deref().and_then(|v| v.parse::<f64>().ok()).filter(|v| *v >= 0.0 && v.is_finite()) {
                        Some(v) if v == 0.0 => timeout_zero = true,
                        Some(v) => timeout = Some(std::time::Duration::from_secs_f64(v)),
                        None => {
                            sh.error(format!("read: {}: invalid timeout specification", t.unwrap_or_default()));
                            return Ok(1);
                        }
                    }
                }
                'i' => {
                    let _ = val();
                }
                _ => {
                    sh.error(format!("read: -{c}: invalid option"));
                    usage_line(sh, "read", "read [-ers] [-a array] [-d delim] [-i text] [-n nchars] [-N nchars] [-p prompt] [-t timeout] [-u fd] [name ...]");
                    return Ok(2);
                }
            }
        }
        i += 1;
    }
    let names: Vec<String> = argv[i..].to_vec();
    if let Some(n) = names.iter().find(|n| !sh.valid_target(n)).or(array.as_ref().filter(|a| !is_name(a))) {
        sh.error(format!("read: `{n}': not a valid identifier"));
        return Ok(1);
    }
    let fd = sh.fds.get(fdn).cloned();
    if let Some(p) = &prompt {
        if fd.as_ref().is_some_and(|f| f.is_console()) {
            let _ = sh.stderr().write_all(p.as_bytes());
        }
    }
    let console_mode = if silent && fd.as_ref().is_some_and(|f| f.is_console()) {
        if let Some(Fd::Handle(h)) = &fd {
            let m = crate::sys::console_mode(h.raw());
            if let Some(m) = m {
                crate::sys::set_console_mode(h.raw(), m & !crate::sys::ENABLE_ECHO_INPUT);
            }
            m.map(|m| (h.raw(), m))
        } else {
            None
        }
    } else {
        None
    };
    // -t 0: is input there? (without reading it)
    if timeout_zero {
        if let Some((h, m)) = console_mode {
            crate::sys::set_console_mode(h, m);
        }
        let nothing = match &fd {
            Some(Fd::Handle(h)) => crate::sys::pipe_available(h.raw()) == Some(0),
            f => f.is_none(),
        };
        return Ok(nothing as i32);
    }
    // Read a byte at a time: backslash-newline continues the line (with any
    // delimiter), an escaped byte is literal, -n/-N count characters.
    let mut bytes: Vec<u8> = Vec::new();
    let mut esc: Vec<bool> = Vec::new();
    let mut eof = false;
    let mut count = 0usize;
    let mut reader = crate::shell::io::ByteReader::new(fd.as_ref());
    reader.set_deadline(timeout.map(|t| std::time::Instant::now() + t));
    let res: std::io::Result<()> = (|| {
        loop {
            if nchars.is_some_and(|n| count >= n) {
                break;
            }
            let Some(b) = reader.next()? else {
                eof = true;
                break;
            };
            if !raw && b == b'\\' {
                match reader.next()? {
                    None => {
                        eof = true;
                        break;
                    }
                    Some(b'\n') => continue,
                    Some(n) => {
                        bytes.push(n);
                        esc.push(true);
                        if n & 0xC0 != 0x80 {
                            count += 1;
                        }
                        for _ in 0..rest_of_char(n) {
                            match reader.next()? {
                                Some(c) => {
                                    bytes.push(c);
                                    esc.push(true);
                                }
                                None => break,
                            }
                        }
                        continue;
                    }
                }
            }
            if !exact && b == delim {
                break;
            }
            // bash drops NUL bytes from what it reads.
            if b == 0 {
                continue;
            }
            bytes.push(b);
            esc.push(false);
            if b & 0xC0 != 0x80 {
                count += 1;
            }
            // The rest of its character, when it is the last one.
            if nchars.is_some_and(|n| count >= n) {
                for _ in 0..rest_of_char(b) {
                    match reader.next()? {
                        Some(c) => {
                            bytes.push(c);
                            esc.push(false);
                        }
                        None => break,
                    }
                }
            }
        }
        Ok(())
    })();
    reader.finish();
    if let Some((h, m)) = console_mode {
        crate::sys::set_console_mode(h, m);
        let _ = sh.stderr().write_all(b"\n");
    }
    // Timed out: what was read is assigned, the status is 128+SIGALRM.
    let timed_out = matches!(&res, Err(e) if e.kind() == std::io::ErrorKind::TimedOut);
    if let Err(e) = res {
        if !timed_out {
            sh.error(format!("read: {}", qcore::strerror(&e)));
            return Ok(1);
        }
    }
    if delim == b'\n' && bytes.last() == Some(&b'\r') && esc.last() == Some(&false) {
        bytes.pop();
        esc.pop();
    }
    let got_any = !(eof && bytes.is_empty());
    // Characters with the escaped flag of their first byte.
    let mut chars: Vec<(char, bool)> = Vec::with_capacity(bytes.len());
    {
        let mut at = 0;
        for part in bytes.utf8_chunks() {
            for c in part.valid().chars() {
                chars.push((c, esc[at]));
                at += c.len_utf8();
            }
            for &b in part.invalid() {
                chars.push((qcore::bytes::of_byte(b), esc[at]));
                at += 1;
            }
        }
    }
    let s: String = chars.iter().map(|(c, _)| *c).collect();
    let ifs = match sh.var("IFS") {
        Some(v) => v.value.as_ref().and_then(|v| v.scalar()).unwrap_or("").to_string(),
        None => " \t\n".into(),
    };
    let set_res = if let Some(arr) = array {
        let fields = if exact { Some(s).filter(|s| !s.is_empty()).into_iter().collect() } else { split_read(&chars, &ifs, usize::MAX) };
        sh.set_array(&arr, fields)
    } else if names.is_empty() {
        sh.set("REPLY", s)
    } else {
        // -N doesn't split.
        let fields = if exact { vec![s.clone()] } else { split_read(&chars, &ifs, names.len()) };
        let mut r = Ok(());
        for (k, n) in names.iter().enumerate() {
            if let Err(e) = sh.set_target(n, fields.get(k).cloned().unwrap_or_default()) {
                r = Err(e);
            }
        }
        r
    };
    if let Err(e) = set_res {
        if e.ends_with("readonly variable") {
            sh.error(e);
        } else {
            sh.error(format!("read: {e}"));
        }
        return Ok(1);
    }
    if timed_out {
        return Ok(142);
    }
    // 1 when the input ended before the delimiter (the variables are set).
    Ok(if got_any && (!eof || nchars.is_some_and(|n| count >= n)) { 0 } else { 1 })
}

fn b_mapfile(sh: &mut Shell, argv: &[String]) -> R {
    let mut delim = b'\n';
    let mut trim = false;
    let mut count = 0usize;
    let mut origin = 0i64;
    let mut skip = 0usize;
    let mut fdn = 0usize;
    let mut name = "MAPFILE".to_string();
    let (mut callback, mut quantum) = (None, 5000usize);
    // Options as getopt reads them: -td, and -t -d , alike.
    let mut i = 1;
    while i < argv.len() {
        let a = &argv[i];
        if a == "--" {
            i += 1;
            break;
        }
        if !a.starts_with('-') || a.len() < 2 {
            break;
        }
        let cs: Vec<char> = a[1..].chars().collect();
        let mut k = 0;
        while k < cs.len() {
            let c = cs[k];
            if c == 't' {
                trim = true;
                k += 1;
                continue;
            }
            if !"dnOsuCc".contains(c) {
                sh.error(format!("{}: -{c}: invalid option", argv[0]));
                usage_line(sh, &argv[0], &format!("{} [-d delim] [-n count] [-O origin] [-s count] [-t] [-u fd] [-C callback] [-c quantum] [array]", argv[0]));
                return Ok(2);
            }
            let rest: String = cs[k + 1..].iter().collect();
            let val = if !rest.is_empty() {
                rest
            } else {
                i += 1;
                argv.get(i).cloned().unwrap_or_default()
            };
            match c {
                'd' => delim = qcore::bytes::raw(&val).first().copied().unwrap_or(0),
                'n' => count = val.parse().unwrap_or(0),
                'O' => origin = val.parse().unwrap_or(0),
                's' => skip = val.parse().unwrap_or(0),
                'u' => fdn = val.parse().unwrap_or(0),
                'C' => callback = Some(val),
                _ => match val.parse() {
                    Ok(n) if n > 0 => quantum = n,
                    _ => {
                        sh.error(format!("{}: {val}: invalid callback quantum", argv[0]));
                        return Ok(1);
                    }
                },
            }
            break;
        }
        i += 1;
    }
    if let Some(a) = argv.get(i) {
        name = a.clone();
        if !is_name(a) {
            sh.error(format!("{}: `{a}': not a valid identifier", argv[0]));
            return Ok(1);
        }
    }
    let fd = sh.fds.get(fdn).cloned();
    let mut items = Vec::new();
    let mut n = 0;
    // Without -n it takes everything: no need to go record by record.
    let mut all = Vec::new();
    if count == 0 {
        let _ = crate::shell::io::FdReader::new(fd.as_ref()).read_to_end(&mut all);
    }
    let mut records = all.split_inclusive(|&b| b == delim);
    while let Some(mut r) = if count == 0 { records.next().map(<[u8]>::to_vec) } else { read_record(fd.as_ref(), delim).unwrap_or(None) } {
        let ended = r.last() == Some(&delim);
        if ended {
            r.pop();
        }
        n += 1;
        if n <= skip {
            continue;
        }
        if delim == b'\n' && r.last() == Some(&b'\r') {
            r.pop();
        }
        if !trim && ended && delim != 0 {
            r.push(delim);
        }
        let s = qcore::bytes::text(r);
        if let Some(c) = callback.as_ref().filter(|_| (items.len() + 1) % quantum == 0) {
            // It sees the array as it is so far.
            if let Err(e) = sh.set_array(&name, items.clone()) {
                sh.error(from_builtin(&argv[0], e));
                return Ok(1);
            }
            sh.eval_string(&format!("{c} {} {}", origin + items.len() as i64, crate::shell::exec::quote_for_trace(&s)))?;
        }
        items.push(s);
        if count > 0 && items.len() >= count {
            break;
        }
    }
    if origin == 0 {
        if let Err(e) = sh.set_array(&name, items) {
            sh.error(e);
            return Ok(1);
        }
    } else {
        for (k, it) in items.into_iter().enumerate() {
            let _ = sh.set_elem(&name, &(origin + k as i64).to_string(), it, false);
        }
    }
    Ok(0)
}

// ------------------------------------------------------------ variables

fn has_control(s: &str) -> bool {
    s.chars().any(|c| c.is_control() || qcore::bytes::byte_of(c).is_some())
}

/// $'...' with C escapes (bash's form for strings with control chars).
pub fn ansi_c_quote(s: &str) -> String {
    let mut o = String::from("$'");
    for c in s.chars() {
        match c {
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            '\r' => o.push_str("\\r"),
            '\x1b' => o.push_str("\\E"),
            '\x07' => o.push_str("\\a"),
            '\x08' => o.push_str("\\b"),
            '\x0c' => o.push_str("\\f"),
            '\x0b' => o.push_str("\\v"),
            '\\' => o.push_str("\\\\"),
            '\'' => o.push_str("\\'"),
            c if c.is_control() || qcore::bytes::byte_of(c).is_some() => o.push_str(&format!("\\{:03o}", c as u32 & 0xff)),
            c => o.push(c),
        }
    }
    o.push('\'');
    o
}

/// A value as declare -p writes it: "..." (or $'...' with control chars).
pub fn dq_value(v: &str) -> String {
    if has_control(v) {
        ansi_c_quote(v)
    } else {
        format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$").replace('`', "\\`"))
    }
}

pub fn assoc_key(k: &str) -> String {
    let special = k.is_empty() || k == "@" || k.starts_with(['~', '#']) || k.contains(":~") || k.contains("=~") || k.chars().any(|c| c.is_control() || " '\"\\|&;()<>!{}*[]?^$`".contains(c));
    if special { dq_value(k) } else { k.to_string() }
}

/// A variable's attributes as `declare` takes them, in bash's order.
pub fn attributes(v: &Var) -> String {
    let mut flags = String::new();
    let on = [
        ('a', matches!(v.value, Some(Value::Arr(_)))),
        ('A', matches!(v.value, Some(Value::Assoc(_)))),
        ('i', v.integer),
        ('n', v.nameref),
        ('r', v.readonly),
        ('x', v.exported),
        ('c', v.case == Some(Case::Capital)),
        ('l', v.case == Some(Case::Lower)),
        ('u', v.case == Some(Case::Upper)),
    ];
    flags.extend(on.iter().filter(|(_, on)| *on).map(|(c, _)| *c));
    flags
}

/// 'text', or $'text' for one with control characters.
pub fn single_quoted(v: &str) -> String {
    if v.chars().any(|c| c.is_control()) { ansi_c_quote(v) } else { alias_quote(v) }
}

pub fn print_var_decl(name: &str, v: &Var, cmd: &str) -> String {
    let flags = attributes(v);
    let flags = if flags.is_empty() { "--".to_string() } else { format!("-{flags}") };
    let empty_decl = v.declared_only && v.value.as_ref().is_some_and(|x| x.len() == 0);
    let val = match &v.value {
        _ if empty_decl => String::new(),
        None => String::new(),
        Some(Value::Str(s)) => format!("={}", dq_value(if v.nameref { super::exec::shown_ref(s) } else { s })),
        Some(Value::Arr(a)) => format!("=({})", a.iter().map(|(k, v)| format!("[{k}]={}", dq_value(v))).collect::<Vec<_>>().join(" ")),
        Some(Value::Assoc(m)) if m.is_empty() => "=()".into(),
        Some(Value::Assoc(m)) => format!("=({} )", crate::shell::vars::assoc_order(m).into_iter().map(|(k, v)| format!("[{}]={}", assoc_key(k), dq_value(v))).collect::<Vec<_>>().join(" ")),
    };
    format!("{cmd} {flags} {name}{val}\n")
}

/// Split "NAME=value" / "NAME+=value" / "NAME[k]=value".
fn split_decl(a: &str) -> (String, Option<(bool, String)>) {
    let (n, val) = decl_parts(a);
    (n.to_string(), val.map(|(append, v)| (append, v.to_string())))
}

/// The same, without a copy of them.
fn decl_parts(a: &str) -> (&str, Option<(bool, &str)>) {
    // (The key may have a `=` as well.)
    let eq = a.find(['=', '[']);
    let eq = match eq {
        Some(b) if a.as_bytes()[b] == b'[' => {
            let key = Some(b).filter(|b| is_name(&a[..*b])).and_then(|b| Some(b + super::vars::subscript_end(&a[b..])?)).unwrap_or(0);
            a[key..].find('=').map(|i| i + key)
        }
        eq => eq,
    };
    match eq {
        Some(i) => match a[..i].strip_suffix('+') {
            Some(n) => (n, Some((true, &a[i + 1..]))),
            None => (&a[..i], Some((false, &a[i + 1..]))),
        },
        None => (a, None),
    }
}

fn assign_decl(sh: &mut Shell, name: &str, val: Option<(bool, String)>) -> Result<(), String> {
    let (base, idx) = match name.find('[') {
        Some(b) if name.ends_with(']') => (&name[..b], Some(&name[b + 1..name.len() - 1])),
        _ => (name, None),
    };
    if !is_name(base) {
        return Err(format!("`{name}': not a valid identifier"));
    }
    if let Some((append, v)) = val {
        match idx {
            Some(k) => sh.set_elem(base, k, v, append)?,
            None => {
                if append {
                    sh.append(base, v)?;
                } else {
                    sh.set(base, v)?;
                }
            }
        }
    }
    Ok(())
}

fn b_export(sh: &mut Shell, argv: &[String]) -> R {
    if let Err(st) = check_opts(sh, argv, "aAfnp", "export [-fn] [name[=value] ...] or export -p") {
        return Ok(st);
    }
    let mut unexport = false;
    let mut funcs = false;
    // -a, or -A (true)
    let mut arrays = None;
    let mut names = Vec::new();
    let mut opts_done = false;
    for a in &argv[1..] {
        if !opts_done && names.is_empty() && a.starts_with('-') && a.len() > 1 {
            if a == "--" {
                opts_done = true;
                continue;
            }
            for c in a[1..].chars() {
                match c {
                    'n' => unexport = true,
                    'f' => funcs = true,
                    'a' | 'A' => arrays = Some(c == 'A'),
                    _ => {}
                }
            }
            continue;
        }
        names.push(a.as_str());
    }
    if funcs {
        let mut st = 0;
        for n in &names {
            if !sh.funcs.contains_key(*n) {
                sh.error(format!("export: {n}: not a function"));
                st = 1;
            } else if unexport {
                sh.unexport_function(n);
            } else {
                sh.export_function(n);
            }
        }
        return Ok(st);
    }
    if let Some(bad) = names.iter().find(|a| !is_name(decl_parts(a).0)) {
        // (Of `x[0]=1` bash names the element.)
        let n = decl_parts(bad).0;
        let shown = if n.split_once('[').is_some_and(|(b, _)| is_name(b)) { n } else { bad };
        sh.error(format!("export: `{shown}': not a valid identifier"));
        return Ok(1);
    }
    if names.is_empty() {
        let mut keys: Vec<&String> = sh.vars.iter().filter(|(_, v)| v.exported).map(|(k, _)| k).collect();
        keys.sort();
        let mut s = String::new();
        for k in keys {
            if is_name(k) {
                s.push_str(&print_var_decl(k, &sh.vars[k], "declare"));
            }
        }
        return Ok(out(sh, &s));
    }
    let mut st = 0;
    for a in names {
        let (n, val) = decl_parts(a);
        trace_assignment(sh, a);
        if arrays.is_some() && val.is_some() && !unexport {
            if let Err(e) = declare_array(sh, "export", arrays == Some(true), a) {
                sh.error(e);
                st = 1;
            }
            continue;
        }
        if let Err(e) = assign_decl(sh, n, val.map(|(append, v)| (append, v.to_string()))) {
            sh.error(if e.ends_with(": readonly variable") { e } else { format!("export: {e}") });
            st = 1;
            continue;
        }
        let base = n.split('[').next().unwrap_or(n);
        if unexport {
            let vars = Arc::make_mut(&mut sh.vars);
            if let Some(v) = vars.get_mut(base) {
                v.exported = false;
            }
            sh.env_gen = sh.env_gen.wrapping_add(1_000_000_007);
        } else {
            sh.export(base);
        }
    }
    Ok(st)
}

/// `readonly -a x='(1 2)'` and `export -A x=...`
fn declare_array(sh: &mut Shell, cmd: &str, assoc: bool, a: &str) -> Result<(), String> {
    let set = Set { cmd, arr: !assoc, assoc, ro: cmd == "readonly", exp: cmd == "export", ..Set::default() };
    declare_one(sh, &set, a).map_err(|e| format!("{cmd}: {e}"))
}

/// `set -x` shows what export and readonly assign as well.
fn trace_assignment(sh: &mut Shell, a: &str) {
    if sh.opts.xtrace {
        if let Some((name, value)) = a.split_once('=') {
            let value = if value.is_empty() { String::new() } else { crate::shell::exec::quote_for_trace(value) };
            sh.trace(&format!("{name}={value}"));
        }
    }
}

fn b_readonly(sh: &mut Shell, argv: &[String]) -> R {
    if let Err(st) = check_opts(sh, argv, "aAfnp", "readonly [-aAf] [name[=value] ...] or readonly -p") {
        return Ok(st);
    }
    if argv[1..].iter().take_while(|a| a.starts_with('-') && *a != "--").any(|a| a.contains('f')) {
        return readonly_funcs(sh, argv);
    }
    let opts: String = argv[1..].iter().take_while(|a| a.starts_with('-') && a.len() > 1 && *a != "--").flat_map(|a| a[1..].chars()).collect();
    let names: Vec<&String> = argv[1..].iter().filter(|a| !a.starts_with('-')).collect();
    if names.is_empty() {
        let (want_a, want_aa) = (opts.contains('a'), opts.contains('A'));
        let mut keys: Vec<&String> = sh
            .vars
            .iter()
            .filter(|(k, v)| v.readonly && is_name(k) && (!want_a || matches!(v.value, Some(Value::Arr(_)))) && (!want_aa || matches!(v.value, Some(Value::Assoc(_)))))
            .map(|(k, _)| k)
            .collect();
        keys.sort();
        let mut s = String::new();
        for k in keys {
            let line = print_var_decl(k, &sh.vars[k], "declare");
            // POSIX mode: `readonly -a x=(...)`, `readonly x`.
            if sh.opts.posix {
                let rest = line.trim_start_matches("declare ");
                let (fl, tail) = rest.split_once(' ').unwrap_or(("", rest));
                let fl: String = fl.trim_start_matches('-').chars().filter(|c| *c != 'r' && *c != '-').collect();
                s.push_str(&if fl.is_empty() { format!("readonly {tail}") } else { format!("readonly -{fl} {tail}") });
            } else {
                s.push_str(&line);
            }
        }
        return Ok(out(sh, &s));
    }
    let mut st = 0;
    for a in names {
        let (n, val) = split_decl(a);
        if !is_name(&n) {
            sh.error(format!("readonly: `{a}': not a valid identifier"));
            st = 1;
            continue;
        }
        trace_assignment(sh, a);
        if opts.contains(['a', 'A']) && val.is_some() {
            if let Err(e) = declare_array(sh, "readonly", opts.contains('A'), a) {
                sh.error(e);
                st = 1;
            }
            continue;
        }
        if let Err(e) = assign_decl(sh, &n, val) {
            if e.ends_with(": readonly variable") {
                sh.error(e);
            } else {
                sh.error(format!("readonly: {e}"));
            }
            st = 1;
            continue;
        }
        match sh.whole(&n) {
            Ok(t) => Arc::make_mut(&mut sh.vars).entry(t.unwrap_or(n)).or_insert(Var::none()).readonly = true,
            Err(e) => {
                sh.error(format!("readonly: {e}"));
                st = 1;
            }
        }
    }
    Ok(st)
}

fn b_unset(sh: &mut Shell, argv: &[String]) -> R {
    if let Err(st) = check_opts(sh, argv, "fvn", "unset [-f] [-v] [-n] [name ...]") {
        return Ok(st);
    }
    {
        let opts: String = argv[1..].iter().take_while(|a| a.starts_with('-') && a.len() > 1 && *a != "--").flat_map(|a| a[1..].chars()).collect();
        if opts.contains('f') && opts.contains('v') {
            sh.error("unset: cannot simultaneously unset a function and a variable");
            return Ok(1);
        }
    }
    let mut funcs = false;
    let mut refs = false;
    let mut st = 0;
    for a in &argv[1..] {
        match a.as_str() {
            "-f" => {
                funcs = true;
                continue;
            }
            "-v" => {
                funcs = false;
                continue;
            }
            "-n" => {
                funcs = false;
                refs = true;
                continue;
            }
            _ => {}
        }
        if refs {
            // (Another variable stays.)
            if !sh.vars.get(a.as_str()).is_some_and(|v| v.nameref) {
                continue;
            }
            if let Err(e) = sh.unset_plain(a) {
                sh.error(format!("unset: {e}"));
                st = 1;
            }
            continue;
        }
        if funcs {
            if func_readonly(sh, a) {
                sh.error(format!("unset: {a}: cannot unset: readonly function"));
                st = 1;
                continue;
            }
            Arc::make_mut(&mut sh.funcs).remove(a);
            sh.unexport_function(a);
            continue;
        }
        if let Some((name, key)) = a.strip_suffix(']').and_then(|a| a.split_once('[')) {
            if let Err(e) = sh.unset_elem(name, key) {
                if e.ends_with("\")") {
                    sh.error(e);
                    return Err(sh.soft_err());
                }
                sh.error(format!("unset: {e}"));
                st = 1;
            }
            continue;
        }
        if let Err(e) = sh.unset_scoped(a) {
            sh.error(format!("unset: {e}"));
            st = 1;
        } else if !sh.vars.contains_key(a.as_str()) && sh.funcs.contains_key(a.as_str()) && !sh.is_set(a) {
            // POSIX: unset without -v falls back to functions only when no var
        }
    }
    Ok(st)
}

fn b_local(sh: &mut Shell, argv: &[String]) -> R {
    if sh.locals.is_empty() {
        sh.error("local: can only be used in a function");
        return Ok(1);
    }
    if argv.len() == 1 || argv.len() == 2 && argv[1] == "-p" {
        let mut names: Vec<&str> = sh.locals.last().iter().flat_map(|f| f.iter().map(|(n, _)| n.as_str())).filter(|n| is_name(n)).collect();
        names.sort_unstable();
        let list: String = names.iter().filter_map(|n| sh.vars.get(*n).map(|v| print_var_decl(n, v, "declare"))).collect();
        return Ok(out(sh, &list));
    }
    declare_impl(sh, argv, true)
}

fn b_declare(sh: &mut Shell, argv: &[String]) -> R {
    let local = !sh.locals.is_empty() && !argv.iter().any(|a| a.starts_with('-') && a.contains('g'));
    declare_impl(sh, argv, local)
}

pub(super) fn declare_impl(sh: &mut Shell, argv: &[String], local: bool) -> R {
    let (mut arr, mut assoc, mut int, mut ro, mut exp, mut print, mut funcs, mut fnames) =
        (false, false, false, false, false, false, false, false);
    let mut unexp = false;
    let mut unro = false;
    let mut unint = false;
    let mut unarr = false;
    // +l / +u, -I, and -n / +n.
    let (mut case, mut uncase, mut inherit) = (None, None, false);
    let mut nref: Option<bool> = None;
    let mut names = Vec::new();
    let mut opts_done = false;
    for a in &argv[1..] {
        if a == "--" && names.is_empty() && !opts_done {
            opts_done = true;
            continue;
        }
        if (a.starts_with('-') || a.starts_with('+')) && a.len() > 1 && names.is_empty() && !opts_done {
            let on = a.starts_with('-');
            for c in a[1..].chars() {
                match c {
                    'a' => {
                        arr = on;
                        unarr |= !on;
                    }
                    'A' => {
                        assoc = on;
                        unarr |= !on;
                    }
                    'i' => {
                        int = on;
                        unint = !on;
                    }
                    'r' => {
                        ro = on;
                        unro = !on;
                    }
                    'x' => {
                        exp = on;
                        unexp = !on;
                    }
                    'l' | 'u' | 'c' => {
                        let which = match c {
                            'l' => Case::Lower,
                            'u' => Case::Upper,
                            _ => Case::Capital,
                        };
                        // (Two of them cancel each other out.)
                        match on {
                            false => uncase = Some(which),
                            true if case.is_some_and(|c| c != Some(which)) => case = Some(None),
                            true => case = Some(Some(which)),
                        }
                    }
                    'I' => inherit = true,
                    'p' => print = true,
                    'f' => funcs = true,
                    'F' => fnames = true,
                    'n' => nref = Some(on),
                    'g' | 't' => {}
                    _ => {
                        sh.error(format!("{}: -{c}: invalid option", argv[0]));
                        usage_line(sh, &argv[0], "declare [-aAfFgiIlnrtux] [name[=value] ...] or declare -p [-aAfFilnrtux] [name ...]");
                        return Ok(2);
                    }
                }
            }
        } else {
            names.push(a.clone());
        }
    }
    if funcs || fnames {
        // Only r, x, t, g go with -f.
        for (on, c) in [(arr, 'a'), (assoc, 'A'), (int, 'i'), (case == Some(Some(Case::Lower)), 'l'), (case == Some(Some(Case::Upper)), 'u'), (nref == Some(true), 'n')] {
            if on {
                sh.error(format!("{}: -{c}: invalid option", argv[0]));
                return Ok(2);
            }
        }
        if names.iter().any(|n| n.contains('=')) {
            sh.error(format!("{}: cannot use `-f' to make functions", argv[0]));
            return Ok(1);
        }
        let mut st = 0;
        if (ro || unro) && !names.is_empty() {
            for n in &names {
                if !sh.funcs.contains_key(n) {
                    st = 1;
                } else if unro && func_readonly(sh, n) {
                    sh.error(format!("{}: {n}: readonly function", argv[0]));
                    st = 1;
                } else if ro {
                    set_func_readonly(sh, n);
                }
            }
            return Ok(st);
        }
        // declare -fx NAME: export functions.
        if (exp || unexp) && !names.is_empty() {
            for n in &names {
                if !sh.funcs.contains_key(n) {
                    st = 1;
                } else if exp {
                    sh.export_function(n);
                } else {
                    sh.unexport_function(n);
                }
            }
            return Ok(st);
        }
        let mut keys: Vec<String> = sh.funcs.keys().cloned().collect();
        keys.sort();
        let mut s = String::new();
        for n in &names {
            if !sh.funcs.contains_key(n) {
                st = 1;
            }
        }
        for k in keys {
            let exported = sh.func_exports && sh.vars.contains_key(&format!("BASH_FUNC_{k}%%"));
            if (names.is_empty() || names.contains(&k)) && (!ro || func_readonly(sh, &k)) && (!exp || exported) {
                let flags = match (func_readonly(sh, &k), exported) {
                    (false, false) => "-f",
                    (true, false) => "-fr",
                    (false, true) => "-fx",
                    (true, true) => "-frx",
                };
                if fnames && !names.is_empty() {
                    match sh.func_src.get(&k).filter(|_| sh.opts.extdebug) {
                        Some((file, line)) => s.push_str(&format!("{k} {line} {file}\n")),
                        None => s.push_str(&format!("{k}\n")),
                    }
                } else if fnames {
                    s.push_str(&format!("declare {flags} {k}\n"));
                } else if let Some(t) = sh.func_listing(&k) {
                    s.push_str(&t);
                    if flags != "-f" {
                        s.push_str(&format!("declare {flags} {k}\n"));
                    }
                }
            }
        }
        out(sh, &s);
        return Ok(st);
    }
    // Nothing said: variables and functions, as `set` shows them.
    if argv.len() == 1 {
        return b_set(sh, &["set".into()]);
    }
    if names.is_empty() || print {
        sh.sync_special_assoc("BASH_CMDS");
        sh.sync_special_assoc("BASH_ALIASES");
        let specials = sh.special_arrays();
        let mut st = 0;
        let mut keys: Vec<String> = if names.is_empty() { sh.vars.keys().filter(|k| is_name(k)).cloned().collect() } else { names.clone() };
        if names.is_empty() {
            keys.extend(specials.iter().map(|(k, _)| k.to_string()));
            keys.sort();
            keys.dedup();
        }
        let mut s = String::new();
        for k in &keys {
            let special = specials.iter().find(|(n, _)| n == k).map(|(_, v)| v);
            if let Some(v) = special.or_else(|| sh.vars.get(k)) {
                if (!arr || matches!(v.value, Some(Value::Arr(_))))
                    && (!assoc || matches!(v.value, Some(Value::Assoc(_))))
                    && (!exp || v.exported)
                    && (!ro || v.readonly)
                    && (!int || v.integer)
                    && (nref != Some(true) || v.nameref)
                    && case.flatten().is_none_or(|c| v.case == Some(c))
                {
                    s.push_str(&print_var_decl(k, v, "declare"));
                }
            } else if let Some(v) = sh.dynamic(k).filter(|_| DYNAMIC.contains(&k.as_str())) {
                // (RANDOM and others, which have a value when asked.)
                let int = matches!(k.as_str(), "RANDOM" | "SRANDOM" | "SECONDS" | "BASHPID" | "HISTCMD");
                let readonly = matches!(k.as_str(), "SHELLOPTS" | "BASHOPTS");
                s.push_str(&print_var_decl(k, &Var { integer: int, readonly, ..Var::new(v) }, "declare"));
            } else if print && !names.is_empty() {
                out(sh, &std::mem::take(&mut s));
                sh.error(format!("{}: {k}: not found", argv[0]));
                st = 1;
            }
        }
        out(sh, &s);
        return Ok(st);
    }
    let global = argv[1..].iter().take_while(|a| a.starts_with('-') || a.starts_with('+')).any(|a| a.starts_with('-') && a.contains('g'));
    let set = Set { cmd: &argv[0], arr, assoc, int, ro, exp, case, unexp, unro, unint, unarr, uncase, inherit, nref, local };
    let mut st = 0;
    for a in names {
        if local && a == "-" {
            // The options are back as they are now when the function ends.
            if !sh.local_opts.last().is_some_and(|(d, _)| *d == sh.func_depth) {
                sh.local_opts.push((sh.func_depth, sh.opts.clone()));
            }
            continue;
        }
        let one = |sh: &mut Shell| declare_one(sh, &set, &a);
        match if global && !sh.locals.is_empty() { sh.at_global(one) } else { one(sh) } {
            Ok(()) => {}
            Err(e) => {
                sh.error(format!("{}: {e}", argv[0]));
                if e.ends_with("\")") {
                    // Arithmetic (declare -i n=1+): the rest of the line goes.
                    return Err(sh.soft_err());
                }
                st = 1;
            }
        }
    }
    Ok(st)
}

/// What a `declare` is to do to each name.
#[derive(Default)]
struct Set<'a> {
    cmd: &'a str,
    arr: bool,
    assoc: bool,
    int: bool,
    ro: bool,
    exp: bool,
    /// -l, -u or -c; none of them if there were two.
    case: Option<Option<Case>>,
    unexp: bool,
    unro: bool,
    unint: bool,
    unarr: bool,
    uncase: Option<Case>,
    inherit: bool,
    /// -n / +n
    nref: Option<bool>,
    local: bool,
}

impl Set<'_> {
    /// No option of `declare` counts.
    fn no_options(&self) -> bool {
        self.nref.is_none() && self.uncase.is_none() && !(self.arr || self.assoc || self.int || self.ro || self.exp || self.case.is_some() || self.unexp || self.unro || self.unint || self.unarr)
    }

    fn attributes(&self, v: &mut Var) {
        v.integer = (v.integer || self.int) && !self.unint;
        if let Some(c) = self.case {
            v.case = c;
        } else if self.uncase.is_some() && v.case == self.uncase {
            v.case = None;
        }
        v.exported = (v.exported || self.exp) && !self.unexp;
    }
}

/// One `NAME`, `NAME=VALUE` or `NAME[KEY]=VALUE` of a `declare`.
fn declare_one(sh: &mut Shell, set: &Set, a: &str) -> Result<(), String> {
    // `local x`, `local x=y` and `declare x=y`, and nothing that asks for more.
    if set.no_options() && !sh.namerefs {
        let (name, val) = a.split_once('=').map_or((a, None), |(n, v)| (n, Some(v)));
        if is_name(name) && !val.is_some_and(|v| v.starts_with('(')) && (set.local || val.is_some() && sh.temps.is_empty()) {
            if set.local {
                make_local(sh, name, set.inherit)?;
            }
            return val.map_or(Ok(()), |v| sh.set(name, v));
        }
    }
    let (n, val) = split_decl(a);
    let (name, sub) = sh.split_element(&n).map_or((n.as_str(), None), |(b, k)| (b, Some(k)));
    if !is_name(name) {
        return Err(format!("`{a}': not a valid identifier"));
    }
    if set.nref == Some(true) {
        if sub.is_some() {
            return Err(format!("{n}: reference variable cannot be an array"));
        }
        return declare_ref(sh, set, name, val);
    }
    if let Some((_, v)) = val.as_ref().filter(|(_, v)| sub.is_some() && v.starts_with('(') && v.ends_with(')') && !sh.vars.contains_key(name)) {
        sh.error(format!("warning: {n}={v}: quoted compound array assignment deprecated"));
    }
    let mut base = name.to_string();
    // A reference stands for its variable, also in a function when it is
    // one of its own. (With +n only if there is something to set.)
    let here = sh.namerefs && (!set.local || sh.locals.last().is_some_and(|f| f.iter().any(|(k, _)| k == name)));
    if here && (set.nref.is_none() || val.is_some() || set.int) {
        match sh.follow(name) {
            Some(Ref::To(_)) if (set.arr || set.assoc) && sub.is_some() => sh.drop_ref(name),
            Some(Ref::To(t)) if t.contains('[') => {
                let Some((append, v)) = val else { return Ok(()) };
                return if append { sh.append(name, v) } else { sh.set(name, v) };
            }
            Some(Ref::To(t)) => base = t,
            Some(Ref::Empty(r)) => {
                if set.arr || set.assoc {
                    if sub.is_some() {
                        sh.drop_ref(&r);
                    } else if let Some(v) = Arc::make_mut(&mut sh.vars).get_mut(&r) {
                        v.nameref = false;
                    }
                } else if let Some((_, v)) = val {
                    if !super::exec::valid_ref(&v) && !sh.vars.get(&r).is_some_and(|v| v.readonly) {
                        if set.local {
                            return Err(format!("`{v}': invalid variable name for name reference"));
                        }
                        sh.unset_plain(&r)?;
                        return Err(format!("`{v}': not a valid identifier"));
                    }
                    return sh.set_ref(&r, v);
                } else if set.unro {
                    return Ok(());
                }
                base = r;
            }
            Some(Ref::Circle) => {
                sh.warn_circle(name);
                return Ok(());
            }
            None => {}
        }
    }
    let base = base.as_str();
    if set.local {
        make_local(sh, base, set.inherit)?;
    } else if let (Some((append, v)), None) = (&val, &sub) {
        // (`declare RANDOM=42` is `RANDOM=42`.)
        if !set.arr && !set.assoc && !sh.vars.contains_key(base) && DYNAMIC.contains(&base) && sh.dynamic(base).is_some() {
            return if *append { sh.append(base, v.clone()) } else { sh.set(base, v.clone()) };
        }
    }
    let kind = sh.vars.get(base).and_then(|v| v.value.as_ref()).map(|v| match v {
        Value::Arr(_) => 'a',
        Value::Assoc(_) => 'A',
        Value::Str(_) => 's',
    });
    if set.unarr && matches!(kind, Some('a' | 'A')) {
        return Err(format!("{base}: cannot destroy array variables in this way"));
    }
    let readonly = sh.vars.get(base).is_some_and(|v| v.readonly);
    if set.nref == Some(false) && sh.vars.get(name).is_some_and(|v| v.nameref && v.readonly && v.value.is_some()) {
        return Err(format!("{name}: readonly variable"));
    }
    if set.unro && readonly {
        return Err(format!("{base}: readonly variable"));
    }
    if (set.assoc && kind == Some('a')) || (set.arr && kind == Some('A')) {
        let what = if set.assoc { "indexed to associative" } else { "associative to indexed" };
        return Err(format!("{base}: cannot convert {what} array"));
    }
    {
        let v = Arc::make_mut(&mut sh.vars).entry(base.to_string()).or_insert(Var::none());
        // declare -a x (no value): an array that is still unset.
        if (set.arr || set.assoc) && v.value.is_none() && val.is_none() {
            v.declared_only = true;
        }
        if set.assoc && kind != Some('A') {
            // (A string becomes the element "0".)
            let old = v.value.as_ref().and_then(|x| x.scalar()).map(|s| ("0".to_string(), s.to_string()));
            v.value = Some(Value::Assoc(old.into_iter().collect()));
        } else if (set.arr || sub.is_some()) && !matches!(kind, Some('a' | 'A')) {
            let old = v.value.as_ref().and_then(|x| x.scalar()).map(|s| (0, s.to_string()));
            v.value = Some(Value::Arr(old.into_iter().collect()));
            v.declared_only |= val.is_none() && kind.is_none();
        }
        set.attributes(v);
    }
    if let Some((append, v)) = val {
        let is_arr = match sh.vars.get(base).and_then(|v| v.value.as_ref()) {
            Some(v) => matches!(v, Value::Arr(_) | Value::Assoc(_)),
            None => set.cmd != "declare" && (set.arr || set.assoc),
        };
        if is_arr && (sub.is_none() || set.arr) && v.starts_with('(') && v.ends_with(')') {
            // declare -a x='(a b)': a quoted value of an array that looks like
            // a compound assignment is one (bash).
            sh.assign_compound_text(base, append, &v)?;
        } else {
            let to = sub.map_or(base.to_string(), |k| format!("{base}[{k}]"));
            assign_decl(sh, &to, Some((append, v)))?;
        }
    }
    if let Some(v) = Arc::make_mut(&mut sh.vars).get_mut(base) {
        v.readonly |= set.ro;
    }
    // `v=x declare -r v` keeps it.
    if let Some(t) = sh.temps.last_mut().filter(|t| set.ro && !t.call) {
        t.saved.retain(|(n, _)| n != base);
    }
    if set.exp || set.unexp {
        sh.env_changed();
    }
    if set.nref == Some(false) {
        if let Some(v) = Arc::make_mut(&mut sh.vars).get_mut(name) {
            v.nameref = false;
        }
    }
    Ok(())
}

/// `declare -n NAME[=VALUE]`
fn declare_ref(sh: &mut Shell, set: &Set, name: &str, val: Option<(bool, String)>) -> Result<(), String> {
    use super::exec::{hidden_name, valid_ref};
    let in_function = !sh.locals.is_empty();
    // With -i the name is worked out, and a number isn't one.
    if set.int && val.is_some() {
        return sh.unset_plain(name);
    }
    if set.local {
        make_local(sh, name, set.inherit)?;
    }
    let var = sh.vars.get(name);
    if var.is_some_and(|v| v.readonly && (!v.nameref || val.is_some() || set.unro)) {
        return Err(format!("{name}: readonly variable"));
    }
    let array = matches!(var.and_then(|v| v.value.as_ref()), Some(Value::Arr(_) | Value::Assoc(_)));
    let now = var.and_then(|v| v.value.as_ref()).and_then(|v| v.scalar()).map(super::exec::shown_ref);
    let to = match &val {
        Some((false, v)) if v.is_empty() => return Err("`': not a valid identifier".into()),
        Some((append, v)) => Some(if *append { now.unwrap_or("").to_string() + v } else { v.clone() }),
        None if array => None,
        // What it is now becomes the name.
        None => now.map(|s| s.to_string()),
    };
    let own = to.as_ref().is_some_and(|t| t.split('[').next() == Some(name));
    if own && val.is_some() && !in_function {
        if val.is_some_and(|(append, _)| append) {
            sh.error(format!("{name}: nameref variable self references not allowed"));
            return Ok(());
        }
        return Err(format!("{name}: nameref variable self references not allowed"));
    }
    if let Some(t) = to.as_ref().filter(|t| !valid_ref(t)) {
        return Err(format!("`{t}': invalid variable name for name reference"));
    }
    if array {
        return Err(format!("{name}: reference variable cannot be an array"));
    }
    let mut to = to;
    if own && in_function {
        sh.error(format!("{}: warning: {name}: circular name reference", set.cmd));
        // The caller's variable of that name.
        if to.as_deref() == Some(name) {
            sh.warn_circle(name);
            let hidden = hidden_name(sh.locals.len(), name);
            let old = sh.locals.last().and_then(|f| f.iter().find(|(n, _)| n == name)).and_then(|(_, v)| v.clone());
            if let Some(v) = old {
                Arc::make_mut(&mut sh.vars).insert(hidden.clone(), v);
            }
            to = Some(hidden);
        }
    }
    sh.namerefs = true;
    let v = Arc::make_mut(&mut sh.vars).entry(name.to_string()).or_insert(Var::none());
    v.nameref = true;
    v.value = to.map(Value::Str);
    v.integer = false;
    set.attributes(v);
    v.readonly |= set.ro;
    if set.exp || set.unexp {
        sh.env_changed();
    }
    Ok(())
}

/// Make `name` local to the function that runs, unless it is.
pub(super) fn make_local(sh: &mut Shell, name: &str, inherit: bool) -> Result<(), String> {
    let own = |f: &Vec<(String, Option<Var>)>| f.iter().any(|(k, _)| k == name);
    if sh.locals.last().is_none_or(own) {
        return Ok(());
    }
    let inherit = inherit || sh.opts.localvar_inherit;
    // (Moved, where nothing of it is needed here: it may be a large array.)
    let mut old = if inherit { sh.vars.get(name).cloned() } else { Arc::make_mut(&mut sh.vars).remove(name) };
    // A function's own can be hidden, but not a global one.
    if old.as_ref().is_some_and(|v| v.readonly) && !sh.locals.iter().any(own) {
        if let Some(v) = old {
            Arc::make_mut(&mut sh.vars).insert(name.to_string(), v);
        }
        return Err(format!("{name}: readonly variable"));
    }
    // `v=x f`: a local v of f starts as x.
    let depth = sh.locals.len();
    let mut given = !sh.temps.is_empty() && sh.temps.iter().rev().take_while(|t| t.depth + 1 >= depth).any(|t| t.call && t.depth + 1 == depth && t.has(name));
    // `v=x declare v`: as well, and it stays.
    let mut now = if given || inherit { old.clone() } else { None };
    if let Some(t) = sh.temps.last_mut().filter(|t| !t.call && t.depth == depth) {
        if let Some(i) = t.saved.iter().position(|(n, _)| n == name) {
            now = std::mem::replace(&mut old, t.saved.remove(i).1);
            given = true;
        }
    }
    if given || old.as_ref().is_some_and(|v| v.exported) {
        sh.env_changed();
    }
    sh.locals.last_mut().unwrap().push((name.to_string(), old));
    // Another new local starts unset (keeps nothing from the outer scope).
    Arc::make_mut(&mut sh.vars).insert(name.to_string(), now.unwrap_or(Var::none()));
    Ok(())
}

fn b_let(sh: &mut Shell, argv: &[String]) -> R {
    if argv.len() < 2 {
        sh.error("let: expression expected");
        return Ok(1);
    }
    let mut v = 0;
    for a in &argv[1..] {
        match sh.arith(a) {
            Ok(x) => v = x,
            Err(e) => {
                sh.error(format!("let: {e}"));
                return Ok(1);
            }
        }
    }
    Ok((v == 0) as i32)
}

fn b_shift(sh: &mut Shell, argv: &[String]) -> R {
    if argv.len() > 2 {
        sh.error("shift: too many arguments");
        return Err(sh.discard_err());
    }
    let n: usize = match argv.get(1) {
        Some(a) => match a.trim().parse::<i64>() {
            Ok(n) if n < 0 => {
                sh.error(format!("shift: {a}: shift count out of range"));
                return Ok(1);
            }
            Ok(n) => n as usize,
            Err(_) => {
                sh.error(format!("shift: {a}: numeric argument required"));
                return Ok(1);
            }
        },
        None => 1,
    };
    if n > sh.positional.len() {
        if sh.opts.posix || shopt_on(sh, "shift_verbose") {
            sh.error(format!("shift: {n}: shift count out of range"));
        }
        return Ok(1);
    }
    sh.positional.drain(..n);
    Ok(0)
}

// ------------------------------------------------------------ set / shopt

/// shopt -s/-u NAME; false if there is no such option.
pub fn shopt_set(sh: &mut Shell, name: &str, on: bool) -> bool {
    shopt_put(sh, name, on)
}

pub fn set_opt(sh: &mut Shell, name: &str, on: bool) -> bool {
    sh.options_changed();
    let o = &mut sh.opts;
    match name {
        "errexit" | "e" => o.errexit = on,
        "nounset" | "u" => o.nounset = on,
        "xtrace" | "x" => o.xtrace = on,
        "verbose" | "v" => o.verbose = on,
        "noglob" | "f" => o.noglob = on,
        "noclobber" | "C" => o.noclobber = on,
        "allexport" | "a" => o.allexport = on,
        "noexec" | "n" => o.noexec = on && !sh.interactive,
        "pipefail" => o.pipefail = on,
        "monitor" | "m" => o.monitor = on,
        "ignoreeof" => {
            o.ignoreeof = on;
            let _ = if on { sh.set("IGNOREEOF", "10") } else { sh.unset_plain("IGNOREEOF") };
        }
        "posix" => sh.set_posix(on),
        // (One of them, or neither: a script starts like that.)
        "emacs" => (o.emacs, o.vi) = (on, o.vi && !on),
        "vi" => (o.emacs, o.vi) = (o.emacs && !on, on),
        "hashall" | "h" => o.hashall = on,
        "errtrace" | "E" => o.errtrace = on,
        "functrace" | "T" => o.functrace = on,
        "histexpand" | "H" => o.histexpand = on,
        "history" => sh.set_history(on),
        "B" | "braceexpand" | "interactive-comments" => {}
        "notify" | "b" => o.notify = on,
        "keyword" | "k" => o.keyword = on,
        "privileged" | "p" => o.privileged = on,
        "physical" | "P" => o.physical = on,
        "onecmd" | "t" => o.onecmd = on,
        // Remembered so set -o and shopt -o report it.
        "nolog" => {
            let key = format!("\u{1}seto_{name}");
            if on {
                let _ = sh.set(&key, "1");
            } else {
                let _ = sh.unset(&key);
            }
        }
        _ => return false,
    }
    true
}

pub const SET_O: &[&str] = &["allexport", "emacs", "errexit", "hashall", "histexpand", "ignoreeof", "monitor", "noclobber", "noexec", "noglob", "nounset", "pipefail", "posix", "verbose", "vi", "xtrace"];

fn b_set(sh: &mut Shell, argv: &[String]) -> R {
    if argv.len() == 1 {
        let mut keys: Vec<&String> = sh.vars.keys().filter(|k| is_name(k)).collect();
        keys.sort();
        let mut s = String::new();
        for k in keys {
            let v = &sh.vars[k];
            match &v.value {
                Some(Value::Str(x)) => s.push_str(&format!("{k}={}\n", if x.is_empty() { String::new() } else if has_control(x) { ansi_c_quote(x) } else { super::exec::quote_for_trace(x) })),
                Some(Value::Arr(a)) => s.push_str(&format!("{k}=({})\n", a.iter().map(|(i, v)| format!("[{i}]={}", dq_value(v))).collect::<Vec<_>>().join(" "))),
                Some(Value::Assoc(m)) => s.push_str(&format!("{k}=({} )\n", crate::shell::vars::assoc_order(m).into_iter().map(|(i, v)| format!("[{}]={}", assoc_key(i), dq_value(v))).collect::<Vec<_>>().join(" "))),
                None => {}
            }
        }
        if !sh.opts.posix {
            let mut names: Vec<String> = sh.funcs.keys().cloned().collect();
            names.sort();
            s.extend(names.iter().filter_map(|n| sh.func_listing(n)));
        }
        return Ok(out(sh, &s));
    }
    let mut i = 1;
    let mut set_pos = false;
    while i < argv.len() {
        let a = &argv[i];
        if a == "--" {
            set_pos = true;
            i += 1;
            break;
        }
        if a == "-" {
            sh.opts.xtrace = false;
            sh.opts.verbose = false;
            i += 1;
            break;
        }
        if a == "+" {
            i += 1;
            continue;
        }
        let on = a.starts_with('-');
        if !(a.starts_with('-') || a.starts_with('+')) || a.len() < 2 {
            set_pos = true;
            break;
        }
        for c in a[1..].chars() {
            if c == 'o' {
                i += 1;
                match argv.get(i) {
                    Some(name) => {
                        if !set_opt(sh, name, on) {
                            sh.error(format!("set: {name}: invalid option name"));
                            return Ok(2);
                        }
                    }
                    None => {
                        let mut s = String::new();
                        for n in SET_O_ALL {
                            let st = sh.option_on(n);
                            if on {
                                s.push_str(&format!("{:<15}\t{}\n", n, if st { "on" } else { "off" }));
                            } else {
                                s.push_str(&format!("set {}o {n}\n", if st { "-" } else { "+" }));
                            }
                        }
                        return Ok(out(sh, &s));
                    }
                }
            } else if c == 'r' && on {
                sh.restrict();
            } else if !set_opt(sh, &c.to_string(), on) {
                sh.error(format!("set: {}{c}: invalid option", if on { '-' } else { '+' }));
                usage_line(sh, "set", "set [-abefhkmnptuvxBCEHPT] [-o option-name] [--] [-] [arg ...]");
                return Ok(2);
            }
        }
        i += 1;
    }
    if set_pos || i < argv.len() {
        sh.positional = argv[i..].to_vec();
    }
    Ok(0)
}

fn shopt_ref<'a>(sh: &'a mut Shell, name: &str) -> Option<&'a mut bool> {
    shopt_field(&mut sh.opts, name)
}

fn shopt_field<'a>(o: &'a mut super::exec::Opts, name: &str) -> Option<&'a mut bool> {
    Some(match name {
        "nullglob" => &mut o.nullglob,
        "failglob" => &mut o.failglob,
        "dotglob" => &mut o.dotglob,
        "nocaseglob" => &mut o.nocaseglob,
        "globstar" => &mut o.globstar,
        "nocasematch" => &mut o.nocasematch,
        "expand_aliases" => &mut o.expand_aliases,
        "lastpipe" => &mut o.lastpipe,
        "extglob" => &mut o.extglob,
        "xpg_echo" => &mut o.xpg_echo,
        "extdebug" => &mut o.extdebug,
        "localvar_inherit" => &mut o.localvar_inherit,
        _ => return None,
    })
}

/// `set -o` option names, as bash lists them.
pub const SET_O_ALL: &[&str] = &[
    "allexport", "braceexpand", "emacs", "errexit", "errtrace", "functrace", "hashall", "histexpand", "history", "ignoreeof", "interactive-comments", "keyword", "monitor", "noclobber", "noexec", "noglob", "nolog", "notify", "nounset", "onecmd", "physical", "pipefail", "posix", "privileged", "verbose", "vi", "xtrace",
];

pub const SHOPT_NAMES: &[&str] = &["dotglob", "expand_aliases", "extglob", "failglob", "globstar", "lastpipe", "nocaseglob", "nocasematch", "nullglob", "xpg_echo"];

/// All of bash 5.2's shopt options in its order, with their defaults in a
/// script. Those qpsh doesn't act on are remembered, so scripts can set
/// and query them.
pub const SHOPT_ALL: &[(&str, bool)] = &[
    ("autocd", false), ("assoc_expand_once", false), ("cdable_vars", false), ("cdspell", false), ("checkhash", false), ("checkjobs", false), ("checkwinsize", true), ("cmdhist", true),
    ("compat31", false), ("compat32", false), ("compat40", false), ("compat41", false), ("compat42", false), ("compat43", false), ("compat44", false), ("complete_fullquote", true),
    ("direxpand", false), ("dirspell", false), ("dotglob", false), ("execfail", false), ("expand_aliases", false), ("extdebug", false), ("extglob", false), ("extquote", true),
    ("failglob", false), ("force_fignore", true), ("globasciiranges", true), ("globskipdots", true), ("globstar", false), ("gnu_errfmt", false), ("histappend", false), ("histreedit", false),
    ("histverify", false), ("hostcomplete", true), ("huponexit", false), ("inherit_errexit", false), ("interactive_comments", true), ("lastpipe", false), ("lithist", false), ("localvar_inherit", false),
    ("localvar_unset", false), ("login_shell", false), ("mailwarn", false), ("no_empty_cmd_completion", false), ("nocaseglob", false), ("nocasematch", false), ("noexpand_translation", false), ("nullglob", false),
    ("patsub_replacement", true), ("progcomp", true), ("progcomp_alias", false), ("promptvars", true), ("restricted_shell", false), ("shift_verbose", false), ("sourcepath", true), ("varredir_close", false),
    ("xpg_echo", false),
];

/// A shopt option's value: implemented ones from the shell, others from
/// what the script set (or bash's default).
fn shopt_get(sh: &mut Shell, name: &str) -> Option<bool> {
    if name == "restricted_shell" {
        return Some(sh.opts.restricted);
    }
    if let Some(r) = shopt_ref(sh, name) {
        return Some(*r);
    }
    let def = SHOPT_ALL.iter().find(|(n, _)| *n == name)?.1;
    Some(match sh.var(&format!("\u{1}shopt_{name}")).and_then(|v| v.value.as_ref()).and_then(|v| v.scalar()) {
        Some(v) => v == "1",
        None => def,
    })
}

/// $BASHOPTS: the shopt options that are on.
pub fn shopts(sh: &Shell) -> String {
    let mut opts = sh.opts.clone();
    let mut on = |n: &str, def: bool| match shopt_field(&mut opts, n) {
        Some(b) => *b,
        None => sh.var(&format!("\u{1}shopt_{n}")).and_then(|v| v.value.as_ref()).and_then(|v| v.scalar()).map_or(def, |v| v == "1"),
    };
    SHOPT_ALL.iter().filter(|(n, def)| on(n, *def)).map(|(n, _)| *n).collect::<Vec<_>>().join(":")
}

/// Whether a shopt option is on (false for unknown names).
pub fn shopt_on(sh: &mut Shell, name: &str) -> bool {
    shopt_get(sh, name).unwrap_or(false)
}

fn shopt_put(sh: &mut Shell, name: &str, on: bool) -> bool {
    if let Some(r) = shopt_ref(sh, name) {
        *r = on;
        return true;
    }
    if SHOPT_ALL.iter().any(|(n, _)| *n == name) {
        if name == "globskipdots" {
            sh.dot_names = !on;
        }
        let _ = sh.set(&format!("\u{1}shopt_{name}"), if on { "1" } else { "0" });
        return true;
    }
    false
}

fn b_shopt(sh: &mut Shell, argv: &[String]) -> R {
    let mut mode: Option<bool> = None;
    let mut quiet = false;
    let mut o_mode = false;
    let mut print = false;
    let mut names = Vec::new();
    for a in &argv[1..] {
        if a.starts_with('-') && a.len() > 1 && !a[1..].chars().all(|c| "suqpo".contains(c)) && names.is_empty() {
            let c = a[1..].chars().find(|c| !"suqpo".contains(*c)).unwrap_or('?');
            sh.error(format!("shopt: -{c}: invalid option"));
            usage_line(sh, "shopt", "shopt [-pqsu] [-o] [optname ...]");
            return Ok(2);
        }
        if a.starts_with('-') && a.len() > 1 && a[1..].chars().all(|c| "suqpo".contains(c)) {
            for c in a[1..].chars() {
                if (c == 's' && mode == Some(false)) || (c == 'u' && mode == Some(true)) {
                    sh.error("shopt: cannot set and unset shell options simultaneously");
                    return Ok(1);
                }
                match c {
                    's' => mode = Some(true),
                    'u' => mode = Some(false),
                    'q' => quiet = true,
                    'p' => print = true,
                    _ => o_mode = true,
                }
            }
            continue;
        }
        names.push(a.clone());
    }
    // Listing: `name<tab>on`, or with -p the commands that set them.
    let line = |n: &str, v: bool, o: bool| -> String {
        if print {
            if o { format!("set {}o {n}\n", if v { '-' } else { '+' }) } else { format!("shopt {} {n}\n", if v { "-s" } else { "-u" }) }
        } else {
            format!("{n:<15}\t{}\n", if v { "on" } else { "off" })
        }
    };
    if o_mode && (mode.is_none() || names.is_empty()) {
        let list: Vec<String> = if names.is_empty() { SET_O_ALL.iter().map(|s| s.to_string()).collect() } else { names.clone() };
        let mut s = String::new();
        let mut st = 0;
        for n in &list {
            if !SET_O_ALL.contains(&n.as_str()) {
                sh.error(format!("shopt: {n}: invalid option name"));
                st = 1;
                continue;
            }
            let v = sh.option_on(n);
            if !v {
                st = if names.is_empty() { st } else { 1 };
            }
            if !quiet && mode.is_none_or(|m| m == v) {
                s.push_str(&line(n, v, true));
            }
        }
        out(sh, &s);
        return Ok(st);
    }
    if o_mode {
        let mut st = 0;
        for n in &names {
            match mode {
                Some(on) => {
                    if !set_opt(sh, n, on) {
                        st = 1;
                    }
                }
                None => {
                    if !sh.option_on(n) {
                        st = 1;
                    }
                }
            }
        }
        return Ok(st);
    }
    if names.is_empty() {
        let mut s = String::new();
        for (n, _) in SHOPT_ALL {
            let v = shopt_get(sh, n).unwrap_or(false);
            if mode.is_none() || mode == Some(v) {
                s.push_str(&line(n, v, false));
            }
        }
        return Ok(out(sh, &s));
    }
    let mut st = 0;
    for n in names {
        match shopt_get(sh, &n) {
            Some(cur) => match mode {
                Some(on) => {
                    shopt_put(sh, &n, on);
                }
                None => {
                    let v = cur;
                    if !v {
                        st = 1;
                    }
                    if !quiet {
                        let l = line(&n, v, false);
                        out(sh, &l);
                    }
                }
            },
            None => {
                sh.error(format!("shopt: {n}: invalid shell option name"));
                st = 1;
            }
        }
    }
    Ok(st)
}

// ------------------------------------------------------------ control

/// break/continue N: a count below 1 is an error that leaves every loop
/// (bash); a word is "numeric argument required" (status 128 in bash's
/// loop, here 1).
fn loop_count(sh: &mut Shell, argv: &[String]) -> Result<u32, R> {
    let Some(a) = argv.get(1) else { return Ok(1) };
    match a.trim().parse::<i64>() {
        Ok(n) if n >= 1 => Ok(n.min(u32::MAX as i64) as u32),
        Ok(_) => {
            sh.error(format!("{}: {a}: loop count out of range", argv[0]));
            if sh.loop_depth > 0 {
                sh.status = 1;
                Err(Err(Ctl::Break(sh.loop_depth)))
            } else {
                Err(Ok(1))
            }
        }
        Err(_) => {
            // bash: fatal for every non-interactive shell.
            sh.error(format!("{}: {a}: numeric argument required", argv[0]));
            if !sh.interactive {
                Err(Err(Ctl::Error(128)))
            } else if sh.loop_depth > 0 {
                Err(Err(Ctl::Break(sh.loop_depth)))
            } else {
                Err(Ok(1))
            }
        }
    }
}

fn b_break(sh: &mut Shell, argv: &[String]) -> R {
    if argv.len() > 2 {
        sh.error("break: too many arguments");
        return Err(sh.discard_err());
    }
    let n = match loop_count(sh, argv) {
        Ok(n) => n,
        Err(c) => return c,
    };
    if sh.loop_depth == 0 {
        sh.error("break: only meaningful in a `for', `while', or `until' loop");
        return Ok(0);
    }
    Err(Ctl::Break(n.min(sh.loop_depth)))
}

fn b_continue(sh: &mut Shell, argv: &[String]) -> R {
    if argv.len() > 2 {
        sh.error("continue: too many arguments");
        return Err(sh.discard_err());
    }
    let n = match loop_count(sh, argv) {
        Ok(n) => n,
        Err(c) => return c,
    };
    if sh.loop_depth == 0 {
        sh.error("continue: only meaningful in a `for', `while', or `until' loop");
        return Ok(0);
    }
    Err(Ctl::Continue(n.min(sh.loop_depth)))
}

fn b_return(sh: &mut Shell, argv: &[String]) -> R {
    let n = match argv.get(1) {
        Some(a) => match a.parse::<i64>() {
            Ok(n) => (n & 0xFF) as i32,
            Err(_) => {
                sh.error(format!("return: {a}: numeric argument required"));
                2
            }
        },
        None => sh.status,
    };
    if sh.func_depth == 0 && sh.source_depth == 0 {
        sh.error("return: can only `return' from a function or sourced script");
        return Ok(2);
    }
    Err(Ctl::Return(n))
}

fn b_exit(sh: &mut Shell, argv: &[String]) -> R {
    if argv.len() > 2 {
        sh.error("exit: too many arguments");
        return Err(sh.discard_err());
    }
    let n = match argv.get(1) {
        Some(a) => match a.parse::<i64>() {
            Ok(n) => (n & 0xFF) as i32,
            Err(_) => {
                sh.error(format!("exit: {a}: numeric argument required"));
                2
            }
        },
        None => sh.exit_trap_status.unwrap_or(sh.status),
    };
    Err(Ctl::Exit(n))
}

fn b_eval(sh: &mut Shell, argv: &[String]) -> R {
    if let Err(st) = check_opts(sh, argv, "", "eval [arg ...]") {
        return Ok(st);
    }
    let argv: Vec<String> = if argv.get(1).is_some_and(|a| a == "--") { std::iter::once(argv[0].clone()).chain(argv[2..].iter().cloned()).collect() } else { argv.to_vec() };
    let src = argv[1..].join(" ");
    if src.trim().is_empty() {
        return Ok(0);
    }
    sh.trace_depth += 1;
    let r = sh.eval_string_as(&src, Some("eval"));
    sh.trace_depth -= 1;
    r
}

/// Variables whose value is made when somebody asks for it.
const DYNAMIC: &[&str] = &["RANDOM", "SRANDOM", "SECONDS", "LINENO", "BASHPID", "BASH_SUBSHELL", "EPOCHSECONDS", "EPOCHREALTIME", "HISTCMD", "BASH_COMMAND", "SHELLOPTS", "BASHOPTS"];

fn b_exec(sh: &mut Shell, argv: &[String]) -> R {
    if let Err(st) = check_opts(sh, argv, "cla:", "exec [-cl] [-a name] [command [argument ...]] [redirection ...]") {
        return Ok(st);
    }
    // Redirection-only exec is handled by the executor (permanent redirs).
    if argv.len() < 2 {
        return Ok(0);
    }
    if restricted(sh, "exec") {
        return Ok(1);
    }
    let mut i = 1;
    let mut name = None;
    while i < argv.len() && argv[i].starts_with('-') {
        if argv[i] == "--" {
            i += 1;
            break;
        }
        // -a NAME (also -ca NAME, -aNAME): what the program is told it is.
        if let Some(at) = argv[i].find('a') {
            name = if at + 1 < argv[i].len() {
                Some(argv[i][at + 1..].to_string())
            } else {
                i += 1;
                argv.get(i).cloned()
            };
        }
        i += 1;
    }
    if i >= argv.len() {
        return Ok(0);
    }
    if let (Some(name), Some(("sh" | "bash", b_sh))) = (name, argv.get(i).map(|a| (a.as_str(), b_sh as fn(&mut Shell, &[String]) -> R))) {
        // A shell shows it as $0 and may go by it (sh, -bash).
        let mut args = argv[i..].to_vec();
        args[0] = name;
        let st = b_sh(sh, &args)?;
        return Err(Ctl::Exit(st));
    }
    let name = &argv[i];
    let missing = if name.contains(['/', '\\']) { !qcore::resolve(&sh.cwd, name).exists() && matches!(sh.resolve(name), Resolved::NotFound) } else { matches!(sh.resolve(name), Resolved::NotFound) };
    if missing && !crate::envimport::auto_import(sh, name, None) {
        sh.error(if name.contains('/') { format!("{}: No such file or directory", qcore::normalize(&qcore::display_path(&qcore::resolve(&sh.cwd, name)))) } else { format!("exec: {name}: not found") });
        // A shell that someone types into goes on, and a script if it wants to.
        return if sh.subshell == 0 && (sh.interactive || shopt_on(sh, "execfail")) { Ok(127) } else { Err(Ctl::Exit(127)) };
    }
    let st = sh.exec_argv(&argv[i..], &[], &[])?;
    Err(Ctl::Exit(st))
}

fn b_source(sh: &mut Shell, argv: &[String]) -> R {
    let usage = format!("{} filename [arguments]", argv[0]);
    if let Err(st) = check_opts(sh, argv, "", &usage) {
        return Ok(st);
    }
    let argv: Vec<String> = if argv.get(1).is_some_and(|a| a == "--") { std::iter::once(argv[0].clone()).chain(argv[2..].iter().cloned()).collect() } else { argv.to_vec() };
    let argv = &argv[..];
    let file = match argv.get(1) {
        Some(f) => f.clone(),
        None => {
            sh.error(format!("{}: filename argument required", argv[0]));
            usage_line(sh, &argv[0], &usage);
            return Ok(2);
        }
    };
    if file.contains(['/', '\\']) && restricted(sh, &format!("{}: {file}", argv[0])) {
        return Ok(1);
    }
    let path = if file.contains('/') || file.contains('\\') || qcore::is_absolute(&file) {
        qcore::resolve(&sh.cwd, &file)
    } else {
        let mut found = None;
        for d in lookup::split_path_list(&sh.get_str("PATH")) {
            let p = qcore::resolve(&sh.cwd, &d).join(&file);
            if p.is_file() {
                found = Some(p);
                break;
            }
        }
        found.unwrap_or_else(|| qcore::resolve(&sh.cwd, &file))
    };
    // source /dev/stdin, /dev/fd/N: the shell's own descriptors.
    let from_fd = match qcore::special_dev(&file) {
        Some(qcore::Dev::Stdin) => Some(0usize),
        Some(qcore::Dev::Fd(n)) => Some(n as usize),
        _ => None,
    };
    let read = match from_fd {
        Some(n) => {
            let fd = sh.fds.get(n).cloned();
            let mut reader = crate::shell::io::ByteReader::new(fd.as_ref());
            let mut bytes = Vec::new();
            let r = loop {
                match reader.next() {
                    Ok(Some(c)) => bytes.push(c),
                    Ok(None) => break Ok(bytes),
                    Err(e) => break Err(e),
                }
            };
            reader.finish();
            r
        }
        None => std::fs::read(&path),
    };
    let src = match read {
        Ok(b) => crate::shell::exec::decode_script(b),
        Err(e) => {
            if sh.opts.posix && !file.contains(['/', '\\']) && e.kind() == std::io::ErrorKind::NotFound {
                sh.error(format!(".: {file}: file not found"));
            } else {
                sh.error(format!("{file}: {}", qcore::strerror(&e)));
            }
            // An ordinary failure (`. ./conf || true`); it ends a script
            // only in POSIX mode, where `.` is a special builtin.
            return if sh.opts.posix && !sh.interactive { Err(Ctl::Error(1)) } else { Ok(1) };
        }
    };
    let saved_pos = if argv.len() > 2 { Some(std::mem::replace(&mut sh.positional, argv[2..].to_vec())) } else { None };
    let saved_name = std::mem::replace(&mut sh.script_name, file.clone());
    let saved_line = sh.lineno;
    let srcname: Arc<str> = Arc::from(file.as_str());
    sh.frames.push(crate::shell::exec::Frame { name: "source".into(), src: srcname.clone(), line: sh.lineno, func: false, args: if sh.opts.extdebug { argv[2..].to_vec() } else { Vec::new() } });
    let saved_src = std::mem::replace(&mut sh.cur_source, srcname);
    sh.source_depth += 1;
    // A sourced file's lines count from 1 (LINENO, errors, BASH_LINENO).
    sh.lineno = 1;
    sh.trace_depth += 1;
    let mut r = sh.eval_string(&src);
    sh.trace_depth -= 1;
    if matches!(r, Ok(_) | Err(Ctl::Return(_))) {
        if let Some(t) = sh.traps.get("RETURN").filter(|t| !t.is_empty() && !sh.in_return_trap).cloned() {
            sh.in_return_trap = true;
            if let Err(e) = sh.run_trap(&t) {
                r = Err(e);
            }
            sh.in_return_trap = false;
        }
    }
    sh.source_depth -= 1;
    sh.frames.pop();
    sh.cur_source = saved_src;
    sh.script_name = saved_name;
    sh.lineno = saved_line;
    if let Some(p) = saved_pos {
        sh.positional = p;
    }
    match r {
        Err(Ctl::Return(s)) => Ok(s),
        other => other,
    }
}

fn sig_name(s: &str) -> Option<String> {
    if let Ok(n) = s.parse::<u32>() {
        return if n == 0 { Some("EXIT".into()) } else { super::exec::signal_text(n).map(|t| t.into_owned()) };
    }
    let u = s.to_ascii_uppercase();
    let bare = u.strip_prefix("SIG").unwrap_or(&u);
    if matches!(u.as_str(), "EXIT" | "ERR" | "DEBUG" | "RETURN") {
        return Some(u);
    }
    (1..=64).filter_map(super::exec::signal_text).find(|t| t == bare).map(|t| t.into_owned())
}

/// A trap's name as `trap` prints it: SIGINT, but EXIT.
fn trap_name(k: &str) -> String {
    if super::exec::signal_number(k) == 0 { k.to_string() } else { format!("SIG{k}") }
}

/// `trap -l`, `kill -l`: bash's five columns.
fn signal_table() -> String {
    let mut s = String::new();
    for (i, (n, t)) in (1..=64).filter_map(|n| super::exec::signal_text(n).map(|t| (n, t))).enumerate() {
        s.push_str(&format!("{n:2}) SIG{t}{}", if i % 5 == 4 { '\n' } else { '\t' }));
    }
    s.push('\n');
    s
}

fn b_trap(sh: &mut Shell, argv: &[String]) -> R {
    const USAGE: &str = "trap [-lp] [[arg] signal_spec ...]";
    if argv.iter().any(|a| a.contains("BASH_COMMAND")) {
        crate::shell::parser::COMMAND_ASKED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if let Err(st) = check_opts(sh, argv, "lp", USAGE) {
        return Ok(st);
    }
    let mut args: &[String] = &argv[1..];
    let (mut list, mut print) = (false, false);
    while let Some(a) = args.first().filter(|a| a.starts_with('-') && a.len() > 1) {
        args = &args[1..];
        if a == "--" {
            break;
        }
        list |= a.contains('l');
        print |= a.contains('p');
    }
    if list {
        return Ok(out(sh, &signal_table()));
    }
    if print || args.is_empty() {
        let mut st = 0;
        let mut keys: Vec<String> = Vec::new();
        // A subshell lists those of the shell around it until it sets one.
        let traps = sh.traps_above.as_ref().unwrap_or(&sh.traps);
        if args.is_empty() {
            keys.extend(traps.keys().cloned());
            // By number: EXIT first, ERR and the like last.
            keys.sort_by_key(|k| (if k == "EXIT" { 0 } else if k.len() > 2 && super::exec::signal_number(k) == 0 { 99 } else { super::exec::signal_number(k) }, k.clone()));
        }
        for a in args {
            match sig_name(a) {
                Some(k) => keys.push(k),
                None => {
                    sh.error(format!("trap: {a}: invalid signal specification"));
                    st = 1;
                }
            }
        }
        let s: String = keys.iter().filter_map(|k| traps.get(k).map(|t| format!("trap -- {} {}\n", alias_quote(t), trap_name(k)))).collect();
        out(sh, &s);
        return Ok(st);
    }
    // One word, or a number first: those signals go back to the default.
    let reset = args.len() == 1 || args[0] == "-" || args[0].bytes().all(|b| b.is_ascii_digit()) && !args[0].is_empty() && sig_name(&args[0]).is_some();
    if args.len() == 1 && sig_name(&args[0]).is_none() {
        usage_line(sh, "trap", USAGE);
        return Ok(2);
    }
    let action = if reset { None } else { Some(args[0].clone()) };
    let sigs = if args[0] == "-" || !reset { &args[1..] } else { args };
    // What the shell around this one had is no longer listed.
    sh.traps_above = None;
    let mut st = 0;
    for s in sigs {
        let Some(n) = sig_name(s) else {
            sh.error(format!("trap: {s}: invalid signal specification"));
            st = 1;
            continue;
        };
        let traps = Arc::make_mut(&mut sh.traps);
        match &action {
            None => {
                traps.remove(&n);
            }
            Some(a) => {
                traps.insert(n, a.clone());
            }
        }
    }
    if sh.subshell == 0 {
        let bits = |empty: bool| sh.traps.iter().filter(|(_, t)| !empty || t.is_empty()).map(|(k, _)| super::exec::signal_number(k)).filter(|&n| n < 32).fold(0, |b, n| b | 1 << n);
        let int = if sh.int_ignored { 1 << qcore::signals::INT } else { 0 };
        sh.top_sig.trapped.store(bits(false), std::sync::atomic::Ordering::SeqCst);
        sh.top_sig.ignored.store(bits(true) | int, std::sync::atomic::Ordering::SeqCst);
    }
    // trap '' INT also protects what the shell runs.
    let ignored = sh.int_ignored || sh.traps.get("INT").is_some_and(|t| t.is_empty());
    if ignored != qcore::signals::ignoring_int() {
        qcore::signals::set_ignore_int(ignored);
    }
    Ok(st)
}

fn b_times(sh: &mut Shell, _argv: &[String]) -> R {
    let (u, s) = crate::sys::self_times();
    let (cu, cs) = crate::sys::children_times();
    let f = |t: u64| {
        let secs = t as f64 / 1e7;
        format!("{}m{:.3}s", (secs / 60.0) as u64, secs % 60.0)
    };
    Ok(out(sh, &format!("{} {}\n{} {}\n", f(u), f(s), f(cu), f(cs))))
}

// ------------------------------------------------------------ aliases / type / command

/// bash prints alias values in single quotes, always.
fn alias_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn b_alias(sh: &mut Shell, argv: &[String]) -> R {
    if let Err(st) = check_opts(sh, argv, "p", "alias [-p] [name[=value] ... ]") {
        return Ok(st);
    }
    let args: Vec<&String> = argv[1..].iter().filter(|a| a.as_str() != "-p" && a.as_str() != "--").collect();
    if args.is_empty() {
        let mut keys: Vec<&String> = sh.aliases.keys().collect();
        keys.sort();
        let s: String = keys.iter().map(|k| format!("alias {}={}\n", k, alias_quote(&sh.aliases[*k]))).collect();
        return Ok(out(sh, &s));
    }
    let mut st = 0;
    for a in args {
        match a.find('=') {
            Some(i) => {
                Arc::make_mut(&mut sh.aliases).insert(a[..i].to_string(), a[i + 1..].to_string());
            }
            None => match sh.aliases.get(a.as_str()) {
                Some(v) => {
                    let line = format!("alias {}={}\n", a, alias_quote(v));
                    out(sh, &line);
                }
                None => {
                    sh.error(format!("alias: {a}: not found"));
                    st = 1;
                }
            },
        }
    }
    Ok(st)
}

fn b_unalias(sh: &mut Shell, argv: &[String]) -> R {
    if let Err(st) = check_opts(sh, argv, "a", "unalias [-a] name [name ...]") {
        return Ok(st);
    }
    if argv.len() < 2 {
        sh.error("unalias: usage: unalias [-a] name [name ...]");
        return Ok(2);
    }
    let mut st = 0;
    for a in &argv[1..] {
        if a == "--" {
            continue;
        }
        if a == "-a" {
            Arc::make_mut(&mut sh.aliases).clear();
        } else if Arc::make_mut(&mut sh.aliases).remove(a.as_str()).is_none() {
            sh.error(format!("unalias: {a}: not found"));
            st = 1;
        }
    }
    Ok(st)
}

const KEYWORDS: &[&str] = &["if", "then", "else", "elif", "fi", "case", "esac", "for", "select", "while", "until", "do", "done", "in", "function", "time", "{", "}", "!", "[[", "]]"];

/// Describe a command: (kind, text) for `type`/`command -v`.
fn describe(sh: &mut Shell, name: &str, no_funcs: bool) -> Option<(&'static str, String)> {
    if !no_funcs && sh.funcs.contains_key(name) && name.contains('/') {
        return Some(("function", name.into()));
    }
    // A name with a slash is that file, shown as written.
    if name.contains(['/', '\\']) {
        let p = qcore::resolve(&sh.cwd, name);
        return lookup::executable_path(sh, &p).map(|_| ("file", name.to_string()));
    }
    if sh.opts.expand_aliases {
        if let Some(a) = sh.aliases.get(name) {
            return Some(("alias", a.clone()));
        }
    }
    if KEYWORDS.contains(&name) {
        return Some(("keyword", name.into()));
    }
    if !no_funcs && sh.funcs.contains_key(name) {
        return Some(("function", name.into()));
    }
    if is_builtin(sh, name) {
        return Some(("builtin", name.into()));
    }
    // QPSH_NATIVE and weak applets (link) defer to the program on PATH.
    if crate::applets::find(name).is_some() && !lookup::applet_disabled(sh, name) {
        if let Some(p) = lookup::overriding(sh, name) {
            return Some(("file", shown_path(sh, &p)));
        }
        if !matches!(lookup::resolve(sh, name), lookup::Resolved::External(_)) {
            return Some(("applet", name.into()));
        }
    }
    match lookup::resolve(sh, name) {
        Resolved::External(p) => Some(("file", shown_path(sh, &p))),
        Resolved::Applet(..) => Some(("applet", name.into())),
        Resolved::Builtin(_) | Resolved::Special(_) => Some(("builtin", name.into())),
        // (A function and nothing else, with -f.)
        Resolved::Function(_) => lookup::find_in_path(sh, name).map(|p| ("file", shown_path(sh, &p))),
        Resolved::NotFound => None,
    }
}

/// A builtin that `enable -n` didn't turn off.
fn is_builtin(sh: &Shell, name: &str) -> bool {
    (special(name).is_some() || regular(name).is_some()) && !sh.disabled.contains(name)
}

/// A file found through PATH, as the folder is written there: `bin/x`, not `C:/here/bin/x`.
fn shown_path(sh: &Shell, p: &std::path::Path) -> String {
    let whole = qcore::display_path(p);
    let (Some(dir), Some(name)) = (p.parent(), p.file_name()) else { return whole };
    let relative = |d: &str| !d.is_empty() && !qcore::is_absolute(d) && !d.starts_with(['/', '~']) && qcore::resolve(&sh.cwd, d) == dir;
    match lookup::split_path_list(&sh.get_str("PATH")).iter().find(|d| relative(d)) {
        Some(d) => format!("{}/{}", d.trim_end_matches('/'), name.to_string_lossy()),
        None => whole,
    }
}

/// `type -a`: everything `name` stands for, in the order it is looked up.
fn describe_all(sh: &mut Shell, name: &str, no_funcs: bool) -> Vec<(&'static str, String)> {
    let mut all = Vec::new();
    if name.contains(['/', '\\']) {
        all.extend(describe(sh, name, no_funcs));
        return all;
    }
    if let Some(a) = sh.aliases.get(name).filter(|_| sh.opts.expand_aliases) {
        all.push(("alias", a.clone()));
    }
    if KEYWORDS.contains(&name) {
        all.push(("keyword", name.into()));
    }
    if !no_funcs && sh.funcs.contains_key(name) {
        all.push(("function", name.into()));
    }
    if is_builtin(sh, name) {
        all.push(("builtin", name.into()));
    }
    let mut files = lookup::find_all(sh, name);
    if !is_builtin(sh, name) && crate::applets::find(name).is_some() && !lookup::applet_disabled(sh, name) {
        if lookup::overriding(sh, name).is_some() {
            all.push(("file", shown_path(sh, &files.remove(0))));
        }
        all.push(("applet", name.into()));
    }
    all.extend(files.into_iter().map(|p| ("file", shown_path(sh, &p))));
    if all.is_empty() {
        // gcc that is clang and the like.
        all.extend(describe(sh, name, no_funcs));
    }
    all
}

fn b_type(sh: &mut Shell, argv: &[String]) -> R {
    if let Err(st) = check_opts(sh, argv, "afptP", "type [-afptP] name [name ...]") {
        return Ok(st);
    }
    let mut i = 1;
    let mut opts = String::new();
    while let Some(a) = argv.get(i).filter(|a| a.starts_with('-') && a.len() > 1) {
        i += 1;
        if a == "--" {
            break;
        }
        opts.push_str(&a[1..]);
    }
    let on = |c: char| opts.contains(c);
    let mut st = 0;
    let mut s = String::new();
    for a in &argv[i..] {
        let mut found = if on('a') { describe_all(sh, a, on('f')) } else { describe(sh, a, on('f')).into_iter().collect() };
        if on('P') {
            // A program, whatever else has that name.
            found = lookup::find_all(sh, a).into_iter().map(|p| ("file", shown_path(sh, &p))).collect();
            found.truncate(if on('a') { usize::MAX } else { 1 });
        }
        if found.is_empty() {
            if !on('t') && !on('p') && !on('P') {
                out(sh, &std::mem::take(&mut s));
                sh.error(format!("type: {a}: not found"));
            }
            st = 1;
        }
        for (kind, text) in found {
            if on('t') {
                // A qpsh tool is a program as far as scripts go.
                s.push_str(if kind == "applet" { "file" } else { kind });
                s.push('\n');
            } else if on('p') || on('P') {
                let text = if kind == "applet" { lookup::tool_file(sh, a).map(|p| qcore::display_path(&p)) } else { Some(text) };
                if let Some(text) = text.filter(|_| matches!(kind, "file" | "applet")) {
                    s.push_str(&format!("{text}\n"));
                }
            } else {
                s.push_str(&described(sh, a, kind, &text));
            }
        }
    }
    out(sh, &s);
    Ok(st)
}

/// `type`'s and `command -V`'s sentence.
fn described(sh: &Shell, a: &str, kind: &str, text: &str) -> String {
    match kind {
        "alias" => format!("{a} is aliased to `{text}'\n"),
        "keyword" => format!("{a} is a shell keyword\n"),
        "function" => format!("{a} is a function\n{}", sh.func_listing(a).unwrap_or_default()),
        "builtin" if special(a).is_some() && sh.opts.posix => format!("{a} is a special shell builtin\n"),
        "builtin" => format!("{a} is a shell builtin\n"),
        "applet" => format!("{a} is a qpsh builtin (native in-process applet)\n"),
        _ => format!("{a} is {text}\n"),
    }
}

fn b_command(sh: &mut Shell, argv: &[String]) -> R {
    if let Err(st) = check_opts(sh, argv, "pVv", "command [-pVv] command [arg ...]") {
        return Ok(st);
    }
    let mut i = 1;
    let (mut v, mut vv, mut standard) = (false, false, false);
    while let Some(a) = argv.get(i).filter(|a| a.starts_with('-') && a.len() > 1) {
        i += 1;
        if a == "--" {
            break;
        }
        v |= a.contains('v');
        vv |= a.contains('V');
        standard |= a.contains('p');
    }
    if standard && restricted(sh, "command: -p") {
        return Ok(1);
    }
    if i >= argv.len() {
        return Ok(0);
    }
    if v || vv {
        let mut found_any = false;
        let mut s = String::new();
        for a in &argv[i..] {
            match describe(sh, a, false) {
                Some((kind, text)) => {
                    if vv {
                        s.push_str(&described(sh, a, kind, &text));
                    } else if kind == "alias" {
                        s.push_str(&format!("alias {a}={}\n", alias_quote(&text)));
                    } else {
                        s.push_str(&format!("{text}\n"));
                    }
                    found_any = true;
                }
                None => {
                    if vv {
                        sh.error(format!("command: {a}: not found"));
                    }
                }
            }
        }
        out(sh, &s);
        return Ok(if found_any { 0 } else { 1 });
    }
    // Run, bypassing functions.
    let args = &argv[i..];
    let name = args[0].as_str();
    if let Some(f) = special(name).or_else(|| regular(name)) {
        // (`command` before a special one: an error doesn't end the shell.)
        return match f(sh, args) {
            Err(Ctl::Error(s)) => Ok(s),
            r => r,
        };
    }
    if let Some((f, canon)) = crate::applets::find(name) {
        // -p: the tool itself, whatever a script put before it on PATH.
        return match lookup::overriding(sh, name).filter(|_| !standard) {
            Some(p) => Ok(sh.run_external(&p, args)),
            None => Ok(crate::host::run_applet(sh, f, canon, args)),
        };
    }
    // (-p: only where the system's own programs are.)
    if standard && !name.contains(['/', '\\']) {
        let root = sh.get("SYSTEMROOT").or_else(|| sh.get("SystemRoot")).unwrap_or_else(|| "C:/Windows".into());
        let path = std::mem::replace(&mut Arc::make_mut(&mut sh.vars).entry("PATH".into()).or_insert(Var::none()).value, Some(super::vars::Value::Str(format!("{root}\\System32;{root}"))));
        let found = lookup::find_in_path(sh, name);
        if let Some(v) = Arc::make_mut(&mut sh.vars).get_mut("PATH") {
            v.value = path;
        }
        return match found {
            Some(p) => Ok(sh.run_external(&p, args)),
            None => {
                sh.error(format!("{name}: command not found"));
                Ok(127)
            }
        };
    }
    match lookup::resolve(sh, name) {
        Resolved::External(p) => Ok(sh.run_external(&p, args)),
        Resolved::Function(_) => match lookup::find_in_path(sh, name) {
            Some(p) => Ok(sh.run_external(&p, args)),
            None => {
                sh.error(format!("{name}: command not found"));
                Ok(127)
            }
        },
        Resolved::Applet(f, c) => Ok(crate::host::run_applet(sh, f, c, args)),
        Resolved::Builtin(f) | Resolved::Special(f) => f(sh, args),
        Resolved::NotFound => {
            sh.error(format!("{name}: command not found"));
            Ok(127)
        }
    }
}

fn b_builtin(sh: &mut Shell, argv: &[String]) -> R {
    let argv: Vec<String> = if argv.get(1).is_some_and(|a| a == "--") { std::iter::once(argv[0].clone()).chain(argv[2..].iter().cloned()).collect() } else { argv.to_vec() };
    if argv.len() < 2 {
        return Ok(0);
    }
    let name = argv[1].as_str();
    if !is_bash_builtin(name) && !matches!(name, "vsenv" | "oneapi" | "batenv" | "cygpath") {
        sh.error(format!("builtin: {name}: not a shell builtin"));
        return Ok(1);
    }
    if sh.disabled.contains(name) {
        sh.error(format!("builtin: {name}: not a shell builtin"));
        return Ok(1);
    }
    if let Some(f) = special(name).or_else(|| regular(name)) {
        return f(sh, &argv[1..]);
    }
    // Applets that stand for bash builtins (test, printf, echo...).
    if matches!(name, "test" | "[" | "printf" | "echo" | "kill" | "pwd" | "true" | "false") {
        if let Some((f, canon)) = crate::applets::find(name) {
            return Ok(crate::host::run_applet(sh, f, canon, &argv[1..]));
        }
    }
    sh.error(format!("builtin: {name}: not a shell builtin"));
    Ok(1)
}

fn b_hash(sh: &mut Shell, argv: &[String]) -> R {
    if let Err(st) = check_opts(sh, argv, "lrp:dt", "hash [-lr] [-p pathname] [-dt] [name ...]") {
        return Ok(st);
    }
    if !sh.opts.hashall {
        sh.error("hash: hashing disabled");
        return Ok(1);
    }
    // -p PATH NAME, -d NAME, -t NAME (-l: as commands that can be read again)
    let opts: String = argv[1..].iter().take_while(|a| a.starts_with('-') && *a != "--").map(|a| &a[1..]).collect();
    if let Some(p) = opts.find(['p', 'd', 't']) {
        let mut names = argv[1..].iter().skip_while(|a| a.starts_with('-'));
        let path = if opts[p..].starts_with('p') { names.next() } else { None };
        if let Some(p) = path.filter(|_| sh.opts.restricted) {
            if p.contains(['/', '\\']) {
                restricted(sh, &format!("hash: {p}"));
                return Ok(1);
            }
            if lookup::find_in_path(sh, p).is_none() {
                sh.error(format!("hash: {p}: not found"));
                return Ok(1);
            }
        }
        let mut st = 0;
        for n in names {
            let known = sh.hashed.lock().unwrap().get(n).cloned();
            match (path, known) {
                (Some(p), _) => {
                    sh.hashed.lock().unwrap().insert(n.clone(), qcore::resolve(&sh.cwd, p));
                }
                (None, Some(_)) if opts.contains('d') => {
                    sh.hashed.lock().unwrap().remove(n);
                }
                (None, Some(p)) => {
                    let p = qcore::display_path(&p);
                    let many = argv.iter().filter(|a| !a.starts_with('-')).count() > 2;
                    out(sh, &if opts.contains('l') { format!("builtin hash -p {p} {n}\n") } else if many { format!("{n}\t{p}\n") } else { format!("{p}\n") });
                }
                (None, None) => {
                    sh.error(format!("hash: {n}: not found"));
                    st = 1;
                }
            }
        }
        return Ok(st);
    }
    let mut missing = 0;
    for n in argv[1..].iter().filter(|a| !a.starts_with('-')) {
        if !n.contains('/') && lookup::find_in_path(sh, n).is_none() && crate::applets::find(n).is_none() {
            sh.error(format!("hash: {n}: not found"));
            missing = 1;
        }
    }
    if missing != 0 {
        return Ok(missing);
    }
    if argv.iter().any(|a| a == "-r") {
        sh.hashed.lock().unwrap().clear();
        lookup::clear_cache();
        return Ok(0);
    }
    if argv.len() == 1 {
        let h = sh.hashed.lock().unwrap();
        if h.is_empty() {
            drop(h);
            out(sh, "hash: hash table empty\n");
            return Ok(0);
        }
        let s: String = std::iter::once("hits\tcommand\n".to_string()).chain(h.values().map(|v| format!("   0\t{}\n", qcore::display_path(v)))).collect();
        drop(h);
        return Ok(out(sh, &s));
    }
    let mut st = 0;
    for a in &argv[1..] {
        if a.starts_with('-') {
            continue;
        }
        match lookup::find_in_path(sh, a) {
            Some(p) => {
                sh.hashed.lock().unwrap().insert(a.clone(), p);
            }
            None => {
                sh.error(format!("hash: {a}: not found"));
                st = 1;
            }
        }
    }
    Ok(st)
}

fn b_getopts(sh: &mut Shell, argv: &[String]) -> R {
    let r = getopts_inner(sh, argv)?;
    if let Some(name) = argv.get(2) {
        if !crate::shell::parser::is_name(name) {
            sh.error(format!("getopts: `{name}': not a valid identifier"));
            return Ok(1);
        }
    }
    Ok(r)
}

/// (A readonly OPTARG is an error that stops nothing.)
fn optarg(sh: &mut Shell, v: String) {
    if let Err(e) = sh.set("OPTARG", v) {
        sh.error(e);
    }
}

fn getopts_inner(sh: &mut Shell, argv: &[String]) -> R {
    const USAGE: &str = "getopts optstring name [arg ...]";
    if let Err(st) = check_opts(sh, argv, "", USAGE) {
        return Ok(st);
    }
    let argv = if argv.get(1).is_some_and(|a| a == "--") { &argv[1..] } else { argv };
    if argv.len() < 3 {
        usage_line(sh, "getopts", USAGE);
        return Ok(2);
    }
    let optstring = argv[1].clone();
    let name = argv[2].clone();
    let args: Vec<String> = if argv.len() > 3 { argv[3..].to_vec() } else { sh.positional.clone() };
    let silent = optstring.starts_with(':');
    let mut optind: usize = sh.get_str("OPTIND").parse().unwrap_or(1).max(1);
    // detect OPTIND reset by the script
    let key = format!("{}", optind);
    if sh.var("\u{1}getopts_ind").and_then(|v| v.value.as_ref()).and_then(|v| v.scalar()) != Some(&key) {
        sh.getopts_sub = 0;
    }
    let finish = |sh: &mut Shell, optind: usize| -> R {
        let _ = sh.set(&name, "?");
        let _ = sh.set_optind_from_getopts(optind);
        let _ = sh.unset("OPTARG");
        sh.getopts_sub = 0;
        let _ = sh.set("\u{1}getopts_ind", optind.to_string());
        Ok(1)
    };
    if optind > args.len() {
        return finish(sh, args.len() + 1);
    }
    let arg: Vec<char> = args[optind - 1].chars().collect();
    if sh.getopts_sub == 0 {
        if arg.len() < 2 || arg[0] != '-' {
            return finish(sh, optind);
        }
        if arg == ['-', '-'] {
            return finish(sh, optind + 1);
        }
        sh.getopts_sub = 1;
    }
    let c = arg[sh.getopts_sub];
    sh.getopts_sub += 1;
    let at_end = sh.getopts_sub >= arg.len();
    if at_end {
        optind += 1;
        sh.getopts_sub = 0;
    }
    let pos = optstring.find(c).filter(|_| c != ':');
    let mut result_name = c.to_string();
    match pos {
        None => {
            if silent {
                optarg(sh, c.to_string());
            } else {
                if sh.get("OPTERR").as_deref() != Some("0") {
                    sh.error_no_line(&format!("illegal option -- {c}"));
                }
                let _ = sh.unset("OPTARG");
            }
            result_name = "?".into();
        }
        Some(p) => {
            let needs = optstring[p + c.len_utf8()..].starts_with(':');
            if needs {
                if !at_end {
                    let rest: String = arg[sh.getopts_sub..].iter().collect();
                    optarg(sh, rest);
                    optind += 1;
                    sh.getopts_sub = 0;
                } else if optind <= args.len() {
                    optarg(sh, args[optind - 1].clone());
                    optind += 1;
                } else if silent {
                    optarg(sh, c.to_string());
                    result_name = ":".into();
                } else {
                    sh.error_no_line(&format!("option requires an argument -- {c}"));
                    let _ = sh.unset("OPTARG");
                    result_name = "?".into();
                }
            } else {
                let _ = sh.unset("OPTARG");
            }
        }
    }
    let set = sh.set(&name, result_name);
    let _ = sh.set_optind_from_getopts(optind);
    let _ = sh.set("\u{1}getopts_ind", optind.to_string());
    if let Err(e) = set {
        sh.error(from_builtin("getopts", e));
        return Ok(1);
    }
    Ok(0)
}

/// An assignment's error, with the name of the builtin where bash has it.
fn from_builtin(cmd: &str, e: String) -> String {
    if e.starts_with('`') { format!("{cmd}: {e}") } else { e }
}

// ------------------------------------------------------------ jobs

/// A job of this shell by %spec or pid (`any`: a pid of any shell's job,
/// for kill).
fn find_job_of(sh: &Shell, spec: &str, any: bool) -> Option<usize> {
    let jobs = global().jobs.lock().unwrap();
    let own = visible_jobs(sh, &jobs);
    if let Some(n) = spec.strip_prefix('%') {
        if n.is_empty() || n == "%" || n == "+" {
            return own.last().copied();
        }
        if n == "-" {
            return own.len().checked_sub(2).map(|k| own[k]);
        }
        if let Ok(id) = n.parse::<usize>() {
            return own.into_iter().find(|&i| jobs[i].id == id);
        }
        return own.into_iter().find(|&i| jobs[i].cmd.starts_with(n));
    }
    let pid: u32 = spec.parse().ok()?;
    jobs.iter().position(|j| j.pid == pid && (any || j.owner & !super::exec::PROCSUB == sh.shell_id))
}

fn find_job(sh: &Shell, spec: &str) -> Option<usize> {
    find_job_of(sh, spec, false)
}

/// The jobs this shell lists: its own, or (a subshell without any) its
/// parent's.
fn visible_jobs(sh: &Shell, jobs: &[super::exec::Job]) -> Vec<usize> {
    let own: Vec<usize> = jobs.iter().enumerate().filter(|(_, j)| j.owner == sh.shell_id).map(|(i, _)| i).collect();
    if own.is_empty() && sh.parent_shell != 0 {
        return jobs.iter().enumerate().filter(|(_, j)| j.owner == sh.parent_shell).map(|(i, _)| i).collect();
    }
    own
}

/// Wait for the job with this pid, polling it in the table (where kill can
/// still find it), checking for interrupts and kill of this shell. The
/// finished job leaves the table.
fn wait_pid(sh: &mut Shell, pid: u32) -> Result<Waited, Ctl> {
    let (mut end, mut ended) = (None, false);
    loop {
        {
            let mut jobs = global().jobs.lock().unwrap();
            let Some(i) = jobs.iter().position(|j| j.pid == pid) else { return Ok(Waited::Done(127)) };
            if let Some(s) = jobs[i].poll() {
                jobs.remove(i);
                sh.remember_job(pid, s);
                return Ok(Waited::Done(s));
            }
            if end.is_none() {
                end = jobs[i].ends();
            }
        }
        let n = sh.take_signals()?;
        if n != 0 {
            return Ok(Waited::Signal(n));
        }
        ended = crate::sys::wait_end(end.as_slice(), 2, ended);
    }
}

enum Waited {
    Done(i32),
    /// A trap ran for this signal meanwhile: `wait` ends with 128+N and the
    /// job stays.
    Signal(u32),
}

/// The pid of a job of this shell, by %spec or pid.
fn job_pid(sh: &Shell, spec: &str) -> Option<u32> {
    let i = find_job(sh, spec)?;
    Some(global().jobs.lock().unwrap().get(i)?.pid)
}

fn b_wait(sh: &mut Shell, argv: &[String]) -> R {
    const USAGE: &str = "wait [-fn] [-p var] [id ...]";
    if let Err(st) = check_opts(sh, argv, "fnp:", USAGE) {
        return Ok(st);
    }
    let (mut i, mut any, mut var) = (1, false, None::<String>);
    while let Some(a) = argv.get(i).filter(|a| a.starts_with('-') && a.len() > 1) {
        i += 1;
        if a == "--" {
            break;
        }
        any |= a.split('p').next().is_some_and(|o| o.contains('n'));
        if let Some(at) = a.find('p') {
            let v = if at + 1 < a.len() {
                a[at + 1..].to_string()
            } else {
                i += 1;
                argv.get(i - 1).cloned().unwrap_or_default()
            };
            if !sh.valid_target(&v) {
                sh.error(format!("wait: `{v}': not a valid identifier"));
                return Ok(1);
            }
            let _ = sh.unset_scoped(&v);
            var = Some(v);
        }
    }
    // -p: which job it was.
    let done = |sh: &mut Shell, pid: u32| {
        if let Some(v) = &var {
            let _ = sh.set_target(v, pid.to_string());
        }
    };
    let owner = sh.shell_id;
    let args = &argv[i.min(argv.len())..];
    if any {
        // The next job to finish, of all or of those named (or one that
        // finished unwaited); it leaves the table, as in bash.
        let mut of = Vec::new();
        for a in args {
            match job_pid(sh, a) {
                Some(p) => of.push(p),
                None => sh.error(format!("wait: {a}: no such job")),
            }
        }
        let mut ended = false;
        loop {
            let ends: Vec<_> = {
                let mut jobs = global().jobs.lock().unwrap();
                let mine = |j: &super::exec::Job| if args.is_empty() { j.owner == owner } else { of.contains(&j.pid) };
                if !jobs.iter().any(mine) {
                    return Ok(127);
                }
                if let Some(i) = jobs.iter_mut().position(|j| mine(j) && j.poll().is_some()) {
                    let j = jobs.remove(i);
                    drop(jobs);
                    let st = j.status.unwrap_or(0);
                    sh.remember_job(j.pid, st);
                    done(sh, j.pid);
                    return Ok(st);
                }
                jobs.iter().filter(|j| mine(j)).filter_map(|j| j.ends()).collect()
            };
            ended = crate::sys::wait_end(&ends, 2, ended);
            let n = sh.take_signals()?;
            if n != 0 {
                return Ok(128 + n as i32);
            }
        }
    }
    if args.is_empty() {
        loop {
            let pid = {
                let jobs = global().jobs.lock().unwrap();
                jobs.iter().find(|j| j.status.is_none() && j.owner == owner).map(|j| j.pid)
            };
            match pid {
                Some(p) => match wait_pid(sh, p)? {
                    Waited::Done(_) => {}
                    Waited::Signal(n) => return Ok(128 + n as i32),
                },
                None => break,
            }
        }
        global().jobs.lock().unwrap().retain(|j| j.status.is_none() || j.owner != owner);
        // The last process substitution too (`cmd > >(tee log); wait`),
        // unless this shell itself writes to one.
        if let Some(p) = sh.last_bg.filter(|_| !sh.holds_procsub) {
            if global().jobs.lock().unwrap().iter().any(|j| j.pid == p && j.owner == super::exec::PROCSUB | owner) {
                wait_pid(sh, p)?;
            }
        }
        sh.waited.clear();
        sh.coprocs_ended();
        return Ok(0);
    }
    let mut st = 0;
    for a in args {
        match job_pid(sh, a) {
            Some(p) => match wait_pid(sh, p)? {
                Waited::Done(s) => {
                    st = s;
                    done(sh, p);
                }
                Waited::Signal(n) => return Ok(128 + n as i32),
            },
            // A disowned one: nothing to wait for, but no mistake (bash).
            None if a.parse().is_ok_and(|p: u32| global().jobs.lock().unwrap().iter().any(|j| j.pid == p && j.owner == 0)) => st = 0,
            // One that was waited for before: bash remembers how it ended.
            None if let Some(s) = a.parse().ok().and_then(|p: u32| sh.job_ended(p)) => st = s,
            None if a.starts_with('%') => {
                sh.error(format!("wait: {a}: no such job"));
                st = 127;
            }
            None if a.parse::<u32>().is_err() => {
                sh.error(format!("wait: `{a}': not a pid or valid job spec"));
                st = 1;
            }
            None => {
                sh.error(format!("wait: pid {a} is not a child of this shell"));
                st = 127;
            }
        }
    }
    Ok(st)
}

fn b_jobs(sh: &mut Shell, argv: &[String]) -> R {
    let pids_only = argv.iter().any(|a| a == "-p");
    let long = argv.iter().any(|a| a == "-l");
    let (mut s, mut status) = (String::new(), 0);
    // `jobs %1`: only these.
    let mut only = Vec::new();
    for a in argv[1..].iter().filter(|a| !a.starts_with('-')) {
        match find_job(sh, a) {
            Some(i) => only.push(i),
            None => {
                sh.error(format!("jobs: {a}: no such job"));
                status = 1;
            }
        }
    }
    if status != 0 && only.is_empty() {
        return Ok(1);
    }
    {
        let mut jobs = global().jobs.lock().unwrap();
        let vis = visible_jobs(sh, &jobs);
        let n = vis.len();
        for (i, &k) in vis.iter().enumerate().filter(|(_, k)| only.is_empty() || only.contains(k)) {
            let j = &mut jobs[k];
            let st = j.poll();
            if pids_only {
                s.push_str(&format!("{}\n", j.pid));
                continue;
            }
            let mark = if i + 1 == n { '+' } else if i + 2 == n { '-' } else { ' ' };
            let state = match st {
                None => "Running".to_string(),
                Some(0) => "Done".to_string(),
                Some(c) => format!("Exit {c}"),
            };
            let end = if st.is_none() { " &" } else { "" };
            if long {
                s.push_str(&format!("[{}]{} {} {:<24}{}{end}\n", j.id, mark, j.pid, state, j.cmd));
            } else {
                s.push_str(&format!("[{}]{}  {:<24}{}{end}\n", j.id, mark, state, j.cmd));
            }
            if st.is_some() {
                j.reported = true;
            }
        }
        // Reported finished jobs leave the table; a subshell listing its
        // parent's jobs leaves them alone.
        let owner = sh.shell_id;
        jobs.retain(|j| match j.status {
            Some(st) if j.reported && j.owner == owner => {
                sh.remember_job(j.pid, st);
                false
            }
            _ => true,
        });
    }
    Ok(out(sh, &s).max(status))
}

/// The job that `fg` or `bg` is about, or what is wrong with it.
fn controlled_job(sh: &Shell, argv: &[String]) -> Result<usize, String> {
    let cmd = &argv[0];
    let jobs = |f: &dyn Fn(&super::exec::Job) -> bool| global().jobs.lock().unwrap().iter().any(f);
    // (Nor in a subshell, which has the jobs around it only to list them.)
    if !sh.interactive && !sh.opts.monitor || sh.subshell > 0 && !jobs(&|j| j.owner == sh.shell_id) {
        return Err(format!("{cmd}: no job control"));
    }
    let spec = argv.get(1).map_or("%%", |s| s.as_str());
    let i = find_job(sh, spec).ok_or_else(|| format!("{cmd}: {}: no such job", if argv.len() > 1 { spec } else { "current" }))?;
    match global().jobs.lock().unwrap().get(i) {
        Some(j) if !j.controlled => Err(format!("{cmd}: job {} started without job control", j.id)),
        _ => Ok(i),
    }
}

fn b_fg(sh: &mut Shell, argv: &[String]) -> R {
    match controlled_job(sh, argv) {
        Ok(i) => {
            let (pid, cmd) = {
                let jobs = global().jobs.lock().unwrap();
                match jobs.get(i) {
                    Some(j) => (j.pid, j.cmd.clone()),
                    None => return Ok(1),
                }
            };
            out(sh, &format!("{cmd}\n"));
            // Ctrl-C is for the job now. A program in its own group can only
            // be sent Ctrl-Break, which some (ping) don't end for: the
            // second Ctrl-C ends it.
            let mut times = 0;
            loop {
                {
                    let mut jobs = global().jobs.lock().unwrap();
                    let Some(i) = jobs.iter().position(|j| j.pid == pid) else { return Ok(127) };
                    if let Some(s) = jobs[i].poll() {
                        jobs.remove(i);
                        return Ok(s);
                    }
                    while let Some(n) = qcore::signals::take() {
                        times += 1;
                        match &jobs[i].kind {
                            super::exec::JobKind::Proc(c) if times > 1 => c.terminate(n),
                            _ => jobs[i].signal(n),
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        Err(e) => {
            sh.error(e);
            Ok(1)
        }
    }
}

/// readonly -f NAME...: functions that can't be redefined or unset.
fn readonly_funcs(sh: &mut Shell, argv: &[String]) -> R {
    let names: Vec<&String> = argv[1..].iter().filter(|a| !a.starts_with('-')).collect();
    if names.is_empty() {
        let mut keys: Vec<String> = sh.funcs.keys().filter(|k| func_readonly(sh, k)).cloned().collect();
        keys.sort();
        let s: String = keys.iter().map(|k| format!("declare -fr {k}\n")).collect();
        return Ok(out(sh, &s));
    }
    let mut st = 0;
    for n in names {
        if sh.funcs.contains_key(n.as_str()) {
            set_func_readonly(sh, n);
        } else {
            sh.error(format!("readonly: {n}: not a function"));
            st = 1;
        }
    }
    Ok(st)
}

/// Readonly functions are marked with a hidden variable, so subshells
/// keep the mark.
pub fn func_readonly(sh: &Shell, name: &str) -> bool {
    sh.vars.contains_key(&format!("\u{1}rofunc_{name}"))
}

fn set_func_readonly(sh: &mut Shell, name: &str) {
    let _ = sh.set(&format!("\u{1}rofunc_{name}"), "1");
}

/// logout leaves an interactive shell; a script gets bash's error.
fn b_logout(sh: &mut Shell, argv: &[String]) -> R {
    if sh.interactive {
        return b_exit(sh, argv);
    }
    sh.error("logout: not login shell: use `exit'");
    Ok(1)
}

/// enable: builtins are always on; asking for one that isn't is an error.
fn b_enable(sh: &mut Shell, argv: &[String]) -> R {
    if let Err(st) = check_opts(sh, argv, "adnpsf:", "enable [-a] [-dnps] [-f filename] [name ...]") {
        return Ok(st);
    }
    let flags = argv[1..].iter().take_while(|a| a.starts_with('-') && a.len() > 1 && *a != "--");
    let (count, flags) = (flags.clone().count(), flags.fold(String::new(), |s, a| s + a));
    let has = |c| flags.contains(c);
    let mut names = &argv[1 + count..];
    if names.first().is_some_and(|a| a == "--") {
        names = &names[1..];
    }
    // (To turn one off is all that a restricted shell can do.)
    if !names.is_empty() && !has('n') && restricted(sh, "enable") {
        return Ok(1);
    }
    if has('f') || has('d') {
        sh.error("enable: builtins from a file: not supported on Windows");
        return Ok(1);
    }
    if names.is_empty() || has('p') {
        let mut all: Vec<&str> = BUILTIN_NAMES.iter().copied().filter(|n| is_bash_builtin(n) && (!has('s') || special(n).is_some())).collect();
        all.sort_unstable();
        let mut s = String::new();
        for n in all {
            let off = sh.disabled.contains(n);
            if has('a') || off == has('n') {
                s.push_str(&format!("enable {}{n}\n", if off { "-n " } else { "" }));
            }
        }
        return Ok(out(sh, &s));
    }
    let mut st = 0;
    for n in names {
        if !is_bash_builtin(n) {
            sh.error(format!("enable: {n}: not a shell builtin"));
            st = 1;
        } else if has('n') {
            Arc::make_mut(&mut sh.disabled).insert(n.clone());
        } else if sh.disabled.contains(n) {
            Arc::make_mut(&mut sh.disabled).remove(n);
        }
    }
    Ok(st)
}

/// bash's own builtins (qpsh's extras like sh, make or vsenv aren't).
pub fn is_bash_builtin(n: &str) -> bool {
    matches!(
        n,
        ":" | "." | "[" | "alias" | "bg" | "bind" | "break" | "builtin" | "caller" | "cd" | "command" | "compgen" | "complete" | "compopt" | "continue" | "declare" | "dirs" | "disown" | "echo" | "enable" | "eval" | "exec" | "exit" | "export" | "false" | "fc" | "fg" | "getopts" | "hash" | "help" | "history" | "jobs" | "kill" | "let" | "local" | "logout" | "mapfile" | "popd" | "printf" | "pushd" | "pwd" | "read" | "readarray" | "readonly" | "return" | "set" | "shift" | "shopt" | "source" | "suspend" | "test" | "times" | "trap" | "true" | "type" | "typeset" | "ulimit" | "umask" | "unalias" | "unset" | "wait"
    )
}

fn b_bg(sh: &mut Shell, argv: &[String]) -> R {
    if let Err(e) = controlled_job(sh, argv) {
        sh.error(e);
        return Ok(1);
    }
    Ok(0)
}

fn b_disown(sh: &mut Shell, argv: &[String]) -> R {
    // No shell's job any more (jobs, wait), but `kill PID` still finds it.
    if argv.iter().any(|a| a == "-a") || argv.len() == 1 {
        let owner = sh.shell_id;
        for j in global().jobs.lock().unwrap().iter_mut().filter(|j| j.owner == owner) {
            j.owner = 0;
        }
        return Ok(0);
    }
    let mut st = 0;
    for a in argv[1..].iter().filter(|a| a.as_str() != "-h" && a.as_str() != "-r") {
        match find_job(sh, a) {
            Some(i) => global().jobs.lock().unwrap()[i].owner = 0,
            None => {
                sh.error(format!("disown: {a}: no such job"));
                st = 1;
            }
        }
    }
    Ok(st)
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> crate::sys::HANDLE;
    fn TerminateProcess(h: crate::sys::HANDLE, code: u32) -> i32;
    fn CloseHandle(h: crate::sys::HANDLE) -> i32;
}

fn b_kill(sh: &mut Shell, argv: &[String]) -> R {
    if argv.len() < 2 {
        usage_line(sh, "kill", "kill [-s sigspec | -n signum | -sigspec] pid | jobspec ... or kill -l [sigspec]");
        return Ok(2);
    }
    let mut i = 1;
    let mut sig = "TERM".to_string();
    if argv[1] == "-l" || argv[1] == "-L" {
        if argv.len() == 2 {
            return Ok(out(sh, &signal_table()));
        }
        let (mut s, mut st) = (String::new(), 0);
        for a in &argv[2..] {
            // A number (or a status, 128+N) gives the name, a name the number.
            let named = match a.parse::<u32>() {
                Ok(n) => sig_name(&(if n > 128 { n - 128 } else { n }).to_string()),
                Err(_) => sig_name(a).map(|k| super::exec::signal_number(&k).to_string()),
            };
            match named {
                Some(t) => s.push_str(&format!("{t}\n")),
                None => {
                    sh.error(format!("kill: {a}: invalid signal specification"));
                    st = 1;
                }
            }
        }
        out(sh, &s);
        return Ok(st);
    }
    if argv[1] == "-s" || argv[1] == "-n" {
        let Some(s) = argv.get(2).cloned() else {
            sh.error(format!("kill: {}: option requires an argument", argv[1]));
            return Ok(2);
        };
        sig = s;
        i = 3;
    } else if argv[1].starts_with('-') && argv[1].len() > 1 && argv[1] != "--" {
        sig = argv[1][1..].to_string();
        i = 2;
    } else if argv[1] == "--" {
        i = 2;
    }
    if sig_name(&sig).is_none() {
        sh.error(format!("kill: {sig}: invalid signal specification"));
        return Ok(1);
    }
    if i >= argv.len() {
        usage_line(sh, "kill", "kill [-s sigspec | -n signum | -sigspec] pid | jobspec ... or kill -l [sigspec]");
        return Ok(2);
    }
    if argv.get(i).is_some_and(|a| a == "--") {
        i += 1;
    }
    let check_only = sig == "0";
    let num = sig.parse::<u32>().unwrap_or_else(|_| super::exec::signal_number(&sig_name(&sig).unwrap_or_default()));
    let send = |j: &super::exec::Job| {
        if !check_only {
            j.signal(num);
        }
    };
    let mut st = 0;
    for a in &argv[i..] {
        // -PID: the process group; here the process (or job) itself.
        let a = &if a.len() > 1 && a.starts_with('-') && a[1..].bytes().all(|b| b.is_ascii_digit()) { a[1..].to_string() } else { a.clone() };
        if a.starts_with('%') {
            match find_job(sh, a) {
                Some(idx) => send(&global().jobs.lock().unwrap()[idx]),
                None => {
                    sh.error(format!("kill: {a}: no such job"));
                    st = 1;
                }
            }
            continue;
        }
        let pid: u32 = match a.parse() {
            Ok(p) => p,
            Err(_) => {
                sh.error(format!("kill: `{a}': not a pid or valid job spec"));
                st = 1;
                continue;
            }
        };
        // A script that runs as a job (`bash x &`, $! is its $$): the script
        // gets it, not the job around it.
        if pid != global().pid {
            if let Some(t) = super::exec::shell_by_pid(pid).filter(|t| !Arc::ptr_eq(t, &sh.top_sig)) {
                if !check_only {
                    t.send(num);
                }
                continue;
            }
        }
        // Our own job table first.
        if let Some(idx) = find_job_of(sh, a, true) {
            let mut jobs = global().jobs.lock().unwrap();
            if jobs[idx].poll().is_some() {
                // Finished, waiting for `wait` or `jobs`.
                drop(jobs);
                sh.error(format!("kill: ({pid}) - No such process"));
                st = 1;
            } else {
                send(&jobs[idx]);
            }
            continue;
        }
        // $$ from a subshell: for the shell that owns $$ (subshells run
        // in its process): it handles it at its next command, and its
        // foreground command is stopped.
        // Also the $$ of another shell in this process: a script this one
        // runs, or that runs it.
        let own = pid == sh.top_sig.pid();
        let me = pid == sh.own_pid();
        let other = if me { None } else if own { Some(sh.top_sig.clone()) } else { super::exec::shell_by_pid(pid) };
        if let Some(t) = other {
            if pid == super::exec::global().pid && super::exec::OVER.load(std::sync::atomic::Ordering::SeqCst) {
                sh.error(format!("kill: ({pid}) - No such process"));
                st = 1;
            } else if !check_only {
                t.send(num);
            }
            continue;
        }
        // This shell itself ($$, or a subshell's $BASHPID): its trap runs;
        // otherwise it ends with 128+N, as a forked bash would. Never
        // TerminateProcess(self).
        if me {
            if check_only {
                continue;
            }
            let name = sig_name(&sig).unwrap_or_else(|| "TERM".into());
            match sh.traps.get(&name).cloned() {
                Some(t) if t.is_empty() => {}
                Some(t) => {
                    // (The trap's own status isn't kill's.)
                    let before = sh.status;
                    sh.run_trap(&t)?;
                    sh.status = before;
                }
                None if super::exec::signal_ignored(num) => {}
                None => return Err(Ctl::Exit(128 + num as i32)),
            }
            continue;
        }
        const PROCESS_TERMINATE: u32 = 1;
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        let h = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            sh.error(format!("kill: ({pid}) - No such process"));
            st = 1;
            continue;
        }
        if !check_only {
            unsafe { TerminateProcess(h, 143) };
        }
        unsafe { CloseHandle(h) };
    }
    Ok(st)
}

/// umask [-p] [-S] [MODE], as bash: an octal mask, or a symbolic mode
/// for the permissions to allow (u-w,g=rx...). Files the shell creates
/// (redirections) get 666 minus the mask.
fn b_umask(sh: &mut Shell, argv: &[String]) -> R {
    let (mut sym, mut pflag) = (false, false);
    let mut i = 1;
    while let Some(a) = argv.get(i) {
        if a == "--" {
            i += 1;
            break;
        }
        if !a.starts_with('-') || a.len() < 2 {
            break;
        }
        for c in a[1..].chars() {
            match c {
                'S' => sym = true,
                'p' => pflag = true,
                _ => {
                    sh.error(format!("umask: -{c}: invalid option"));
                    usage_line(sh, "umask", "umask [-p] [-S] [mode]");
                    return Ok(2);
                }
            }
        }
        i += 1;
    }
    let show = |m: u32| -> String {
        let bits = !m & 0o777;
        let part = |sh: u32| -> String {
            let b = (bits >> sh) & 7;
            [(4, 'r'), (2, 'w'), (1, 'x')].iter().filter(|(v, _)| b & v != 0).map(|(_, c)| *c).collect()
        };
        format!("u={},g={},o={}", part(6), part(3), part(0))
    };
    let Some(arg) = argv.get(i) else {
        let mut s = String::new();
        if pflag {
            s.push_str(if sym { "umask -S " } else { "umask " });
        }
        if sym {
            s.push_str(&show(sh.umask));
        } else {
            s.push_str(&format!("{:04o}", sh.umask));
        }
        s.push('\n');
        return Ok(out(sh, &s));
    };
    let new = if arg.starts_with(|c: char| c.is_ascii_digit()) {
        match u32::from_str_radix(arg, 8) {
            Ok(v) if v <= 0o777 => v,
            _ => {
                sh.error(format!("umask: {arg}: octal number out of range"));
                return Ok(1);
            }
        }
    } else {
        match symbolic_mode(arg, !sh.umask & 0o777) {
            Ok(bits) => !bits & 0o777,
            Err(m) => {
                sh.error(format!("umask: {m}"));
                return Ok(1);
            }
        }
    };
    sh.umask = new;
    if sym {
        let s = format!("{}\n", show(new));
        out(sh, &s);
    }
    Ok(0)
}

/// bash's parse_symbolic_mode: apply "who op perms[,...]" to permission
/// bits.
fn symbolic_mode(mode: &str, mut bits: u32) -> Result<u32, String> {
    let s: Vec<char> = mode.chars().collect();
    let mut i = 0;
    loop {
        let mut who = 0u32;
        while let Some(&c) = s.get(i).filter(|c| "agou".contains(**c)) {
            who |= match c {
                'u' => 0o700,
                'g' => 0o070,
                'o' => 0o007,
                _ => 0o777,
            };
            i += 1;
        }
        let op = s.get(i).copied().unwrap_or('\0');
        if !matches!(op, '+' | '-' | '=') {
            return Err(format!("`{op}': invalid symbolic mode operator"));
        }
        i += 1;
        let mut mask = 0u32;
        while let Some(&c) = s.get(i).filter(|c| "rwx".contains(**c)) {
            mask |= match c {
                'r' => 0o444,
                'w' => 0o222,
                _ => 0o111,
            };
            i += 1;
        }
        match s.get(i) {
            None | Some(',') => {
                if who != 0 {
                    mask &= who;
                }
                match op {
                    '+' => bits |= mask,
                    '-' => bits &= !mask,
                    _ => {
                        let w = if who == 0 { 0o777 } else { who };
                        bits = (bits & !w) | mask;
                    }
                }
                if s.get(i).is_none() {
                    return Ok(bits);
                }
                i += 1;
            }
            Some(c) => return Err(format!("`{c}': invalid symbolic mode character")),
        }
    }
}

fn b_ulimit(sh: &mut Shell, argv: &[String]) -> R {
    // (Windows limits none of these; a number for open files is kept, since
    // scripts set it and ask whether it is enough.)
    const KINDS: &[(char, &str)] = &[
        ('c', "core file size              (blocks, -c)"),
        ('d', "data seg size               (kbytes, -d)"),
        ('f', "file size                   (blocks, -f)"),
        ('m', "max memory size             (kbytes, -m)"),
        ('n', "open files                          (-n)"),
        ('s', "stack size                  (kbytes, -s)"),
        ('t', "cpu time                   (seconds, -t)"),
        ('u', "max user processes                  (-u)"),
        ('v', "virtual memory              (kbytes, -v)"),
    ];
    const USAGE: &str = "ulimit [-SHabcdefiklmnpqrstuvxPRT] [limit]";
    if let Err(st) = check_opts(sh, argv, "SHabcdefiklmnpqrstuvxPRT", USAGE) {
        return Ok(st);
    }
    let of = |sh: &Shell, k: char| sh.limits.get(&k).copied().unwrap_or(if k == 'n' { (Some(sh.nofile as u64), Some(sh.nofile as u64)) } else { (None, None) });
    let text = |n: Option<u64>| n.map_or("unlimited".to_string(), |n| n.to_string());
    let opts: Vec<char> = argv.iter().skip(1).take_while(|a| a.starts_with('-') && *a != "--").flat_map(|a| a.chars().skip(1)).collect();
    let (soft, hard) = (opts.contains(&'S'), opts.contains(&'H'));
    let value = |sh: &Shell, k: char| text(if hard && !soft { of(sh, k).1 } else { of(sh, k).0 });
    if opts.contains(&'a') {
        let all: String = KINDS.iter().map(|(k, text)| format!("{text} {}\n", value(sh, *k))).collect();
        return Ok(out(sh, &all));
    }
    let kind = opts.iter().copied().rfind(|c| !matches!(c, 'S' | 'H')).unwrap_or('f');
    let end = argv.iter().position(|a| a == "--");
    let Some(v) = end.map_or_else(|| argv.iter().skip(1).find(|a| !a.starts_with('-')), |i| argv.get(i + 1)) else {
        let v = value(sh, kind);
        return Ok(out(sh, &format!("{v}\n")));
    };
    let was = of(sh, kind);
    let new = match v.as_str() {
        // (As far as it goes, for the soft one.)
        "unlimited" if soft && !hard => was.1,
        "unlimited" => None,
        "soft" => was.0,
        "hard" => was.1,
        v => match v.parse::<u64>() {
            Ok(n) => Some(n),
            Err(_) => {
                sh.error(format!("ulimit: {v}: invalid number"));
                return Ok(1);
            }
        },
    };
    // (Nobody may go beyond the hard limit, which only goes down. An open-files limit
    // above ours is what scripts ask for: they get it.)
    let above = |a: Option<u64>, b: Option<u64>| a.unwrap_or(u64::MAX) > b.unwrap_or(u64::MAX);
    let (set_soft, set_hard) = (soft || !hard, hard || !soft);
    if kind != 'n' && above(new, was.1) {
        let what = KINDS.iter().find(|(k, _)| *k == kind).map_or("limit", |(_, t)| t.split("  ").next().unwrap_or("limit").split(" (").next().unwrap_or("limit").trim());
        sh.error(format!("ulimit: {what}: cannot modify limit: {}", if set_hard { "Operation not permitted" } else { "Invalid argument" }));
        return Ok(1);
    }
    if kind == 'n' {
        sh.nofile = new.unwrap_or(u32::MAX as u64).min(u32::MAX as u64) as u32;
        sh.limits.remove(&'n');
        return Ok(0);
    }
    let h = if set_hard { new } else { was.1 };
    let s = if set_soft { new } else if above(was.0, h) { h } else { was.0 };
    sh.limits.insert(kind, (s, h));
    Ok(0)
}

const HISTORY_USAGE: &str = "history: usage: history [-c] [-d offset] [n] or history -anrw [filename] or history -ps arg [arg...]";

fn b_history(sh: &mut Shell, argv: &[String]) -> R {
    // (After `HISTSIZE=5` no more than those are left.)
    drop(sh.sized());
    let (mut clear, mut push, mut print) = (false, false, false);
    let (mut delete, mut files): (Option<String>, Vec<char>) = (None, Vec::new());
    let mut i = 1;
    while let Some(a) = argv.get(i).filter(|a| a.len() > 1 && a.starts_with('-')) {
        i += 1;
        if a == "--" {
            break;
        }
        let mut letters = a[1..].chars();
        while let Some(c) = letters.next() {
            match c {
                'c' => clear = true,
                's' => push = true,
                'p' => print = true,
                'a' | 'n' | 'r' | 'w' => files.push(c),
                'd' => {
                    let rest: String = letters.by_ref().collect();
                    if rest.is_empty() {
                        let Some(v) = argv.get(i) else {
                            sh.error("history: -d: option requires an argument");
                            let _ = writeln!(sh.stderr(), "{HISTORY_USAGE}");
                            return Ok(2);
                        };
                        delete = Some(v.clone());
                        i += 1;
                    } else {
                        delete = Some(rest);
                    }
                }
                c => {
                    sh.error(format!("history: -{c}: invalid option"));
                    let _ = writeln!(sh.stderr(), "{HISTORY_USAGE}");
                    return Ok(2);
                }
            }
        }
    }
    let args = &argv[i.min(argv.len())..];
    files.dedup();
    if files.len() > 1 {
        sh.error("history: cannot use more than one of -anrw");
        return Ok(1);
    }
    if clear {
        sh.history.lock().unwrap().clear();
        if args.is_empty() && !push && !print && delete.is_none() && files.is_empty() {
            return Ok(0);
        }
    }
    // The line with `history -s` or `-p` isn't part of what it is about.
    let without_own = |sh: &Shell| {
        let mut h = sh.history.lock().unwrap();
        if std::mem::take(&mut h.own) {
            h.pop();
        }
    };
    if push {
        if !args.is_empty() {
            without_own(sh);
            sh.note(&args.join(" "));
        }
        return Ok(0);
    }
    if print {
        if args.is_empty() {
            return Ok(0);
        }
        without_own(sh);
        let list = sh.history.lock().unwrap().to_vec();
        let (mut s, mut st, mut subst) = (String::new(), 0, None);
        for a in args {
            match super::histexp::expand(a, (sh.opts.extglob, sh.opts.posix), &[], &list, &mut subst) {
                Ok(super::histexp::Expanded::Unchanged) => s.push_str(a),
                Ok(super::histexp::Expanded::Line { text, .. }) => s.push_str(&text),
                Err(_) => {
                    out(sh, &std::mem::take(&mut s));
                    sh.error(format!("history: {a}: history expansion failed"));
                    st = 1;
                    continue;
                }
            }
            s.push('\n');
        }
        out(sh, &s);
        return Ok(st);
    }
    if let Some(d) = delete {
        let mut h = sh.history.lock().unwrap();
        let place = |v: &str| parse_int_literal(v).map(|n| if n < 0 { h.len() as i64 + n } else { h.at(n) }).filter(|n| (0..h.len() as i64).contains(n));
        let (a, b) = match d.char_indices().skip(1).find(|(_, c)| *c == '-') {
            Some((k, _)) => (&d[..k], &d[k + 1..]),
            None => (&d[..], &d[..]),
        };
        let (from, to) = (place(a), place(b));
        let (Some(from), Some(to)) = (from, to.filter(|t| from.is_none_or(|f| f <= *t))) else {
            drop(h);
            let numbers = parse_int_literal(a).is_some() && parse_int_literal(b).is_some();
            sh.error(format!("history: {}: history position out of range", if !numbers { &d } else if from.is_none() { a } else { b }));
            return Ok(1);
        };
        let (a, b) = (from, to);
        h.remove(a as usize..b as usize + 1);
        return Ok(0);
    }
    if let Some(&op) = files.first() {
        let Some(file) = args.first().cloned().or_else(|| sh.get("HISTFILE")).filter(|f| !f.is_empty()) else { return Ok(1) };
        let r = match op {
            'r' => sh.read_history(&file, 0),
            'n' => {
                let known = sh.history.lock().unwrap().of_file;
                sh.read_history(&file, known)
            }
            op => sh.write_history(&file, op == 'a'),
        };
        return match r {
            Ok(()) => Ok(0),
            Err(e) => {
                sh.error(format!("history: {file}: {}", qcore::strerror(&e)));
                Ok(1)
            }
        };
    }
    let count = match args.first() {
        None => usize::MAX,
        Some(a) => match parse_int_literal(a) {
            Some(n) => n.unsigned_abs() as usize,
            None => {
                sh.error(format!("history: {a}: numeric argument required"));
                return Ok(1);
            }
        },
    };
    if args.len() > 1 {
        sh.error("history: too many arguments");
        return Err(Ctl::CmdFail(1));
    }
    let format = sh.get("HISTTIMEFORMAT").filter(|f| !f.is_empty());
    let env = if format.is_some() { sh.env_pairs().to_vec() } else { Vec::new() };
    let zone = qutils::time::zone_from_env(&env);
    let h = sh.history.lock().unwrap();
    let mut s = String::new();
    for i in h.len().saturating_sub(count)..h.len() {
        let time = match (&format, h.time(i)) {
            (None, _) => String::new(),
            (Some(_), 0) => "??".into(),
            (Some(f), t) => qutils::time::strftime(f, &qutils::time::to_tm(t as i64, 0, &zone)),
        };
        s.push_str(&format!("{:5}  {time}{}\n", h.number(i), h[i]));
    }
    drop(h);
    Ok(out(sh, &s))
}

fn parse_int_literal(s: &str) -> Option<i64> {
    let s = s.trim();
    let (neg, digits) = s.strip_prefix('-').map_or((false, s.strip_prefix('+').unwrap_or(s)), |d| (true, d));
    let n = digits.bytes().all(|c| c.is_ascii_digit()).then(|| digits.parse::<i64>().ok())??;
    Some(if neg { -n } else { n })
}

const FC_USAGE: &str = "fc: usage: fc [-e ename] [-lnr] [first] [last] or fc -s [pat=rep] [command]";

/// `fc [-e ename] [-lnr] [first] [last]`, `fc -s [pat=rep] [command]`
fn b_fc(sh: &mut Shell, argv: &[String]) -> R {
    let (mut list, mut nonum, mut rev, mut subst) = (false, false, false, false);
    let mut editor: Option<String> = None;
    let mut i = 1;
    while let Some(a) = argv.get(i).filter(|a| a.len() > 1 && a.starts_with('-') && !a.as_bytes()[1].is_ascii_digit()).cloned() {
        i += 1;
        if a == "--" {
            break;
        }
        let mut letters = a[1..].chars();
        while let Some(c) = letters.next() {
            match c {
                'l' => list = true,
                'n' => nonum = true,
                'r' => rev = true,
                's' => subst = true,
                'e' => {
                    let rest: String = letters.by_ref().collect();
                    if rest.is_empty() {
                        let Some(v) = argv.get(i) else {
                            sh.error("fc: -e: option requires an argument");
                            let _ = writeln!(sh.stderr(), "{FC_USAGE}");
                            return Ok(2);
                        };
                        editor = Some(v.clone());
                        i += 1;
                    } else {
                        editor = Some(rest);
                    }
                }
                _ => {
                    sh.error(format!("fc: -{c}: invalid option"));
                    let _ = writeln!(sh.stderr(), "{FC_USAGE}");
                    return Ok(2);
                }
            }
        }
    }
    let rest = &argv[i.min(argv.len())..];
    // The `fc` line itself is the newest entry, if it was noted: this is about those before.
    let (hist, own, gone) = {
        let h = sh.history.lock().unwrap();
        (h.to_vec(), h.own, h.number(0) as i64 - 1)
    };
    let count = (hist.len() - own as usize) as i64;
    // The entry that a word means, or the message if there is none.
    let (none, outside) = ("fc: no command found", "fc: history specification out of range");
    let event = |spec: Option<&String>, oldest: bool| -> Result<usize, &str> {
        let newest = count - 1;
        let Some(s) = spec else { return (newest >= 0).then_some(newest as usize).ok_or(none) };
        if let Some(n) = s.strip_prefix('-').unwrap_or(s).starts_with(|c: char| c.is_ascii_digit()).then(|| parse_int_literal(s)) {
            let n = n.ok_or(none)?;
            // In a list, a number that isn't there is the oldest or the newest.
            if list && n > 0 && !(0..newest).contains(&(n - gone - 1)) && count > 0 {
                return Ok(if oldest { 0 } else { newest as usize });
            }
            return match n {
                0 if s.starts_with('-') => (list && own).then_some(hist.len() - 1),
                0 => (newest >= 0).then_some(newest as usize),
                n if n < 0 => Some((count + n).max(0) as usize).filter(|_| count > 0),
                n => (n - gone <= count + 1 && count > 0).then(|| (n - gone - 1).clamp(0, newest) as usize),
            }
            .ok_or(outside);
        }
        hist[..count as usize].iter().rposition(|l| l.starts_with(s.as_str())).ok_or(none)
    };
    if subst || editor.as_deref() == Some("-") {
        let pats = rest.iter().take_while(|r| r.contains('=')).count();
        let Ok(idx) = event(rest.get(pats), false) else {
            sh.error("fc: no command found");
            return Ok(1);
        };
        let mut cmd = hist[idx].clone();
        for (a, b) in rest[..pats].iter().filter_map(|r| r.split_once('=')).filter(|(a, _)| !a.is_empty()) {
            cmd = cmd.replace(a, b);
        }
        let _ = writeln!(sh.stderr(), "{cmd}");
        replace_fc_entry(sh, &cmd);
        return sh.eval_string(&cmd);
    }
    if hist.is_empty() {
        return Ok(0);
    }
    let newest = (count - 1).max(0) as usize;
    let (first, last) = match rest {
        [] if list => ((newest + 1).saturating_sub(16), newest),
        [] => (newest, newest),
        [a, more @ ..] => {
            let first = event(Some(a), true);
            let last = match more.first() {
                Some(b) => event(Some(b), false),
                None if list => first.map(|f| newest.max(f)),
                None => first,
            };
            match first.and_then(|f| Ok((f, last?))) {
                Ok(range) => range,
                Err(e) => {
                    sh.error(e);
                    return Ok(1);
                }
            }
        }
    };
    let mut idxs: Vec<usize> = (first.min(last)..=first.max(last)).collect();
    if rev || first > last {
        idxs.reverse();
    }
    if list {
        let s: String = idxs.iter().map(|&k| if nonum { format!("\t {}\n", hist[k]) } else { format!("{}\t {}\n", k as i64 + gone + 1, hist[k]) }).collect();
        return Ok(out(sh, &s));
    }
    // Edit the commands, then run what the editor saved.
    let ed = editor.or_else(|| sh.get("FCEDIT")).or_else(|| sh.get("EDITOR")).or_else(|| sh.get("VISUAL")).unwrap_or_else(|| "notepad".into());
    let body: String = idxs.iter().map(|&k| format!("{}\n", hist[k])).collect();
    let tmp = match qcore::temp_file("qpsh-fc-", ".sh").and_then(|(p, mut f)| f.write_all(body.as_bytes()).map(|_| p)) {
        Ok(p) => p,
        Err(e) => {
            sh.error(format!("fc: {}: {}", qcore::display_path(&qcore::temp_dir()), qcore::strerror(&e)));
            return Ok(1);
        }
    };
    let tmp_s = qcore::display_path(&tmp);
    let st = sh.eval_string(&format!("{ed} {}", shell_quote(&tmp_s)))?;
    let cmds = std::fs::read_to_string(&tmp).unwrap_or_default();
    let _ = std::fs::remove_file(&tmp);
    if st != 0 || cmds.trim().is_empty() {
        replace_fc_entry(sh, "");
        return Ok(st);
    }
    let _ = write!(sh.stderr(), "{cmds}");
    replace_fc_entry(sh, cmds.trim_end());
    sh.eval_string(&cmds)
}

/// The commands that `fc` runs are in the history in place of its own line.
fn replace_fc_entry(sh: &mut Shell, cmd: &str) {
    {
        let mut h = sh.history.lock().unwrap();
        // (When nothing is noted, bash takes the last entry for that line all the same.)
        if std::mem::take(&mut h.own) || !sh.opts.history {
            h.pop();
        }
    }
    if !cmd.is_empty() && sh.note(cmd) && sh.opts.history {
        sh.history.lock().unwrap().own = true;
    }
}

fn b_help(sh: &mut Shell, argv: &[String]) -> R {
    let topics: Vec<&String> = argv[1..].iter().filter(|a| !a.starts_with('-')).collect();
    if !topics.is_empty() {
        let mut st = 1;
        for t in topics {
            let known = BUILTIN_NAMES.iter().any(|b| b.starts_with(t.as_str())) || KEYWORDS.contains(&t.as_str());
            if known {
                out(sh, &format!("{t}: a builtin of the shell, as in bash. Its options: `man bash`, or the usage message of `{t} --help`.\n"));
                st = 0;
            } else if crate::applets::find(t).is_some() {
                out(sh, &format!("{t}: a built-in tool. See `{t} --help`.\n"));
                st = 0;
            } else {
                sh.error(format!("help: no help topics match `{t}'.  Try `help' or `{t} --help'."));
            }
        }
        return Ok(st);
    }
    let mut s = format!("qpsh {} — native POSIX shell for Windows\n\nBuiltins:\n", env!("CARGO_PKG_VERSION"));
    let mut line = String::new();
    for b in BUILTIN_NAMES {
        if line.len() + b.len() > 76 {
            s.push_str(&format!("  {line}\n"));
            line.clear();
        }
        line.push_str(b);
        line.push(' ');
    }
    s.push_str(&format!("  {line}\n\nApplets (in-process): {}\n", crate::applets::names().join(" ")));
    s.push_str("\nWindows extras: vsenv [x64|x86|arm64] (MSVC env), oneapi (Intel oneAPI env), batenv FILE.bat, cygpath\n");
    Ok(out(sh, &s))
}

fn b_caller(sh: &mut Shell, argv: &[String]) -> R {
    // caller [N]: "LINE SUB FILE" of frame N; without N, "LINE FILE".
    let (names, srcs, lines) = (sh.stack_names(), sh.stack_sources(), sh.stack_lines());
    let n = match argv.get(1) {
        Some(a) => match a.parse::<usize>() {
            Ok(n) => Some(n),
            Err(_) => {
                sh.error(format!("caller: {a}: invalid number"));
                usage_line(sh, "caller", "caller [expr]");
                return Ok(2);
            }
        },
        None => None,
    };
    let i = n.unwrap_or(0);
    if i + 1 >= srcs.len() {
        return Ok(1);
    }
    let line = match n {
        Some(_) => format!("{} {} {}\n", lines[i], names.get(i + 1).map(String::as_str).unwrap_or("main"), srcs[i + 1]),
        None => format!("{} {}\n", lines[i], srcs[i + 1]),
    };
    Ok(out(sh, &line))
}

// ------------------------------------------------------------ sub-shells

/// `sh`/`bash` run in-process: a fresh interpreter, like a new process.
fn b_sh(sh: &mut Shell, argv: &[String]) -> R {
    let mut child = sh.new_child();
    // Another name than these is one that `exec -a` gave to bash.
    child.is_bash = !matches!(argv[0].as_str(), "sh" | "qpsh" | "dash" | "ash");
    child.set_posix(super::exec::posix_name(&argv[0]));
    if child.is_bash {
        child.set_shell_vars();
    }
    Ok(super::exec::run_child_shell(sh, &mut child, |c| crate::run_shell_args(c, argv, false)))
}

fn b_make(sh: &mut Shell, argv: &[String]) -> R {
    Ok(crate::host::run_make(sh, argv))
}

fn b_vsenv(sh: &mut Shell, argv: &[String]) -> R {
    Ok(crate::envimport::vsenv(sh, &argv[1..]))
}

fn b_oneapi(sh: &mut Shell, argv: &[String]) -> R {
    Ok(crate::envimport::oneapi(sh, &argv[1..]))
}

fn b_batenv(sh: &mut Shell, argv: &[String]) -> R {
    if argv.len() < 2 {
        sh.error("batenv: usage: batenv FILE.bat [args...]");
        return Ok(2);
    }
    Ok(crate::envimport::batenv(sh, &argv[1], &argv[2..]))
}

fn b_cygpath(sh: &mut Shell, argv: &[String]) -> R {
    let mut mode = 'u';
    let mut abs = false;
    let mut list = false;
    let mut files = Vec::new();
    for a in &argv[1..] {
        if a.starts_with('-') && a.len() > 1 && files.is_empty() {
            for c in a[1..].chars() {
                match c {
                    'u' | 'w' | 'm' | 'd' => mode = if c == 'd' { 'w' } else { c },
                    'a' => abs = true,
                    'p' => list = true,
                    'l' | 'i' | 'f' | 'c' => {}
                    _ => {}
                }
            }
        } else {
            files.push(a.clone());
        }
    }
    let conv = |sh: &Shell, p: &str| -> String {
        let resolved = if abs || qcore::is_absolute(p) {
            qcore::normalize(&qcore::display_path(&qcore::resolve(&sh.cwd, p)))
        } else {
            qcore::to_slash(p)
        };
        match mode {
            'w' => resolved.replace('/', "\\"),
            'm' => resolved,
            _ => {
                let b = resolved.as_bytes();
                if b.len() >= 2 && b[1] == b':' {
                    format!("/{}{}", (b[0] as char).to_ascii_lowercase(), &resolved[2..])
                } else {
                    resolved
                }
            }
        }
    };
    let mut s = String::new();
    for f in &files {
        if list {
            let sep = if mode == 'u' { ":" } else { ";" };
            let parts: Vec<String> = lookup::split_path_list(f).iter().map(|p| conv(sh, p)).collect();
            s.push_str(&parts.join(sep));
        } else {
            s.push_str(&conv(sh, f));
        }
        s.push('\n');
    }
    Ok(out(sh, &s))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(s: &str) -> Vec<(char, bool)> {
        s.chars().map(|c| (c, false)).collect()
    }

    #[test]
    fn read_split() {
        assert_eq!(split_read(&plain("  a b  c  "), " \t\n", 2), vec!["a", "b  c"]);
        assert_eq!(split_read(&plain("a:b::c"), ":", 10), vec!["a", "b", "", "c"]);
        assert_eq!(split_read(&plain("a b"), " \t\n", 3), vec!["a", "b"]);
        assert_eq!(split_read(&plain("  x  "), " \t\n", 1), vec!["x"]);
    }
}
