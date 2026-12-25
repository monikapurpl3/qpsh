//! `find` — walk directory trees evaluating a GNU-compatible expression.

use std::fs::{self, File, Metadata};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use crate::common::{self, Ctx};
use crate::meta::{self, ExecCheck};
use crate::time::{self, Zone};

pub const APPLETS: &[(&str, crate::common::Applet)] = &[("find", find)];

const HELP_TEXT: &str = "Usage: find [-H] [-L] [-P] [path...] [expression]\n\n\
Default path is the current directory; default expression is -print.\n\
Expression may consist of: operators, options, tests, and actions.\n\n\
Operators (decreasing precedence; -and is implicit where no others are given):\n\
      ( EXPR )   ! EXPR   -not EXPR   EXPR1 -a EXPR2   EXPR1 -and EXPR2\n\
      EXPR1 -o EXPR2   EXPR1 -or EXPR2   EXPR1 , EXPR2\n\n\
Positional options (always true):\n\
      -daystart -follow -regextype\n\n\
Normal options (always true, specified before other expressions):\n\
      -depth -maxdepth LEVELS -mindepth LEVELS -mount -noleaf -xdev\n\
      -ignore_readdir_race -noignore_readdir_race\n\n\
Tests (N can be +N or -N or N):\n\
      -amin N -anewer FILE -atime N -cmin N -cnewer FILE -ctime N -empty\n\
      -false -fstype TYPE -gid N -group NAME -ilname PATTERN -iname PATTERN\n\
      -inum N -ipath PATTERN -iregex PATTERN -iwholename PATTERN -links N\n\
      -lname PATTERN -mmin N -mtime N -name PATTERN -newer FILE -newerXY REF\n\
      -nouser -nogroup -path PATTERN -perm [-/]MODE -regex PATTERN\n\
      -readable -writable -executable -wholename PATTERN -size N[bcwkMG]\n\
      -true -type [bcdpflsD] -uid N -used N -user NAME -xtype [bcdpfls]\n\
      -samefile FILE\n\n\
Actions:\n\
      -delete -print0 -printf FORMAT -fprintf FILE FORMAT -print\n\
      -fprint0 FILE -fprint FILE -ls -fls FILE -prune -quit\n\
      -exec COMMAND ; -exec COMMAND {} + -ok COMMAND ;\n\
      -execdir COMMAND ; -execdir COMMAND {} + -okdir COMMAND ;\n";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cmp {
    Gt,
    Lt,
    Eq,
}

