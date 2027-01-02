//! `test` and `[` with POSIX argument-count rules and the usual extensions.

use std::path::Path;

use crate::common::Ctx;
use crate::meta;

pub const APPLETS: &[(&str, crate::common::Applet)] = &[("test", test), ("[", bracket)];

/// `test EXPR`
pub fn test(args: &[String], ctx: &mut Ctx) -> i32 {
    run(args, ctx, false)
}

/// `[ EXPR ]`
pub fn bracket(args: &[String], ctx: &mut Ctx) -> i32 {
    run(args, ctx, true)
}

fn run(args: &[String], ctx: &mut Ctx, bracket: bool) -> i32 {
    let prog = args.first().map(|s| s.as_str()).unwrap_or("test");
    let mut a: Vec<&str> = args.iter().skip(1).map(|s| s.as_str()).collect();
    if bracket {
        if a.len() == 1 && (a[0] == "--help" || a[0] == "--version") {
            if a[0] == "--help" {
                let _ = ctx.stdout.write_all(b"Usage: [ EXPRESSION ]\n  or:  [ ]\nEvaluate EXPRESSION; exit 0 if true, 1 if false, 2 on error.\n");
            } else {
                let _ = writeln!(ctx.stdout, "[ (qpsh coreutils) {}", crate::common::VERSION);
            }
            return 0;
        }
        if a.last() != Some(&"]") {
            return fault(ctx, prog, &Fault::Bracket);
        }
        a.pop();
    }
    let mut t = Tester { a: &a, pos: 0, ctx };
    match t.eval_top() {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) => {
            let ctx = t.ctx;
            fault(ctx, prog, &e)
        }
    }
}

#[derive(Debug)]
enum Fault {
    Integer(String),
    Unary(String),
    Binary(String),
    Extra(String),
    Argument,
    Paren(Option<String>),
    Bracket,
    Regex(String),
}

/// Say what is wrong: as the built-in command of bash (with the line of the
/// script), or as coreutils.
fn fault(ctx: &mut Ctx, prog: &str, f: &Fault) -> i32 {
    let _ = match ctx.host.builtin_of() {
        Some(at) => {
            let text = match f {
                Fault::Integer(s) => format!("{s}: integer expression expected"),
                Fault::Unary(s) => format!("{s}: unary operator expected"),
                Fault::Binary(s) => format!("{s}: binary operator expected"),
                Fault::Extra(s) if s.starts_with('-') => format!("syntax error: `{s}' unexpected"),
                Fault::Extra(_) => "too many arguments".into(),
                Fault::Argument => "argument expected".into(),
                Fault::Paren(None) => "`)' expected".into(),
                Fault::Paren(Some(s)) => format!("`)' expected, found {s}"),
                Fault::Bracket => "missing `]'".into(),
                Fault::Regex(_) => f.gnu(),
            };
            writeln!(ctx.stderr, "{at}: {prog}: {text}")
        }
        None => writeln!(ctx.stderr, "{prog}: {}", f.gnu()),
    };
    2
}

impl Fault {
    fn gnu(&self) -> String {
        match self {
            Fault::Integer(s) => format!("invalid integer '{s}'"),
            Fault::Unary(s) => format!("'{s}': unary operator expected"),
            Fault::Binary(s) => format!("'{s}': binary operator expected"),
            Fault::Extra(s) => format!("extra argument '{s}'"),
            Fault::Argument => "argument expected".into(),
            Fault::Paren(None) => "')' expected".into(),
            Fault::Paren(Some(s)) => format!("')' expected, found {}", format_args!("'{s}'")),
            Fault::Bracket => "missing ']'".into(),
            Fault::Regex(s) => format!("invalid regular expression '{s}'"),
        }
    }
}

struct Tester<'a, 'c, 'd> {
    a: &'a [&'a str],
    pos: usize,
    ctx: &'c mut Ctx<'d>,
}

fn is_unary(op: &str) -> bool {
    matches!(
        op,
        "-b" | "-c" | "-d" | "-e" | "-f" | "-g" | "-G" | "-h" | "-k" | "-L" | "-N" | "-O" | "-p" | "-r" | "-s" | "-S" | "-t"
            | "-u" | "-w" | "-x" | "-z" | "-n" | "-a" | "-o" | "-v"
    )
}

fn is_binary(op: &str) -> bool {
    matches!(
        op,
        "=" | "==" | "!=" | "<" | ">" | "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" | "-nt" | "-ot" | "-ef" | "=~"
    )
}

fn parse_int(s: &str) -> Result<i128, Fault> {
    let t = s.trim_matches(|c: char| c == ' ' || c == '\t' || c == '\n');
    let u = t.strip_prefix('+').unwrap_or(t);
    if u.is_empty() || u.starts_with(['+', '-']) && u.len() == 1 {
        return Err(Fault::Integer(s.to_string()));
    }
    u.parse::<i128>().map_err(|_| Fault::Integer(s.to_string()))
}

impl<'a> Tester<'a, '_, '_> {
    fn eval_top(&mut self) -> Result<bool, Fault> {
        let n = self.a.len();
        let a = self.a;
        match n {
            0 => Ok(false),
            1 => Ok(!a[0].is_empty()),
            2 => self.two(0),
            3 => self.three(0),
            4 => {
                if a[0] == "!" {
                    return self.three(1).map(|v| !v);
                }
                if a[0] == "(" && a[3] == ")" {
                    return self.two(1);
                }
                self.general()
            }
            _ => self.general(),
        }
    }

    fn two(&mut self, i: usize) -> Result<bool, Fault> {
        let a = self.a;
        if a[i] == "!" {
            return Ok(a[i + 1].is_empty());
        }
        if is_unary(a[i]) {
            return self.unary(a[i], a[i + 1]);
        }
        Err(Fault::Unary(a[i].to_string()))
    }

    fn three(&mut self, i: usize) -> Result<bool, Fault> {
        let a = self.a;
        if is_binary(a[i + 1]) {
            return self.binary(a[i], a[i + 1], a[i + 2]);
        }
        if a[i + 1] == "-a" {
            return Ok(!a[i].is_empty() && !a[i + 2].is_empty());
        }
        if a[i + 1] == "-o" {
            return Ok(!a[i].is_empty() || !a[i + 2].is_empty());
        }
        if a[i] == "!" {
            return self.two(i + 1).map(|v| !v);
        }
        if a[i] == "(" && a[i + 2] == ")" {
            return Ok(!a[i + 1].is_empty());
        }
        Err(Fault::Binary(a[i + 1].to_string()))
    }

    fn general(&mut self) -> Result<bool, Fault> {
        self.pos = 0;
        let v = self.or()?;
        if self.pos < self.a.len() {
            return Err(Fault::Extra(self.a[self.pos].to_string()));
        }
        Ok(v)
    }