impl Cmp {
    fn test(self, a: i128, n: i128) -> bool {
        match self {
            Cmp::Gt => a > n,
            Cmp::Lt => a < n,
            Cmp::Eq => a == n,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TK {
    A,
    B,
    C,
    M,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PermKind {
    Exact,
    All,
    Any,
}

#[derive(Clone)]
enum Piece {
    Lit(String),
    Dir { left: bool, zero: bool, width: usize, prec: Option<usize>, kind: char, sub: char },
    Stop,
}

struct ExecSpec {
    argv: Vec<String>,
    plus: bool,
    dir: bool,
    ok: bool,
    id: usize,
}

enum Expr {
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    Comma(Box<Expr>, Box<Expr>),
    Const(bool),
    Name { pat: String, icase: bool },
    PathPat { pat: String, icase: bool },
    LName { pat: String, icase: bool },
    Regex(qregex::Regex),
    Type { types: Vec<char>, x: bool },
    Size { cmp: Cmp, n: u64, unit: u64 },
    Empty,
    Time { which: TK, cmp: Cmp, n: i64, unit: i64 },
    Newer { which: TK, t: (i64, u32) },
    Perm { mode: u32, kind: PermKind },
    Links { cmp: Cmp, n: u64 },
    Inum { cmp: Cmp, n: u64 },
    SameFile((u64, u64)),
    Readable,
    Writable,
    Executable,
    FsType(String),
    Print { nul: bool, out: Option<usize> },
    Printf { fmt: Vec<Piece>, out: Option<usize> },
    Ls { out: Option<usize> },
    Delete,
    Exec(ExecSpec),
    Prune,
    Quit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Follow {
    Never,
    CmdLine,
    Always,
}

struct Cfg {
    follow: Follow,
    maxdepth: Option<usize>,
    mindepth: usize,
    depth_first: bool,
    daystart: bool,
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

struct Parser<'t, 'c> {
    toks: &'t [String],
    i: usize,
    cfg: Cfg,
    has_action: bool,
    execs: usize,
    files: Vec<BufWriter<File>>,
    cwd: &'c Path,
    now: (i64, u32),
    zone: &'c Zone,
    regex_ere: Option<bool>,
}

fn is_primary_start(t: &str) -> bool {
    t == "(" || t == "!" || t == "," || (t.starts_with('-') && t.len() > 1)
}

fn parse_num_cmp(s: &str) -> Option<(Cmp, &str)> {
    if let Some(r) = s.strip_prefix('+') {
        Some((Cmp::Gt, r))
    } else if let Some(r) = s.strip_prefix('-') {
        Some((Cmp::Lt, r))
    } else {
        Some((Cmp::Eq, s))
    }
}

/// Translate an Emacs-syntax regex to GNU BRE.
fn emacs_to_bre(p: &str) -> String {
    let mut o = String::with_capacity(p.len() + 8);
    let cs: Vec<char> = p.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        match c {
            '\\' if i + 1 < cs.len() => {
                let n = cs[i + 1];
                if n == '+' || n == '?' {
                    o.push(n);
                } else {
                    o.push('\\');
                    o.push(n);
                }
                i += 2;
                continue;
            }
            '+' | '?' => {
                o.push('\\');
                o.push(c);
            }
            '[' => {
                // Copy a bracket expression verbatim.
                let start = i;
                i += 1;
                if i < cs.len() && cs[i] == '^' {
                    i += 1;
                }
                if i < cs.len() && cs[i] == ']' {
                    i += 1;
                }
                while i < cs.len() && cs[i] != ']' {
                    if cs[i] == '[' && i + 1 < cs.len() && matches!(cs[i + 1], ':' | '.' | '=') {
                        let close = cs[i + 1];
                        i += 2;
                        while i + 1 < cs.len() && !(cs[i] == close && cs[i + 1] == ']') {
                            i += 1;
                        }
                        i += 2;
                        continue;
                    }
                    i += 1;
                }
                let end = (i + 1).min(cs.len());
                o.extend(&cs[start..end]);
                i = end;
                continue;
            }
            _ => o.push(c),
        }
        i += 1;
    }
    o
}

impl Parser<'_, '_> {
    fn peek(&self) -> Option<&str> {
        self.toks.get(self.i).map(|s| s.as_str())
    }

    fn arg(&mut self, pred: &str) -> Result<String, String> {
        match self.toks.get(self.i) {
            Some(a) => {
                self.i += 1;
                Ok(a.clone())
            }
            None => Err(format!("missing argument to '{pred}'")),
        }
    }

    fn comma(&mut self) -> Result<Expr, String> {
        let mut l = self.or()?;
        while self.peek() == Some(",") {
            self.i += 1;
            let r = self.or()?;
            l = Expr::Comma(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn or(&mut self) -> Result<Expr, String> {
        let mut l = self.and()?;
        while matches!(self.peek(), Some("-o") | Some("-or")) {
            let op = self.peek().unwrap_or("").to_string();
            self.i += 1;
            if !matches!(self.peek(), Some(t) if is_primary_start(t) && t != "," && t != "-o" && t != "-or" && t != "-a" && t != "-and") {
                return Err(format!("invalid expression; you have used a binary operator '{op}' with nothing after it."));
            }
            let r = self.and()?;
            l = Expr::Or(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn and(&mut self) -> Result<Expr, String> {
        let mut l = self.not()?;
        loop {
            match self.peek() {
                Some("-a") | Some("-and") => {
                    let op = self.peek().unwrap_or("").to_string();
                    self.i += 1;
                    if !matches!(self.peek(), Some(t) if is_primary_start(t) && t != ",") {
                        return Err(format!("invalid expression; you have used a binary operator '{op}' with nothing after it."));
                    }
                    let r = self.not()?;
                    l = Expr::And(Box::new(l), Box::new(r));
                }
                Some(t) if t != ")" && t != "-o" && t != "-or" && t != "," => {
                    let r = self.not()?;
                    l = Expr::And(Box::new(l), Box::new(r));
                }
                _ => return Ok(l),
            }
        }
    }

    fn not(&mut self) -> Result<Expr, String> {
        match self.peek() {
            Some("!") | Some("-not") => {
                self.i += 1;
                if self.peek().is_none() {
                    return Err("invalid expression; you have used a unary operator '!' with nothing after it.".into());
                }
                Ok(Expr::Not(Box::new(self.not()?)))
            }
            _ => self.primary(),
        }
    }

    fn out_file(&mut self, pred: &str) -> Result<Option<usize>, String> {
        let name = self.arg(pred)?;
        match qcore::special_dev(&name) {
            Some(qcore::Dev::Stdout) => return Ok(None),
            Some(qcore::Dev::Null) => {}
            _ => {}
        }
        let p = if matches!(qcore::special_dev(&name), Some(qcore::Dev::Null)) { PathBuf::from(qcore::NULL_DEVICE) } else { qcore::resolve(self.cwd, &name) };
        match qcore::create_file(&p, false) {
            Ok(f) => {
                self.files.push(BufWriter::with_capacity(common::BUF, f));
                Ok(Some(self.files.len() - 1))
            }
            Err(e) => Err(format!("{}: {}", name, qcore::strerror(&e))),
        }
    }

    fn ref_time(&self, file: &str, which: TK) -> Result<(i64, u32), String> {
        let p = qcore::resolve(self.cwd, file);
        let md = if self.cfg.follow == Follow::Never { fs::symlink_metadata(&p) } else { fs::metadata(&p) };
        match md {
            Ok(m) => Ok(match which {
                TK::A => meta::atime(&m),
                TK::B => meta::btime(&m),
                TK::C | TK::M => meta::mtime(&m),
            }),
            Err(e) => Err(format!("'{}': {}", file, qcore::strerror(&e))),
        }
    }

    fn primary(&mut self) -> Result<Expr, String> {
        let Some(t) = self.peek().map(|s| s.to_string()) else {
            return Err("invalid expression".into());
        };
        self.i += 1;
        let tk = |c: u8| match c {
            b'a' => Some(TK::A),
            b'B' | b'W' => Some(TK::B),
            b'c' => Some(TK::C),
            b'm' => Some(TK::M),
            _ => None,
        };
        let e = match t.as_str() {
            "(" => {
                if self.peek() == Some(")") {
                    return Err("invalid expression; empty parentheses are not allowed.".into());
                }
                let e = self.comma()?;
                if self.peek() != Some(")") {
                    return Err("invalid expression; I was expecting to find a ')' somewhere but did not see one.".into());
                }
                self.i += 1;
                e
            }
            ")" => return Err("invalid expression; you have too many ')'".into()),
            "-o" | "-or" | "-a" | "-and" | "," => {
                return Err(format!("invalid expression; you have used a binary operator '{t}' with nothing before it."));
            }
            "-true" => Expr::Const(true),
            "-false" => Expr::Const(false),
            "-name" | "-iname" => {
                let pat = self.arg(&t)?;
                Expr::Name { pat, icase: t == "-iname" }
            }
            "-path" | "-wholename" | "-ipath" | "-iwholename" => {
                let pat = self.arg(&t)?;
                Expr::PathPat { pat, icase: t.starts_with("-i") }
            }
            "-lname" | "-ilname" => {
                let pat = self.arg(&t)?;
                Expr::LName { pat, icase: t == "-ilname" }
            }
            "-regex" | "-iregex" => {
                let pat = self.arg(&t)?;
                let flags = qregex::Flags { icase: t == "-iregex", newline: false };
                let r = match self.regex_ere {
                    Some(true) => qregex::Regex::with_flags(&pat, qregex::Syntax::Extended, flags),
                    Some(false) => qregex::Regex::with_flags(&pat, qregex::Syntax::Basic, flags),
                    None => qregex::Regex::with_flags(&emacs_to_bre(&pat), qregex::Syntax::Basic, flags),
                };
                match r {
                    Ok(r) => Expr::Regex(r),
                    Err(e) => return Err(format!("Invalid regular expression '{pat}': {e:?}")),
                }
            }
            "-regextype" => {
                let v = self.arg(&t)?;
                self.regex_ere = match v.as_str() {
                    "emacs" | "findutils-default" => None,
                    "posix-basic" | "grep" | "sed" | "posix-minimal-basic" | "ed" => Some(false),
                    "posix-extended" | "posix-egrep" | "egrep" | "awk" | "gnu-awk" | "posix-awk" => Some(true),
                    _ => return Err(format!("Unknown regular expression type '{v}'; valid types are 'findutils-default', 'emacs', 'posix-basic', 'posix-extended', 'posix-egrep', 'egrep', 'awk', 'grep', 'sed'.")),
                };
                Expr::Const(true)
            }
            "-type" | "-xtype" => {
                let v = self.arg(&t)?;
                let mut types = Vec::new();
                for part in v.split(',') {
                    let ok = part.len() == 1 && "bcdpflsD".contains(part);
                    if !ok {
                        return Err(if part.is_empty() || part.len() == 1 {
                            format!("Unknown argument to {t}: {part}")
                        } else {
                            format!("Must separate multiple arguments to {t} using: ','")
                        });
                    }
                    types.push(part.chars().next().unwrap_or('f'));
                }
                Expr::Type { types, x: t == "-xtype" }
            }
            "-size" => {
                let v = self.arg(&t)?;
                let (cmp, rest) = parse_num_cmp(&v).unwrap_or((Cmp::Eq, ""));
                let (num, unit) = match rest.char_indices().last() {
                    Some((i, c)) if c.is_ascii_alphabetic() => (
                        &rest[..i],
                        match c {
                            'c' => 1,
                            'w' => 2,
                            'b' => 512,
                            'k' => 1024,
                            'M' => 1 << 20,
                            'G' => 1 << 30,
                            'T' => 1u64 << 40,
                            _ => return Err(format!("invalid -size type '{c}'")),
                        },
                    ),
                    _ => (rest, 512),
                };
                match num.parse::<u64>() {
                    Ok(n) => Expr::Size { cmp, n, unit },
                    Err(_) => return Err(format!("invalid argument '{v}' to '-size'")),
                }
            }
            "-empty" => Expr::Empty,
            "-mtime" | "-atime" | "-ctime" | "-mmin" | "-amin" | "-cmin" | "-used" => {
                let v = self.arg(&t)?;
                if t == "-used" {
                    Expr::Const(false)
                } else {
                    let (cmp, rest) = parse_num_cmp(&v).unwrap_or((Cmp::Eq, ""));
                    let n = match rest.parse::<f64>() {
                        Ok(n) if n.is_finite() => n as i64,
                        _ => return Err(format!("invalid argument '{v}' to '{t}'")),
                    };
                    let which = tk(t.as_bytes()[1]).unwrap_or(TK::M);
                    let unit = if t.ends_with("min") { 60 } else { 86400 };
                    Expr::Time { which, cmp, n, unit }
                }
            }
            "-newer" | "-anewer" | "-cnewer" => {
                let f = self.arg(&t)?;
                let tm = self.ref_time(&f, TK::M)?;
                let which = match t.as_str() {
                    "-anewer" => TK::A,
                    "-cnewer" => TK::C,
                    _ => TK::M,
                };
                Expr::Newer { which, t: tm }
            }
            _ if t.starts_with("-newer") && t.len() == 8 => {
                let b = t.as_bytes();
                let (Some(x), y) = (tk(b[6]), b[7]) else {
                    return Err(format!("invalid predicate '{t}'"));
                };
                let r = self.arg(&t)?;
                let tm = if y == b't' {
                    match crate::date::parse_datetime(&r, self.now, self.zone) {
                        Some(v) => v,
                        None => return Err(format!("I cannot figure out how to interpret '{r}' as a date or time")),
                    }
                } else {
                    let Some(yk) = tk(y) else {
                        return Err(format!("invalid predicate '{t}'"));
                    };
                    self.ref_time(&r, yk)?
                };
                Expr::Newer { which: x, t: tm }
            }
            "-perm" => {
                let v = self.arg(&t)?;
                let (kind, spec) = if let Some(r) = v.strip_prefix('-') {
                    (PermKind::All, r)
                } else if let Some(r) = v.strip_prefix('/') {
                    (PermKind::Any, r)
                } else if let Some(r) = v.strip_prefix('+').filter(|r| r.bytes().all(|c| c.is_ascii_digit())) {
                    (PermKind::Any, r)
                } else {
                    (PermKind::Exact, v.as_str())
                };
                match crate::fileops::apply_mode(spec, 0, false) {
                    Some(m) => Expr::Perm { mode: m & 0o7777, kind },
                    None => return Err(format!("invalid mode '{v}'")),
                }
            }
            "-user" | "-group" => {
                let v = self.arg(&t)?;
                let user = crate::win::user_name();
                if v.eq_ignore_ascii_case(user) || v == "1000" {
                    Expr::Const(true)
                } else if v.bytes().all(|c| c.is_ascii_digit()) {
                    Expr::Const(false)
                } else {
                    let what = if t == "-user" { "user" } else { "group" };
                    return Err(format!("'{v}' is not the name of a known {what}"));
                }
            }
            "-uid" | "-gid" => {
                let v = self.arg(&t)?;
                let (cmp, rest) = parse_num_cmp(&v).unwrap_or((Cmp::Eq, ""));
                match rest.parse::<i128>() {
                    Ok(n) => Expr::Const(cmp.test(1000, n)),
                    Err(_) => return Err(format!("invalid argument '{v}' to '{t}'")),
                }
            }
            "-nouser" | "-nogroup" => Expr::Const(false),
            "-links" | "-inum" => {
                let v = self.arg(&t)?;
                let (cmp, rest) = parse_num_cmp(&v).unwrap_or((Cmp::Eq, ""));
                match rest.parse::<u64>() {
                    Ok(n) if t == "-links" => Expr::Links { cmp, n },
                    Ok(n) => Expr::Inum { cmp, n },
                    Err(_) => return Err(format!("invalid argument '{v}' to '{t}'")),
                }
            }
            "-samefile" => {
                let f = self.arg(&t)?;
                let p = qcore::resolve(self.cwd, &f);
                match meta::file_id(&p, self.cfg.follow != Follow::Never) {
                    Some(id) => Expr::SameFile(id),
                    None => return Err(format!("'{f}': No such file or directory")),
                }
            }
            "-readable" => Expr::Readable,
            "-writable" => Expr::Writable,
            "-executable" => Expr::Executable,
            "-fstype" => Expr::FsType(self.arg(&t)?.to_ascii_lowercase()),
            "-maxdepth" | "-mindepth" => {
                let v = self.arg(&t)?;
                let n = match v.parse::<usize>() {
                    Ok(n) => n,
                    Err(_) => return Err(format!("Expected a positive decimal integer argument to {t}, but got '{v}'")),
                };
                if t == "-maxdepth" {
                    self.cfg.maxdepth = Some(n);
                } else {
                    self.cfg.mindepth = n;
                }
                Expr::Const(true)
            }
            "-depth" | "-d" => {
                self.cfg.depth_first = true;
                Expr::Const(true)
            }
            "-follow" => {
                self.cfg.follow = Follow::Always;
                Expr::Const(true)
            }
            "-daystart" => {
                self.cfg.daystart = true;
                Expr::Const(true)
            }
            "-xdev" | "-mount" | "-noleaf" | "-ignore_readdir_race" | "-noignore_readdir_race" | "-warn" | "-nowarn" => Expr::Const(true),
            "-print" | "-print0" => {
                self.has_action = true;
                Expr::Print { nul: t == "-print0", out: None }
            }
            "-fprint" | "-fprint0" => {
                self.has_action = true;
                let out = self.out_file(&t)?;
                Expr::Print { nul: t == "-fprint0", out }
            }
            "-printf" | "-fprintf" => {
                self.has_action = true;
                let out = if t == "-fprintf" { self.out_file(&t)? } else { None };
                let f = self.arg(&t)?;
                Expr::Printf { fmt: parse_printf(&f)?, out }
            }
            "-ls" | "-fls" => {
                self.has_action = true;
                let out = if t == "-fls" { self.out_file(&t)? } else { None };
                Expr::Ls { out }
            }
            "-delete" => {
                self.has_action = true;
                self.cfg.depth_first = true;
                Expr::Delete
            }
            "-prune" => Expr::Prune,
            "-quit" => Expr::Quit,
            "-exec" | "-execdir" | "-ok" | "-okdir" => {
                self.has_action = true;
                let mut argv = Vec::new();
                let mut plus = false;
                loop {
                    let Some(a) = self.toks.get(self.i) else {
                        return Err(format!("missing argument to '{t}'"));
                    };
                    self.i += 1;
                    if a == ";" {
                        break;
                    }
                    if a == "+" && argv.last().map(|s: &String| s == "{}").unwrap_or(false) && !t.starts_with("-ok") {
                        plus = true;
                        argv.pop();
                        if argv.iter().any(|s| s.contains("{}")) {
                            return Err(format!("only one instance of {{}} is supported with {t} ... +"));
                        }
                        break;
                    }
                    argv.push(a.clone());
                }
                if argv.is_empty() {
                    return Err(format!("missing argument to '{t}'"));
                }
                let id = self.execs;
                self.execs += 1;
                Expr::Exec(ExecSpec { argv, plus, dir: t.ends_with("dir"), ok: t.starts_with("-ok"), id })
            }
            "-help" | "--help" => return Err("\u{0}help".into()),
            "-version" | "--version" => return Err("\u{0}version".into()),
            _ => {
                if t.starts_with('-') {
                    return Err(format!("unknown predicate '{t}'"));
                }
                return Err(format!("paths must precede expression: '{t}'"));
            }
        };
        Ok(e)
    }
}

fn parse_printf(f: &str) -> Result<Vec<Piece>, String> {
    let mut v = Vec::new();
    let mut lit = String::new();
    let cs: Vec<char> = f.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c == '\\' && i + 1 < cs.len() {
            i += 1;
            match cs[i] {
                'n' => lit.push('\n'),
                't' => lit.push('\t'),
                'r' => lit.push('\r'),
                'a' => lit.push('\x07'),
                'b' => lit.push('\x08'),
                'f' => lit.push('\x0c'),
                'v' => lit.push('\x0b'),
                '0'..='7' => {
                    let mut n = 0u32;
                    let mut k = 0;
                    while k < 3 && i < cs.len() && ('0'..='7').contains(&cs[i]) {
                        n = n * 8 + cs[i].to_digit(8).unwrap_or(0);
                        i += 1;
                        k += 1;
                    }
                    i -= 1;
                    lit.push(char::from_u32(n).unwrap_or('?'));
                }
                '\\' => lit.push('\\'),
                'c' => {
                    if !lit.is_empty() {
                        v.push(Piece::Lit(std::mem::take(&mut lit)));
                    }
                    v.push(Piece::Stop);
                    return Ok(v);
                }
                o => {
                    lit.push('\\');
                    lit.push(o);
                }
            }
            i += 1;
            continue;
        }
        if c == '%' {
            i += 1;
            if i >= cs.len() {
                lit.push('%');
                break;
            }
            if cs[i] == '%' {
                lit.push('%');
                i += 1;
                continue;
            }
            let (mut left, mut zero) = (false, false);
            while i < cs.len() && "-+ #0".contains(cs[i]) {
                match cs[i] {
                    '-' => left = true,
                    '0' => zero = true,
                    _ => {}
                }
                i += 1;
            }
            let mut width = 0usize;
            while i < cs.len() && cs[i].is_ascii_digit() {
                width = width * 10 + cs[i].to_digit(10).unwrap_or(0) as usize;
                i += 1;
            }
            let mut prec = None;
            if i < cs.len() && cs[i] == '.' {
                i += 1;
                let mut p = 0usize;
                while i < cs.len() && cs[i].is_ascii_digit() {
                    p = p * 10 + cs[i].to_digit(10).unwrap_or(0) as usize;
                    i += 1;
                }
                prec = Some(p);
            }
            if i >= cs.len() {
                return Err("error: incomplete format directive".into());
            }
            let kind = cs[i];
            i += 1;
            let mut sub = ' ';
            if matches!(kind, 'A' | 'B' | 'C' | 'T') {
                if i >= cs.len() {
                    return Err(format!("error: missing format character after %{kind}"));
                }
                sub = cs[i];
                i += 1;
            } else if !"aAbBcCdDfFgGhHiklmMnpPsStTuUyYZ".contains(kind) {
                return Err(format!("error: %{kind}: invalid conversion specification"));
            }
            if !lit.is_empty() {
                v.push(Piece::Lit(std::mem::take(&mut lit)));
            }
            v.push(Piece::Dir { left, zero, width, prec, kind, sub });
            continue;
        }
        lit.push(c);
        i += 1;
    }
    if !lit.is_empty() {
        v.push(Piece::Lit(lit));
    }
    Ok(v)
}

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

struct Node<'s> {
    path: PathBuf,
    disp: String,
    start: &'s str,
    depth: usize,
    /// lstat-like metadata (None if it vanished).
    lmd: Option<Metadata>,
    /// stat (followed) metadata for links, computed on demand.
    smd: std::cell::OnceCell<Option<Metadata>>,
    follow: bool,
}

impl Node<'_> {
    fn is_link(&self) -> bool {
        self.lmd.as_ref().map(|m| m.file_type().is_symlink()).unwrap_or(false)
    }
    fn followed(&self) -> Option<&Metadata> {
        if !self.is_link() {
            return self.lmd.as_ref();
        }
        self.smd.get_or_init(|| fs::metadata(&self.path).ok()).as_ref()
    }
    /// Metadata according to the follow mode (falls back to lstat for
    /// dangling links).
    fn md(&self) -> Option<&Metadata> {
        if self.follow { self.followed().or(self.lmd.as_ref()) } else { self.lmd.as_ref() }
    }
    fn is_dir(&self) -> bool {
        self.md().map(|m| m.is_dir()).unwrap_or(false)
    }
    fn name(&self) -> &str {
        let t = self.disp.trim_end_matches(['/', '\\']);
        if t.is_empty() {
            return &self.disp[..1.min(self.disp.len())];
        }
        match t.rfind(['/', '\\']) {
            Some(i) => &t[i + 1..],
            None => t,
        }
    }
    fn type_of(md: Option<&Metadata>) -> char {
        match md {
            None => 'N',
            Some(m) if m.file_type().is_symlink() => 'l',
            Some(m) if m.is_dir() => 'd',
            Some(m) if m.is_file() => 'f',
            Some(_) => 'c',
        }
    }
}

struct Batch {
    args: Vec<String>,
    len: usize,
    dir: Option<PathBuf>,
}

struct Finder<'a> {
    out: BufWriter<&'a mut dyn Write>,
    err: &'a mut dyn Write,
    stdin: &'a mut dyn Read,
    host: &'a dyn qcore::Host,
    files: Vec<BufWriter<File>>,
    batches: Vec<Batch>,
    status: i32,
    prune: bool,
    quit: bool,
    now: (i64, u32),
    origin: i64,
    zone: Zone,
    cfg: Cfg,
    write_err: Option<std::io::Error>,
    hints: std::cell::RefCell<meta::EaHints>,
}

const BATCH_LIMIT: usize = 30000;

impl Finder<'_> {
    fn error(&mut self, msg: String) {
        let _ = self.out.flush();
        common::err(self.err, "find", msg);
        self.status = 1;
    }

    fn emit(&mut self, out: Option<usize>, data: &[u8]) {
        let r = match out {
            None => self.out.write_all(data),
            Some(i) => self.files[i].write_all(data),
        };
        if let Err(e) = r {
            if self.write_err.is_none() {
                self.write_err = Some(e);
            }
            self.quit = true;
        }
    }

    fn mode(&self, n: &Node) -> u32 {
        match n.md() {
            Some(m) => meta::mode_of_hinted(&n.path, m, ExecCheck::Heuristic, &mut self.hints.borrow_mut()),
            None => 0,
        }
    }

    fn time_of(md: &Metadata, which: TK) -> (i64, u32) {
        match which {
            TK::A => meta::atime(md),
            TK::B => meta::btime(md),
            TK::C | TK::M => meta::mtime(md),
        }
    }

    fn eval(&mut self, e: &Expr, n: &Node) -> bool {
        match e {
            Expr::And(a, b) => self.eval(a, n) && self.eval(b, n),
            Expr::Or(a, b) => self.eval(a, n) || self.eval(b, n),
            Expr::Not(a) => !self.eval(a, n),
            Expr::Comma(a, b) => {
                self.eval(a, n);
                self.eval(b, n)
            }
            Expr::Const(b) => *b,
            Expr::Name { pat, icase } => {
                let f = qcore::FnmatchFlags { casefold: *icase, ..Default::default() };
                qcore::fnmatch(pat, n.name(), f)
            }
            Expr::PathPat { pat, icase } => {
                let f = qcore::FnmatchFlags { casefold: *icase, ..Default::default() };
                qcore::fnmatch(pat, &n.disp, f)
            }
            Expr::LName { pat, icase } => {
                if !n.is_link() {
                    return false;
                }
                let f = qcore::FnmatchFlags { casefold: *icase, ..Default::default() };
                meta::link_target(&n.path).map(|t| qcore::fnmatch(pat, &t, f)).unwrap_or(false)
            }
            Expr::Regex(r) => r.find_at(n.disp.as_bytes(), 0) == Some((0, n.disp.len())),
            Expr::Type { types, x } => {
                // -xtype uses the opposite follow mode.
                let md = if *x {
                    if n.follow { n.lmd.as_ref() } else { n.followed().or(n.lmd.as_ref()) }
                } else {
                    n.md()
                };
                let c = Node::type_of(md);
                types.contains(&c)
            }
            Expr::Size { cmp, n: num, unit } => {
                let Some(m) = n.md() else { return false };
                let len = m.len();
                let units = len.div_ceil(*unit);
                cmp.test(units as i128, *num as i128)
            }
            Expr::Empty => match n.md() {
                Some(m) if m.is_dir() => fs::read_dir(&n.path).map(|mut r| r.next().is_none()).unwrap_or(false),
                Some(m) if m.is_file() => m.len() == 0,
                _ => false,
            },
            Expr::Time { which, cmp, n: num, unit } => {
                let Some(m) = n.md() else { return false };
                let (s, ns) = Self::time_of(m, *which);
                let base = if *unit == 86400 { self.origin } else { self.now.0 };
                let diff = (base as f64 + if *unit == 86400 && self.cfg.daystart { 0.0 } else { self.now.1 as f64 / 1e9 }) - (s as f64 + ns as f64 / 1e9);
                let units = (diff / *unit as f64).floor() as i128;
                cmp.test(units, *num as i128)
            }
            Expr::Newer { which, t } => {
                let Some(m) = n.md() else { return false };
                Self::time_of(m, *which) > *t
            }
            Expr::Perm { mode, kind } => {
                if n.md().is_none() {
                    return false;
                }
                let m = self.mode(n) & 0o7777;
                match kind {
                    PermKind::Exact => m == *mode,
                    PermKind::All => m & mode == *mode,
                    PermKind::Any => *mode == 0 || m & mode != 0,
                }
            }
            Expr::Links { cmp, n: num } => {
                if n.md().is_none() {
                    return false;
                }
                cmp.test(meta::nlink(&n.path) as i128, *num as i128)
            }
            Expr::Inum { cmp, n: num } => cmp.test(meta::inode(&n.path) as i128, *num as i128),
            Expr::SameFile(id) => meta::file_id(&n.path, n.follow).map(|x| x == *id).unwrap_or(false),
            Expr::Readable => n.md().map(|m| meta::is_readable(&n.path, m)).unwrap_or(false),
            Expr::Writable => n.md().map(meta::is_writable).unwrap_or(false),
            Expr::Executable => n.md().map(|m| meta::is_executable(&n.path, m)).unwrap_or(false),
            Expr::FsType(t) => {
                let abs = qcore::display_path(&n.path);
                let (root, _) = qcore::split_root(&abs);
                let root = if root.ends_with('/') { root.to_string() } else { format!("{root}/") };
                crate::win::volume_fs(&root).map(|f| f.to_ascii_lowercase() == *t).unwrap_or(false)
            }
            Expr::Print { nul, out } => {
                let mut s = n.disp.clone().into_bytes();
                s.push(if *nul { 0 } else { b'\n' });
                self.emit(*out, &s);
                true
            }
            Expr::Printf { fmt, out } => {
                let s = self.printf(fmt, n);
                self.emit(*out, s.as_bytes());
                true
            }
            Expr::Ls { out } => {
                let s = self.ls_line(n);
                self.emit(*out, s.as_bytes());
                true
            }
            Expr::Delete => self.delete(n),
            Expr::Exec(spec) => self.exec(spec, n),
            Expr::Prune => {
                self.prune = true;
                true
            }
            Expr::Quit => {
                self.quit = true;
                true
            }
        }
    }

    fn delete(&mut self, n: &Node) -> bool {
        if n.depth == 0 && (n.disp == "." || n.disp == "./") {
            return true;
        }
        let is_dir = n.lmd.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let attempt = |p: &Path| if is_dir { fs::remove_dir(p) } else { fs::remove_file(p) };
        let mut r = attempt(&n.path);
        if r.is_err() && !is_dir && n.lmd.as_ref().is_some_and(|m| m.file_type().is_symlink()) {
            // A link to a folder: Windows deletes it as one.
            r = fs::remove_dir(&n.path);
        }
        if let Err(e) = &r {
            if e.kind() == std::io::ErrorKind::PermissionDenied && meta::clear_readonly(&n.path).is_ok() {
                r = attempt(&n.path);
            }
        }
        match r {
            Ok(()) => true,
            Err(e) => {
                let msg = if e.raw_os_error() == Some(145) { "Directory not empty".to_string() } else { qcore::strerror(&e) };
                self.error(format!("cannot delete '{}': {}", n.disp, msg));
                false
            }
        }
    }

    fn flush_batch(&mut self, spec: &ExecSpec) {
        let b = &mut self.batches[spec.id];
        if b.args.is_empty() {
            return;
        }
        let mut argv = spec.argv.clone();
        argv.append(&mut b.args);
        b.len = 0;
        let cwd = b.dir.take();
        let _ = self.out.flush();
        let st = self.host.run(&argv, &qcore::RunOpts { cwd, ..Default::default() });
        if st != 0 {
            self.status = 1;
        }
    }

    fn exec(&mut self, spec: &ExecSpec, n: &Node) -> bool {
        let (path_arg, cwd) = if spec.dir {
            let parent = n.path.parent().map(|p| p.to_path_buf());
            let name = n.name().to_string();
            let arg = if n.depth == 0 && parent.is_none() { n.disp.clone() } else { format!("./{name}") };
            (arg, parent)
        } else {
            (n.disp.clone(), None)
        };
        if spec.plus {
            let differs = spec.dir && self.batches[spec.id].dir.as_ref() != cwd.as_ref() && !self.batches[spec.id].args.is_empty();
            if differs || self.batches[spec.id].len + path_arg.len() + 1 > BATCH_LIMIT {
                self.flush_batch(spec);
            }
            let b = &mut self.batches[spec.id];
            b.len += path_arg.len() + 1;
            b.args.push(path_arg);
            if spec.dir {
                b.dir = cwd;
            }
            return true;
        }
        let argv: Vec<String> = spec.argv.iter().map(|a| a.replace("{}", &path_arg)).collect();
        if spec.ok {
            let _ = self.out.flush();
            let _ = write!(self.err, "< {} ... {} > ? ", argv[0], path_arg);
            let _ = self.err.flush();
            let mut line = Vec::new();
            let mut byte = [0u8; 1];
            loop {
                match self.stdin.read(&mut byte) {
                    Ok(1) if byte[0] != b'\n' => line.push(byte[0]),
                    _ => break,
                }
            }
            let ans = String::from_utf8_lossy(&line);
            if !matches!(ans.trim_start().chars().next(), Some('y') | Some('Y')) {
                return false;
            }
        }
        let _ = self.out.flush();
        let st = self.host.run(&argv, &qcore::RunOpts { cwd, stdin_null: spec.ok, ..Default::default() });
        st == 0
    }

    fn fmt_time(&self, t: (i64, u32), sub: char) -> String {
        let tm = time::to_tm(t.0, t.1, &self.zone);
        match sub {
            '@' => format!("{}.{:09}0", t.0, t.1),
            '+' => format!("{}+{}.{:09}0", time::strftime("%Y-%m-%d", &tm), time::strftime("%H:%M:%S", &tm), t.1),
            'S' => format!("{:02}.{:09}0", tm.sec, t.1),
            'T' => format!("{}.{:09}0", time::strftime("%H:%M:%S", &tm), t.1),
            c => time::strftime(&format!("%{c}"), &tm),
        }
    }

    fn ctime(&self, t: (i64, u32)) -> String {
        let tm = time::to_tm(t.0, t.1, &self.zone);
        format!("{}.{:09}0 {}", time::strftime("%a %b %e %H:%M:%S", &tm), t.1, tm.year)
    }

    fn printf(&mut self, fmt: &[Piece], n: &Node) -> String {
        let mut s = String::new();
        for p in fmt {
            match p {
                Piece::Lit(l) => s.push_str(l),
                Piece::Stop => break,
                Piece::Dir { left, zero, width, prec, kind, sub } => {
                    let md = n.md();
                    let mut numeric = false;
                    let v: String = match kind {
                        'p' => n.disp.clone(),
                        'f' => n.name().to_string(),
                        'h' => {
                            let t = n.disp.trim_end_matches('/');
                            match t.rfind('/') {
                                Some(0) => "/".into(),
                                Some(i) => t[..i].to_string(),
                                None => ".".into(),
                            }
                        }
                        'P' => {
                            let rest = &n.disp[n.start.len().min(n.disp.len())..];
                            rest.trim_start_matches('/').to_string()
                        }
                        'H' => n.start.to_string(),
                        'd' => {
                            numeric = true;
                            n.depth.to_string()
                        }
                        's' => {
                            numeric = true;
                            md.map(|m| m.len()).unwrap_or(0).to_string()
                        }
                        'k' => {
                            numeric = true;
                            md.map(|m| if m.is_file() { meta::alloc_size(m.len()).div_ceil(1024) } else { 0 }).unwrap_or(0).to_string()
                        }
                        'b' => {
                            numeric = true;
                            md.map(|m| if m.is_file() { meta::alloc_size(m.len()).div_ceil(512) } else { 0 }).unwrap_or(0).to_string()
                        }
                        'S' => "1".into(),
                        'm' => format!("{:o}", self.mode(n) & 0o7777),
                        'M' => meta::mode_string(self.mode(n)),
                        'u' | 'g' => crate::win::user_name().to_string(),
                        'U' | 'G' => {
                            numeric = true;
                            "1000".into()
                        }
                        'n' => {
                            numeric = true;
                            meta::nlink(&n.path).to_string()
                        }
                        'i' => {
                            numeric = true;
                            meta::inode(&n.path).to_string()
                        }
                        'D' => {
                            numeric = true;
                            meta::file_id(&n.path, n.follow).map(|x| x.0).unwrap_or(0).to_string()
                        }
                        'F' => {
                            let abs = qcore::display_path(&n.path);
                            let (root, _) = qcore::split_root(&abs);
                            let root = if root.ends_with('/') { root.to_string() } else { format!("{root}/") };
                            crate::win::volume_fs(&root).map(|f| f.to_ascii_lowercase()).unwrap_or_else(|| "unknown".into())
                        }
                        'l' => {
                            if n.is_link() {
                                meta::link_target(&n.path).unwrap_or_default()
                            } else {
                                String::new()
                            }
                        }
                        'y' => Node::type_of(n.lmd.as_ref()).to_string().replace('N', "?"),
                        'Y' => {
                            if n.is_link() {
                                match n.followed() {
                                    Some(m) => Node::type_of(Some(m)).to_string(),
                                    None => "N".into(),
                                }
                            } else {
                                Node::type_of(n.lmd.as_ref()).to_string()
                            }
                        }
                        'Z' => "?".into(),
                        'a' | 'c' | 't' | 'A' | 'B' | 'C' | 'T' => {
                            let which = match kind {
                                'a' | 'A' => TK::A,
                                'B' => TK::B,
                                _ => TK::M,
                            };
                            let t = md.map(|m| Self::time_of(m, which)).unwrap_or((0, 0));
                            if matches!(kind, 'a' | 'c' | 't') { self.ctime(t) } else { self.fmt_time(t, *sub) }
                        }
                        _ => String::new(),
                    };
                    let v: String = match prec {
                        Some(p) if !numeric => v.chars().take(*p).collect(),
                        _ => v,
                    };
                    let w = *width;
                    let len = v.chars().count();
                    if len >= w {
                        s.push_str(&v);
                    } else if *left {
                        s.push_str(&v);
                        s.extend(std::iter::repeat_n(' ', w - len));
                    } else if *zero && numeric {
                        s.extend(std::iter::repeat_n('0', w - len));
                        s.push_str(&v);
                    } else {
                        s.extend(std::iter::repeat_n(' ', w - len));
                        s.push_str(&v);
                    }
                }
            }
        }
        s
    }

    fn ls_line(&self, n: &Node) -> String {
        let md = n.md();
        let mode = self.mode(n);
        let user = crate::win::user_name();
        let size = md.map(|m| m.len()).unwrap_or(0);
        let blocks = md.map(|m| if m.is_file() { meta::alloc_size(m.len()).div_ceil(1024) } else { 0 }).unwrap_or(0);
        let t = md.map(meta::mtime).unwrap_or((0, 0));
        let tm = time::to_tm(t.0, t.1, &self.zone);
        let recent = t.0 > self.now.0 - 15_778_476 && t.0 <= self.now.0 + 60;
        let ts = if recent { time::strftime("%b %e %H:%M", &tm) } else { time::strftime("%b %e  %Y", &tm) };
        let mut s = format!(
            "{:>9} {:>6} {} {:>3} {:<8} {:<8} {:>8} {} {}",
            meta::inode(&n.path),
            blocks,
            meta::mode_string(mode),
            meta::nlink(&n.path),
            user,
            user,
            size,
            ts,
            n.disp
        );
        if n.is_link() {
            if let Some(t) = meta::link_target(&n.path) {
                s.push_str(" -> ");
                s.push_str(&t);
            }
        }
        s.push('\n');
        s
    }

    fn visit(&mut self, expr: &Expr, n: Node, ancestors: &mut Vec<(u64, u64)>) {
        if self.quit {
            return;
        }
        if qcore::interrupted() {
            self.quit = true;
            self.status = 130;
            return;
        }
        let is_dir = n.is_dir();
        let below_max = self.cfg.maxdepth.map(|m| n.depth < m).unwrap_or(true);
        let at_min = n.depth >= self.cfg.mindepth;
        let mut descend = is_dir && below_max;
        if !self.cfg.depth_first {
            self.prune = false;
            if at_min {
                self.eval(expr, &n);
            }
            if self.prune {
                descend = false;
            }
        }
        if descend && !self.quit {
            // Loop detection when following links.
            let id = if n.follow && (n.is_link() || self.cfg.follow == Follow::Always) { meta::file_id(&n.path, true) } else { None };
            if let Some(id) = id {
                if ancestors.contains(&id) {
                    self.error(format!("File system loop detected; '{}' is part of the same file system loop as an ancestor.", n.disp));
                    descend = false;
                }
            }
            if descend {
                if let Some(id) = id {
                    ancestors.push(id);
                }
                self.descend(expr, &n, ancestors);
                if id.is_some() {
                    ancestors.pop();
                }
            }
        }
        if self.cfg.depth_first && at_min && !self.quit {
            self.eval(expr, &n);
        }
    }

    fn descend(&mut self, expr: &Expr, n: &Node, ancestors: &mut Vec<(u64, u64)>) {
        let rd = match fs::read_dir(&n.path) {
            Ok(r) => r,
            Err(e) => {
                self.error(format!("'{}': {}", n.disp, qcore::strerror(&e)));
                return;
            }
        };
        let sep = if n.disp.ends_with('/') || n.disp.ends_with('\\') { "" } else { "/" };
        let follow = self.cfg.follow == Follow::Always;
        for ent in rd {
            if self.quit {
                return;
            }
            let ent = match ent {
                Ok(e) => e,
                Err(e) => {
                    self.error(format!("'{}': {}", n.disp, qcore::strerror(&e)));
                    continue;
                }
            };
            let name = ent.file_name();
            let name = name.to_string_lossy();
            let name = qcore::from_fs_name(&name);
            let child = Node {
                path: ent.path(),
                disp: format!("{}{}{}", n.disp, sep, name),
                start: n.start,
                depth: n.depth + 1,
                lmd: ent.metadata().ok(),
                smd: std::cell::OnceCell::new(),
                follow,
            };
            self.visit(expr, child, ancestors);
        }
    }
}

/// `find [-H] [-L] [-P] [PATH...] [EXPRESSION]`
pub fn find(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut i = 1;
    let mut follow = Follow::Never;
    while i < args.len() {
        match args[i].as_str() {
            "-H" => follow = Follow::CmdLine,
            "-L" => follow = Follow::Always,
            "-P" => follow = Follow::Never,
            "--" => {
                i += 1;
                break;
            }
            "-D" => i += 1,
            s if s.starts_with("-O") && s.len() > 2 => {}
            _ => break,
        }
        i += 1;
    }
    let mut starts: Vec<String> = Vec::new();
    while i < args.len() && !is_primary_start(&args[i]) {
        starts.push(args[i].clone());
        i += 1;
    }
    let toks = &args[i.min(args.len())..];
    let zone = time::zone_from_env(ctx.env);
    let now = time::now();
    let mut p = Parser {
        toks,
        i: 0,
        cfg: Cfg { follow, maxdepth: None, mindepth: 0, depth_first: false, daystart: false },
        has_action: false,
        execs: 0,
        files: Vec::new(),
        cwd: ctx.cwd,
        now,
        zone: &zone,
        regex_ere: None,
    };
    let parsed = if toks.is_empty() {
        Ok(Expr::Const(true))
    } else {
        let r = p.comma();
        match r {
            Ok(e) if p.i < toks.len() => {
                if toks[p.i] == ")" {
                    Err("invalid expression; you have too many ')'".to_string())
                } else {
                    let _ = e;
                    Err(format!("paths must precede expression: '{}'", toks[p.i]))
                }
            }
            other => other,
        }
    };
    let mut expr = match parsed {
        Ok(e) => e,
        Err(m) if m == "\u{0}help" => return common::help(ctx.stdout, HELP_TEXT),
        Err(m) if m == "\u{0}version" => return common::version(ctx.stdout, "find"),
        Err(m) => {
            common::err(ctx.stderr, "find", m);
            return 1;
        }
    };
    if !p.has_action {
        expr = Expr::And(Box::new(expr), Box::new(Expr::Print { nul: false, out: None }));
    }
    if starts.is_empty() {
        starts.push(".".into());
    }
    let cfg = p.cfg;
    let files = std::mem::take(&mut p.files);
    let execs = p.execs;
    let origin = if cfg.daystart {
        let tm = time::to_tm(now.0, 0, &zone);
        time::local_to_epoch(tm.year, tm.mon as i64, tm.mday as i64, 0, 0, 0, &zone) + 86400
    } else {
        now.0
    };
    let cwd = ctx.cwd;
    let mut f = Finder {
        out: BufWriter::with_capacity(ctx.out_buffer(common::BUF), &mut *ctx.stdout),
        err: &mut *ctx.stderr,
        stdin: &mut *ctx.stdin,
        host: ctx.host,
        files,
        batches: (0..execs).map(|_| Batch { args: Vec::new(), len: 0, dir: None }).collect(),
        status: 0,
        prune: false,
        quit: false,
        now,
        origin,
        zone,
        cfg,
        write_err: None,
        hints: Default::default(),
    };
    for s in &starts {
        if f.quit {
            break;
        }
        if s.is_empty() {
            f.error("'': No such file or directory".into());
            continue;
        }
        let path = qcore::resolve(cwd, s);
        let lmd = fs::symlink_metadata(&path);
        let lmd = match lmd {
            Ok(m) => Some(m),
            Err(e) => {
                f.error(format!("'{}': {}", s, qcore::strerror(&e)));
                continue;
            }
        };
        let node = Node {
            path,
            disp: s.clone(),
            start: s,
            depth: 0,
            lmd,
            smd: std::cell::OnceCell::new(),
            follow: f.cfg.follow != Follow::Never,
        };
        let mut anc = Vec::new();
        f.visit(&expr, node, &mut anc);
    }
    // Flush pending -exec ... + batches.
    flush_all(&mut f, &expr);
    for file in &mut f.files {
        let _ = file.flush();
    }
    if let Err(e) = f.out.flush() {
        f.write_err.get_or_insert(e);
    }
    if let Some(e) = f.write_err.take() {
        let status = f.status;
        let err = &mut *f.err;
        let code = common::write_failed(err, "find", &e);
        return if code == common::EPIPE_STATUS { code } else { status.max(1) };
    }
    f.status
}

fn flush_all(f: &mut Finder, e: &Expr) {
    match e {
        Expr::And(a, b) | Expr::Or(a, b) | Expr::Comma(a, b) => {
            flush_all(f, a);
            flush_all(f, b);
        }
        Expr::Not(a) => flush_all(f, a),
        Expr::Exec(spec) if spec.plus => f.flush_batch(spec),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{RecHost, TempDir, run_full, run_in};

    fn tree() -> TempDir {
        let t = TempDir::new("find");
        t.write("a.txt", b"hello");
        t.write("b.log", b"");
        t.write("sub/c.txt", &vec![b'x'; 2000]);
        t.write("sub/deep/d.TXT", b"1");
        t.write(".hid/e", b"");
        t
    }

    fn lines(r: &crate::common::testing::Res) -> Vec<String> {
        let mut v: Vec<String> = r.out().lines().map(|s| s.to_string()).collect();
        v.sort();
        v
    }

    #[test]
    fn basic_find() {
        let t = tree();
        let r = run_in(find, &["find"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(lines(&r), vec![".", "./.hid", "./.hid/e", "./a.txt", "./b.log", "./sub", "./sub/c.txt", "./sub/deep", "./sub/deep/d.TXT"]);
        let r = run_in(find, &["find", ".", "-name", "*.txt"], b"", t.path());
        assert_eq!(lines(&r), vec!["./a.txt", "./sub/c.txt"]);
        let r = run_in(find, &["find", "sub", "-iname", "*.txt", "-type", "f"], b"", t.path());
        assert_eq!(lines(&r), vec!["sub/c.txt", "sub/deep/d.TXT"]);
        let r = run_in(find, &["find", ".", "-type", "d"], b"", t.path());
        assert_eq!(lines(&r), vec![".", "./.hid", "./sub", "./sub/deep"]);
        let r = run_in(find, &["find", ".", "-maxdepth", "1", "-type", "f"], b"", t.path());
        assert_eq!(lines(&r), vec!["./a.txt", "./b.log"]);
        let r = run_in(find, &["find", ".", "-mindepth", "2", "-type", "f"], b"", t.path());
        assert_eq!(lines(&r), vec!["./.hid/e", "./sub/c.txt", "./sub/deep/d.TXT"]);
        let r = run_in(find, &["find", ".", "-empty"], b"", t.path());
        assert_eq!(lines(&r), vec!["./.hid/e", "./b.log"]);
        let r = run_in(find, &["find", ".", "-size", "+1k"], b"", t.path());
        assert_eq!(lines(&r), vec!["./sub/c.txt"]);
        let r = run_in(find, &["find", ".", "-size", "-1", "-type", "f"], b"", t.path());
        assert_eq!(lines(&r), vec!["./.hid/e", "./b.log"]);
        let r = run_in(find, &["find", ".", "-size", "5c"], b"", t.path());
        assert_eq!(lines(&r), vec!["./a.txt"]);
        let r = run_in(find, &["find", ".", "-path", "./sub/*", "-name", "*.txt"], b"", t.path());
        assert_eq!(lines(&r), vec!["./sub/c.txt"]);
        let r = run_in(find, &["find", ".", "-name", ".hid", "-prune", "-o", "-type", "f", "-print"], b"", t.path());
        assert_eq!(lines(&r), vec!["./a.txt", "./b.log", "./sub/c.txt", "./sub/deep/d.TXT"]);
        let r = run_in(find, &["find", ".", "!", "-name", "*.txt", "-type", "f"], b"", t.path());
        assert_eq!(lines(&r), vec!["./.hid/e", "./b.log", "./sub/deep/d.TXT"]);
        let r = run_in(find, &["find", ".", "(", "-name", "a*", "-o", "-name", "b*", ")", "-print"], b"", t.path());
        assert_eq!(lines(&r), vec!["./a.txt", "./b.log"]);
        let r = run_in(find, &["find", ".", "-regex", ".*/[a-c]\\.\\(txt\\|log\\)"], b"", t.path());
        assert_eq!(lines(&r), vec!["./a.txt", "./b.log", "./sub/c.txt"]);
        let r = run_in(find, &["find", ".", "-regextype", "posix-extended", "-regex", ".*/(a|b)\\..+"], b"", t.path());
        assert_eq!(lines(&r), vec!["./a.txt", "./b.log"]);
        let r = run_in(find, &["find", "sub", "-depth"], b"", t.path());
        let o: Vec<String> = r.out().lines().map(|s| s.to_string()).collect();
        assert_eq!(o.last().map(|s| s.as_str()), Some("sub"));
        let r = run_in(find, &["find", ".", "-name", "*.txt", "-quit"], b"", t.path());
        assert_eq!(r.out().lines().count(), 1);
        let r = run_in(find, &["find", "a.txt", "nope"], b"", t.path());
        assert_eq!(r.code, 1);
        assert_eq!(r.out(), "a.txt\n");
        assert_eq!(r.err, "find: 'nope': No such file or directory\n");
        let r = run_in(find, &["find", ".", "-bogus"], b"", t.path());
        assert_eq!((r.code, r.err.as_str()), (1, "find: unknown predicate '-bogus'\n"));
        let r = run_in(find, &["find", ".", "-name"], b"", t.path());
        assert_eq!(r.err, "find: missing argument to '-name'\n");
        let r = run_in(find, &["find", "-name", "x", "extra"], b"", t.path());
        assert!(r.err.contains("paths must precede expression: 'extra'"), "{}", r.err);
        let r = run_in(find, &["find", ".", "(", "-name", "x"], b"", t.path());
        assert_eq!(r.code, 1);
        let r = run_in(find, &["find", "sub/", "-maxdepth", "1"], b"", t.path());
        assert_eq!(lines(&r), vec!["sub/", "sub/c.txt", "sub/deep"]);
    }

    #[test]
    fn find_actions() {
        let t = tree();
        let r = run_in(find, &["find", ".", "-name", "*.txt", "-print0"], b"", t.path());
        let mut parts: Vec<&str> = r.out.split(|&c| c == 0).filter(|s| !s.is_empty()).map(|s| std::str::from_utf8(s).unwrap()).collect::<Vec<_>>();
        parts.sort();
        assert_eq!(parts, vec!["./a.txt", "./sub/c.txt"]);
        let r = run_in(find, &["find", "sub", "-name", "c.txt", "-printf", "%p|%f|%h|%P|%H|%d|%s|%y|%m|%-6f|%5s|\\n"], b"", t.path());
        assert_eq!(r.out(), "sub/c.txt|c.txt|sub|c.txt|sub|1|2000|f|644|c.txt | 2000|\n");
        let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        crate::fileops::set_file_times(&t.join("a.txt"), Some(when), Some(when), true).unwrap();
        let r = run_in(find, &["find", "a.txt", "-printf", "%TY-%Tm-%Td %TH:%TM %T@ %t\\n"], b"", t.path());
        assert_eq!(r.out(), "2020-09-13 12:26 1600000000.0000000000 Sun Sep 13 12:26:40.0000000000 2020\n");
        let r = run_in(find, &["find", ".", "-type", "f", "-mtime", "+30"], b"", t.path());
        assert_eq!(lines(&r), vec!["./a.txt"]);
        let r = run_in(find, &["find", ".", "-type", "f", "-mmin", "-60"], b"", t.path());
        assert_eq!(r.out().lines().count(), 4);
        let r = run_in(find, &["find", ".", "-type", "f", "-newer", "a.txt"], b"", t.path());
        assert_eq!(r.out().lines().count(), 4);
        let r = run_in(find, &["find", ".", "-type", "f", "-newermt", "2021-01-01"], b"", t.path());
        assert_eq!(r.out().lines().count(), 4);
        let r = run_in(find, &["find", "a.txt", "-ls"], b"", t.path());
        let user = crate::win::user_name();
        let o = r.out();
        assert!(o.contains(&format!(" -rw-r--r--   1 {user:<8} {user:<8}        5 Sep 13  2020 a.txt\n")), "{o}");
        let r = run_in(find, &["find", ".", "-perm", "644", "-name", "a.txt"], b"", t.path());
        assert_eq!(r.out(), "./a.txt\n");
        let r = run_in(find, &["find", ".", "-perm", "-u+w", "-name", "a.txt"], b"", t.path());
        assert_eq!(r.out(), "./a.txt\n");
        let r = run_in(find, &["find", ".", "-perm", "/111", "-type", "f"], b"", t.path());
        assert_eq!(r.out(), "");
        let r = run_in(find, &["find", ".", "-user", user, "-name", "a.txt"], b"", t.path());
        assert_eq!(r.out(), "./a.txt\n");
        let r = run_in(find, &["find", ".", "-user", "nosuchuserzz"], b"", t.path());
        assert_eq!(r.code, 1);
        let r = run_in(find, &["find", ".", "-name", "b.log", "-fprint", "list.out"], b"", t.path());
        assert_eq!(r.out(), "");
        assert_eq!(t.read("list.out"), b"./b.log\n");
        let r = run_in(find, &["find", "sub", "-samefile", "sub/c.txt"], b"", t.path());
        assert_eq!(r.out(), "sub/c.txt\n");
        // -exec
        let h = RecHost::default();
        let r = run_full(find, &["find", ".", "-name", "*.txt", "-exec", "echo", "X{}Y", ";"], b"", t.path(), &[], &h);
        assert_eq!(r.code, 0);
        let mut runs: Vec<Vec<String>> = h.runs.lock().unwrap().iter().map(|r| r.argv.clone()).collect();
        runs.sort();
        assert_eq!(runs, vec![vec!["echo".to_string(), "X./a.txtY".to_string()], vec!["echo".to_string(), "X./sub/c.txtY".to_string()]]);
        let h = RecHost::default();
        run_full(find, &["find", ".", "-name", "*.txt", "-exec", "cmd", "-a", "{}", "+"], b"", t.path(), &[], &h);
        let runs = h.runs.lock().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].argv.len(), 4);
        assert_eq!(&runs[0].argv[..2], &["cmd".to_string(), "-a".to_string()]);
        drop(runs);
        let h = RecHost::default();
        run_full(find, &["find", "sub", "-name", "c.txt", "-execdir", "cmd", "{}", ";"], b"", t.path(), &[], &h);
        let runs = h.runs.lock().unwrap();
        assert_eq!(runs[0].argv, vec!["cmd", "./c.txt"]);
        assert!(runs[0].cwd.as_ref().unwrap().ends_with("sub"));
        drop(runs);
        let h = RecHost::default();
        let r = run_full(find, &["find", ".", "-name", "a.txt", "-exec", "false", ";", "-o", "-name", "a.txt", "-print"], b"", t.path(), &[], &h);
        assert_eq!(r.out(), "./a.txt\n");
        let h = RecHost::default();
        let r = run_full(find, &["find", ".", "-name", "*.txt", "-ok", "rm", "{}", ";"], b"y\nn\n", t.path(), &[], &h);
        assert_eq!(h.runs.lock().unwrap().len(), 1);
        assert!(r.err.contains("< rm ... "));
        let r = run_in(find, &["find", ".", "-exec", "x"], b"", t.path());
        assert_eq!(r.err, "find: missing argument to '-exec'\n");
        // -delete (with a read-only file)
        t.write("del/x/y", b"1");
        t.write("del/z", b"1");
        meta::set_readonly(&t.join("del/z"), true).unwrap();
        let r = run_in(find, &["find", "del", "-delete"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert!(!t.exists("del"));
        let r = run_in(find, &["find", "sub", "-name", "sub", "-delete"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("cannot delete 'sub'"), "{}", r.err);
    }

    #[test]
    fn delete_folder_links() {
        let t = tree();
        crate::win::create_junction(&t.join("sub/jn"), &t.join(".hid")).unwrap();
        let r = run_in(find, &["find", "sub", "-delete"], b"", t.path());
        assert_eq!((r.code, r.err.as_str()), (0, ""));
        assert!(!t.join("sub").exists() && t.join(".hid/e").exists());
    }

    #[test]
    fn find_links() {
        let t = tree();
        crate::win::create_junction(&t.join("jn"), &t.join("sub")).unwrap();
        let r = run_in(find, &["find", ".", "-name", "c.txt"], b"", t.path());
        assert_eq!(lines(&r), vec!["./sub/c.txt"]);
        let r = run_in(find, &["find", "-L", ".", "-name", "c.txt"], b"", t.path());
        assert_eq!(lines(&r), vec!["./jn/c.txt", "./sub/c.txt"]);
        let r = run_in(find, &["find", ".", "-type", "l"], b"", t.path());
        assert_eq!(r.out(), "./jn\n");
        let r = run_in(find, &["find", ".", "-xtype", "d", "-name", "jn"], b"", t.path());
        assert_eq!(r.out(), "./jn\n");
        let r = run_in(find, &["find", "jn", "-maxdepth", "0", "-printf", "%y %Y\\n"], b"", t.path());
        assert_eq!(r.out(), "l d\n");
        let r = run_in(find, &["find", "-H", "jn", "-name", "c.txt"], b"", t.path());
        assert_eq!(r.out(), "jn/c.txt\n");
        crate::win::create_junction(&t.join("sub/deep/loop"), &t.join("sub")).unwrap();
        let r = run_in(find, &["find", "-L", "sub"], b"", t.path());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("File system loop detected"), "{}", r.err);
        assert!(emacs_to_bre("a+b?\\(c\\|d\\)[+?]") == "a\\+b\\?\\(c\\|d\\)[+?]");
    }
}