    fn peek(&self) -> Option<&'a str> {
        self.a.get(self.pos).copied()
    }

    fn or(&mut self) -> Result<bool, Fault> {
        let mut v = self.and()?;
        while self.peek() == Some("-o") {
            self.pos += 1;
            let r = self.and()?;
            v = v || r;
        }
        Ok(v)
    }

    fn and(&mut self) -> Result<bool, Fault> {
        let mut v = self.not()?;
        while self.peek() == Some("-a") {
            self.pos += 1;
            let r = self.not()?;
            v = v && r;
        }
        Ok(v)
    }

    fn not(&mut self) -> Result<bool, Fault> {
        if self.peek() == Some("!") {
            self.pos += 1;
            return self.not().map(|v| !v);
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<bool, Fault> {
        let a = self.a;
        let Some(t) = self.peek() else { return Err(Fault::Argument) };
        // Binary expression takes precedence when an operator follows.
        // (But `( = )` as part of more is the text `=` in parentheses.)
        if self.pos + 2 < a.len() && is_binary(a[self.pos + 1]) && !(t == "(" && a[self.pos + 2] == ")") {
            let (l, op, r) = (a[self.pos], a[self.pos + 1], a[self.pos + 2]);
            self.pos += 3;
            return self.binary(l, op, r);
        }
        if t == "(" {
            self.pos += 1;
            let v = self.or()?;
            if self.peek() != Some(")") {
                return Err(Fault::Paren(self.peek().map(str::to_string)));
            }
            self.pos += 1;
            return Ok(v);
        }
        if is_unary(t) && self.pos + 1 < a.len() {
            let arg = a[self.pos + 1];
            self.pos += 2;
            return self.unary(t, arg);
        }
        self.pos += 1;
        Ok(!t.is_empty())
    }

    fn unary(&mut self, op: &str, arg: &str) -> Result<bool, Fault> {
        match op {
            "-z" => return Ok(arg.is_empty()),
            "-n" => return Ok(!arg.is_empty()),
            "-t" => {
                let Ok(fd) = parse_int(arg) else { return Ok(false) };
                return Ok(match fd {
                    0 => self.ctx.stdin_tty,
                    1 => self.ctx.stdout_tty,
                    n => usize::try_from(n).is_ok_and(|n| self.ctx.host.is_tty(n)),
                });
            }
            "-v" => return Ok(self.ctx.var(arg).is_some()),
            "-o" => return Ok(false),
            _ => {}
        }
        if arg.is_empty() {
            return Ok(false);
        }
        if let Some(d) = qcore::special_dev(arg) {
            let fd = match d {
                qcore::Dev::Stdin => Some(0),
                qcore::Dev::Stdout => Some(1),
                qcore::Dev::Stderr => Some(2),
                qcore::Dev::Fd(n) => Some(n as usize),
                _ => None,
            };
            // Does somebody pipe something into this script?
            if matches!(op, "-p" | "-c") && fd.is_some_and(|n| self.ctx.host.is_pipe(n)) {
                return Ok(op == "-p");
            }
            return Ok(match op {
                "-e" | "-a" | "-c" | "-r" | "-w" => true,
                "-x" | "-f" | "-d" | "-h" | "-L" | "-s" | "-b" | "-p" | "-S" => false,
                _ => d == qcore::Dev::Tty && op == "-t",
            });
        }
        // `<(...)`: a named pipe of ours. (Looking at it would connect to it.)
        if arg.replace('\\', "/").starts_with("//./pipe/qpsh-") {
            return Ok(matches!(op, "-e" | "-a" | "-p" | "-r" | "-w"));
        }
        let mut p = self.ctx.path(arg);
        if op == "-h" || op == "-L" {
            return Ok(std::fs::symlink_metadata(&p).map(|m| m.file_type().is_symlink()).unwrap_or(false));
        }
        // Common tests in one by-name query (attributes, size, stored mode)
        // instead of opening the file; configure scripts run thousands.
        if matches!(op, "-e" | "-a" | "-f" | "-d" | "-s" | "-x" | "-w") {
            use qcore::lxmeta::{stat, StatError};
            let mut st = stat(&p);
            // As on Cygwin/MSYS: `foo` also means `foo.exe`.
            if matches!(st, Err(StatError::NotFound)) && p.extension().is_none() && op != "-d" && op != "-w" {
                let mut q = p.clone().into_os_string();
                q.push(".exe");
                let q = std::path::PathBuf::from(q);
                if let Ok(s2) = stat(&q) {
                    if s2.attrs & 0x10 == 0 {
                        p = q;
                        st = Ok(s2);
                    }
                }
            }
            match st {
                Ok(s) => {
                    let dir = s.attrs & 0x10 != 0;
                    return Ok(match op {
                        "-e" | "-a" => true,
                        "-f" => !dir && s.attrs & 0x40 == 0,
                        "-d" => dir,
                        "-s" => dir || s.size > 0,
                        "-w" => dir || s.attrs & 0x1 == 0,
                        _ => match s.mode {
                            Some(m) => m & 0o111 != 0,
                            None => dir || meta::is_exec_ext(&p.to_string_lossy()) || (s.size >= 2 && meta::has_shebang(&p)),
                        },
                    });
                }
                Err(StatError::NotFound) | Err(StatError::Other) => return Ok(false),
                Err(StatError::Unsupported) => {}
            }
        }
        // As on Cygwin/MSYS: `foo` also means `foo.exe` (`test -x "$dir/link"`).
        if !p.exists() && p.extension().is_none() && matches!(op, "-e" | "-a" | "-f" | "-x" | "-s" | "-r") {
            let mut q = p.clone().into_os_string();
            q.push(".exe");
            if std::path::Path::new(&q).is_file() {
                p = q.into();
            }
        }
        let Ok(md) = std::fs::metadata(&p) else { return Ok(false) };
        Ok(match op {
            "-e" | "-a" => true,
            "-f" => md.is_file(),
            "-d" => md.is_dir(),
            "-s" => md.len() > 0 && md.is_file() || md.is_dir(),
            "-r" => meta::is_readable(&p, &md),
            "-w" => meta::is_writable(&md),
            "-x" => meta::is_executable(&p, &md),
            "-O" | "-G" => true,
            "-N" => meta::mtime(&md) > meta::atime(&md),
            "-u" | "-g" | "-k" => qcore::lxmeta::get_mode(&p).is_some_and(|m| m & match op { "-u" => 0o4000, "-g" => 0o2000, _ => 0o1000 } != 0),
            "-b" | "-c" | "-p" | "-S" => false,
            _ => return Err(Fault::Unary(op.to_string())),
        })
    }

    fn binary(&mut self, l: &str, op: &str, r: &str) -> Result<bool, Fault> {
        Ok(match op {
            "=" | "==" => l == r,
            "!=" => l != r,
            "<" => l.as_bytes() < r.as_bytes(),
            ">" => l.as_bytes() > r.as_bytes(),
            "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
                let (x, y) = (parse_int(l)?, parse_int(r)?);
                match op {
                    "-eq" => x == y,
                    "-ne" => x != y,
                    "-lt" => x < y,
                    "-le" => x <= y,
                    "-gt" => x > y,
                    _ => x >= y,
                }
            }
            "-nt" | "-ot" => {
                let time = |f: &str| if f.is_empty() { None } else { mtime_of(&self.ctx.path(f)) };
                let (ml, mr) = (time(l), time(r));
                match (ml, mr) {
                    (Some(a), Some(b)) => {
                        if op == "-nt" {
                            a > b
                        } else {
                            a < b
                        }
                    }
                    (Some(_), None) => op == "-nt",
                    (None, Some(_)) => op == "-ot",
                    _ => false,
                }
            }
            "-ef" => !l.is_empty() && !r.is_empty() && meta::same_file(&self.ctx.path(l), &self.ctx.path(r)),
            "=~" => match qregex::Regex::new(r, qregex::Syntax::Extended) {
                Ok(re) => re.is_match(l.as_bytes()),
                Err(_) => return Err(Fault::Regex(r.to_string())),
            },
            _ => return Err(Fault::Binary(op.to_string())),
        })
    }
}

fn mtime_of(p: &Path) -> Option<(i64, u32)> {
    std::fs::metadata(p).ok().map(|m| meta::mtime(&m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{TempDir, run, run_in};

    fn t(a: &[&str]) -> i32 {
        let mut v = vec!["test"];
        v.extend_from_slice(a);
        run(test, &v, b"").0
    }

    #[test]
    fn arg_counts() {
        assert_eq!(t(&[]), 1);
        assert_eq!(t(&[""]), 1);
        assert_eq!(t(&["x"]), 0);
        assert_eq!(t(&["-n"]), 0); // one arg: non-empty string
        assert_eq!(t(&["!"]), 0);
        assert_eq!(t(&["!", ""]), 0);
        assert_eq!(t(&["!", "x"]), 1);
        assert_eq!(t(&["-z", ""]), 0);
        assert_eq!(t(&["-n", ""]), 1);
        assert_eq!(t(&["a", "=", "a"]), 0);
        assert_eq!(t(&["a", "!=", "a"]), 1);
        assert_eq!(t(&["!", "-z", "x"]), 0);
        assert_eq!(t(&["(", "x", ")"]), 0);
        assert_eq!(t(&["=", "=", "="]), 0); // binary rule first
        assert_eq!(t(&["!", "a", "=", "b"]), 0);
        assert_eq!(t(&["(", "-n", "x", ")"]), 0);
        assert_eq!(t(&["-a", "-a", "-a"]), 0);
        assert_eq!(t(&["x", "-a", ""]), 1);
        assert_eq!(t(&["x", "-o", ""]), 0);
    }

    #[test]
    fn precedence_and_ints() {
        assert_eq!(t(&["a", "=", "b", "-o", "c", "=", "c"]), 0);
        assert_eq!(t(&["a", "=", "a", "-a", "c", "=", "d", "-o", "x"]), 0);
        assert_eq!(t(&["!", "(", "a", "=", "a", ")", "-o", "", "=", "x"]), 1);
        assert_eq!(t(&["(", "1", "-lt", "2", ")", "-a", "(", "3", "-ge", "3", ")"]), 0);
        assert_eq!(t(&["10", "-gt", "9"]), 0);
        assert_eq!(t(&[" 7 ", "-eq", "+7"]), 0);
        assert_eq!(t(&["-5", "-lt", "-4"]), 0);
        assert_eq!(t(&["abc", "<", "abd"]), 0);
        assert_eq!(t(&["b", ">", "a"]), 0);
        let (c, _, e) = run(test, &["test", "x", "-eq", "1"], b"");
        assert_eq!(c, 2);
        assert!(e.contains("invalid integer"), "{e}");
        assert_eq!(run(test, &["test", "a", "b"], b"").0, 2);
        assert_eq!(run(test, &["test", "a", "b", "c"], b"").0, 2);
        let (c, _, e) = run(bracket, &["[", "x"], b"");
        assert_eq!(c, 2);
        assert!(e.contains("missing ']'"));
        assert_eq!(run(bracket, &["[", "x", "]"], b"").0, 0);
        assert_eq!(run(bracket, &["[", "]"], b"").0, 1);
    }

    #[test]
    fn files() {
        let d = TempDir::new("test");
        d.write("f", b"data");
        d.write("e", b"");
        d.write("s.sh", b"#!/bin/sh\n");
        d.write("p.exe", b"MZ");
        std::fs::create_dir(d.join("dir")).unwrap();
        let ro = d.write("ro", b"x");
        meta::set_readonly(&ro, true).unwrap();
        let ft = |a: &[&str]| {
            let mut v = vec!["test"];
            v.extend_from_slice(a);
            run_in(test, &v, b"", d.path()).code
        };
        assert_eq!(ft(&["-e", "f"]), 0);
        assert_eq!(ft(&["-e", "nope"]), 1);
        assert_eq!(ft(&["-f", "f"]), 0);
        assert_eq!(ft(&["-f", "dir"]), 1);
        assert_eq!(ft(&["-d", "dir"]), 0);
        assert_eq!(ft(&["-s", "f"]), 0);
        assert_eq!(ft(&["-s", "e"]), 1);
        assert_eq!(ft(&["-x", "s.sh"]), 0);
        assert_eq!(ft(&["-x", "p.exe"]), 0);
        assert_eq!(ft(&["-x", "f"]), 1);
        assert_eq!(ft(&["-x", "dir"]), 0);
        assert_eq!(ft(&["-w", "f"]), 0);
        assert_eq!(ft(&["-w", "ro"]), 1);
        assert_eq!(ft(&["-r", "ro"]), 0);
        assert_eq!(ft(&["-h", "f"]), 1);
        assert_eq!(ft(&["f", "-ef", "./f"]), 0);
        assert_eq!(ft(&["f", "-ef", "e"]), 1);
        assert_eq!(ft(&["f", "-nt", "nope"]), 0);
        assert_eq!(ft(&["nope", "-ot", "f"]), 0);
        assert_eq!(ft(&["-c", "/dev/null"]), 0);
        assert_eq!(ft(&["-e", "/dev/null"]), 0);
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        std::fs::File::options().write(true).open(d.join("e")).unwrap().set_modified(old).unwrap();
        assert_eq!(ft(&["f", "-nt", "e"]), 0);
        assert_eq!(ft(&["e", "-nt", "f"]), 1);
        assert_eq!(ft(&["e", "-ot", "f"]), 0);
    }
}
