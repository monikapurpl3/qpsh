//! `sed` (GNU sed 4.x compatible stream editor).

use crate::common::{open_file, parse_num, resolve, resolve_long, Arg, OUTBUF};
use qcore::{Ctx, Dev};
use qcore::crlf::TextInput;
use qregex::bytes::memchr;
use qregex::{Config, Regex, Syntax};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::PathBuf;

const P: &str = "sed";

// ---------------------------------------------------------------------------
// Program representation

#[derive(Clone, Copy, Debug)]
enum Addr {
    Line(u64),
    Last,
    /// Regex index, or None for "last regex used".
    Re(Option<usize>),
    Step(u64, u64),
    Zero,
}

#[derive(Clone, Copy, Debug)]
enum Addr2 {
    A(Addr),
    Plus(u64),
    Tilde(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dest {
    Main,
    Stdout,
    Stderr,
    File(usize),
}

enum RPart {
    Lit(Vec<u8>),
    Group(usize),
    Upper,
    Lower,
    UpOne,
    LowOne,
    End,
}

struct Subst {
    re: Option<usize>,
    repl: Vec<RPart>,
    global: bool,
    nth: u64,
    print: bool,
    /// `e`, and whether to print what is run.
    eval: Option<bool>,
    wfile: Option<Dest>,
    need_caps: bool,
    has_case: bool,
}

enum Translit {
    Ascii([u8; 256]),
    Map(Vec<(Vec<u8>, Vec<u8>)>),
}

enum K {
    Block(usize),
    EndBlock,
    Eq,
    Append(Vec<u8>),
    Insert(Vec<u8>),
    Change(Vec<u8>),
    Branch(usize),
    BranchT(usize),
    BranchTNot(usize),
    Delete,
    DeleteFirst,
    Fname,
    GetH,
    GetHAppend,
    Hold,
    HoldAppend,
    List(Option<usize>),
    Next,
    NextAppend,
    Print,
    PrintFirst,
    Quit(i32),
    QuitSilent(i32),
    ReadFile(String),
    ReadLine(String),
    Subst(Box<Subst>),
    Write(Dest),
    WriteFirst(Dest),
    Exchange,
    Translit(Box<Translit>),
    Zap,
    /// A command whose output goes first; without one the pattern space is
    /// it, and becomes its output.
    Run(Option<String>),
    Nop,
}

struct Cmd {
    a1: Option<Addr>,
    a2: Option<Addr2>,
    neg: bool,
    k: K,
}

impl Cmd {
    /// Whether an address is `$`.
    fn on_last(&self) -> bool {
        matches!(self.a1, Some(Addr::Last)) || matches!(self.a2, Some(Addr2::A(Addr::Last)))
    }
}

struct Prog {
    cmds: Vec<Cmd>,
    regexes: Vec<Regex>,
    wfiles: Vec<String>,
    quiet_hash: bool,
    /// It looks for a CR, or shows one: lines keep theirs.
    wants_cr: bool,
    /// It removes them, so files it edits have none in the end.
    drops_cr: bool,
}

const END: usize = usize::MAX;

// ---------------------------------------------------------------------------
// Parser

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    ext: bool,
    /// What ends an input line.
    delim: u8,
    regexes: Vec<Regex>,
    wfiles: Vec<String>,
    cmds: Vec<Cmd>,
    blocks: Vec<usize>,
    labels: HashMap<String, usize>,
    jumps: Vec<(usize, String)>,
    wants_cr: bool,
    drops_cr: bool,
}

type PResult<T> = Result<T, String>;


/// An escape for a character, given what follows its backslash: the
/// character and how many bytes it takes. A number without digits is its
/// letter.
fn escape(s: &[u8]) -> Option<(u8, usize)> {
    let (base, most) = match *s.first()? {
        b'a' => return Some((7, 1)),
        b'f' => return Some((12, 1)),
        b'r' => return Some((b'\r', 1)),
        b't' => return Some((b'\t', 1)),
        b'v' => return Some((11, 1)),
        b'c' => return s.get(1).map(|c| (c.to_ascii_uppercase() ^ 0x40, 2)),
        b'd' => (10, 3),
        b'o' => (8, 3),
        b'x' => (16, 2),
        _ => return None,
    };
    let digits = s[1..].iter().take(most).map_while(|c| (*c as char).to_digit(base));
    let (n, v) = digits.fold((0, 0), |(n, v), d| (n + 1, v * base + d));
    Some(if n == 0 { (s[0], 1) } else { (v as u8, 1 + n) })
}

impl Parser<'_> {
    fn err<T>(&self, msg: &str) -> PResult<T> {
        Err(format!("-e expression #1, char {}: {}", self.i.min(self.s.len()), msg))
    }

    /// About the character that comes next.
    fn err_next<T>(&mut self, msg: &str) -> PResult<T> {
        self.i += 1;
        self.err(msg)
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if c == b' ' || c == b'\t' || c == b'\r' {
                self.i += 1;
            } else {
                break;
            }
        }
    }

    fn skip_ws_nl(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_ascii_whitespace() || c == b';' {
                self.i += 1;
            } else {
                break;
            }
        }
    }

    fn number(&mut self) -> Option<u64> {
        let st = self.i;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        if st == self.i {
            return None;
        }
        parse_num(std::str::from_utf8(&self.s[st..self.i]).ok()?)
    }

    /// Read text up to an unescaped `delim` (GNU match_slash semantics). In
    /// a regex, one in brackets doesn't end it either: `s/[/]/x/`.
    fn delimited(&mut self, delim: u8, regex: bool) -> PResult<Vec<u8>> {
        let mut v = Vec::new();
        loop {
            let c = match self.peek() {
                None => return Err(String::new()),
                Some(c) => c,
            };
            self.i += 1;
            if c == delim {
                return Ok(v);
            }
            if c == b'\n' && regex {
                return Err(String::new());
            }
            if c == b'[' && regex {
                v.push(c);
                self.brackets(&mut v)?;
                continue;
            }
            if c == b'\\' {
                let d = match self.peek() {
                    None => return Err(String::new()),
                    Some(d) => d,
                };
                self.i += 1;
                if d == b'n' && regex {
                    v.push(b'\n');
                } else if d == delim && !(!regex && d == b'&') {
                    v.push(d);
                } else {
                    v.push(b'\\');
                    v.push(d);
                }
                continue;
            }
            v.push(c);
        }
    }

    /// The rest of a bracket expression, up to its `]`.
    fn brackets(&mut self, v: &mut Vec<u8>) -> PResult<()> {
        let start = v.len();
        // `[:`, `[.` or `[=`, until the same with `]`.
        let mut class = None;
        loop {
            let c = self.peek().filter(|c| *c != b'\n').ok_or_else(String::new)?;
            self.i += 1;
            if c == b'\\' && matches!(self.peek(), Some(b'n' | b'\\')) {
                if self.peek() == Some(b'n') { v.push(b'\n') } else { v.extend(b"\\\\") }
                self.i += 1;
                continue;
            }
            // First, or after ^, it is a member.
            let first = v.len() == start || v[start..] == *b"^";
            v.push(c);
            match (class, c) {
                (Some(k), b']') if v.len() > start + 2 && v[v.len() - 2] == k => class = None,
                (None, b']') if !first => return Ok(()),
                (None, b'[') => {
                    class = self.peek().filter(|n| b":.=".contains(n));
                    if let Some(k) = class {
                        self.i += 1;
                        v.push(k);
                    }
                }
                _ => {}
            }
        }
    }

    /// The escapes in a regex that stand for a character, which then is
    /// what it always is there: `s/\x5e/` is `s/^/` in GNU sed.
    fn convert_regex(r: &[u8]) -> Vec<u8> {
        let mut o = Vec::with_capacity(r.len());
        let mut i = 0;
        while i < r.len() {
            if r[i] != b'\\' || i + 1 == r.len() {
                o.push(r[i]);
                i += 1;
            } else if let Some((b, n)) = escape(&r[i + 1..]) {
                o.push(b);
                i += 1 + n;
            } else {
                o.extend(&r[i..i + 2]);
                i += 2;
            }
        }
        o
    }

    fn compile_re(&mut self, raw: &[u8], icase: bool, multi: bool) -> PResult<Option<usize>> {
        if raw.is_empty() {
            return Ok(None);
        }
        let pat = Self::convert_regex(raw);
        self.wants_cr |= pat.contains(&b'\r');
        let cfg = Config {
            syntax: if self.ext { Syntax::Extended } else { Syntax::Basic },
            icase,
            newline: multi,
            eol: self.delim,
            check_brackets: true,
            leading_repeat: qregex::LeadingRepeat::Error,
            ..Config::default()
        };
        match Regex::with_config(&[&pat], &cfg) {
            Ok(r) => {
                self.regexes.push(r);
                Ok(Some(self.regexes.len() - 1))
            }
            Err(e) => self.err(&e.msg),
        }
    }

    fn regex_addr(&mut self, delim: u8) -> PResult<Addr> {
        let raw = match self.delimited(delim, true) {
            Ok(r) => r,
            Err(_) => return self.err("unterminated address regex"),
        };
        let (mut icase, mut multi) = (false, false);
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'I') => icase = true,
                Some(b'M') => multi = true,
                _ => break,
            }
            self.i += 1;
        }
        Ok(Addr::Re(self.compile_re(&raw, icase, multi)?))
    }

    fn addr(&mut self) -> PResult<Option<Addr>> {
        match self.peek() {
            Some(b'0'..=b'9') => {
                let n = self.number().unwrap_or(0);
                if self.peek() == Some(b'~') {
                    self.i += 1;
                    let step = self.number().unwrap_or(0);
                    if step > 0 {
                        return Ok(Some(Addr::Step(n, step)));
                    }
                }
                Ok(Some(if n == 0 { Addr::Zero } else { Addr::Line(n) }))
            }
            Some(b'$') => {
                self.i += 1;
                Ok(Some(Addr::Last))
            }
            Some(b'/') => {
                self.i += 1;
                self.regex_addr(b'/').map(Some)
            }
            Some(b'\\') => {
                self.i += 1;
                match self.peek() {
                    Some(d) if d != b'\n' && d != b'\\' => {
                        self.i += 1;
                        self.regex_addr(d).map(Some)
                    }
                    _ => self.err("unexpected `,'"),
                }
            }
            _ => Ok(None),
        }
    }

    fn wdest(&mut self, name: &str) -> Dest {
        match qcore::special_dev(name) {
            Some(Dev::Stdout) => Dest::Stdout,
            Some(Dev::Stderr) => Dest::Stderr,
            _ => {
                if let Some(i) = self.wfiles.iter().position(|w| w == name) {
                    return Dest::File(i);
                }
                self.wfiles.push(name.to_string());
                Dest::File(self.wfiles.len() - 1)
            }
        }
    }

    fn rest_of_line(&mut self) -> String {
        let st = self.i;
        while let Some(c) = self.peek() {
            if c == b'\n' {
                break;
            }
            self.i += 1;
        }
        String::from_utf8_lossy(&self.s[st..self.i]).into_owned()
    }

    fn filename(&mut self) -> PResult<String> {
        self.skip_ws();
        let f = self.rest_of_line();
        if f.is_empty() {
            return self.err("missing filename in r/R/w/W commands");
        }
        Ok(f)
    }

    fn label(&mut self, colon: bool) -> String {
        self.skip_ws();
        let st = self.i;
        while let Some(c) = self.peek() {
            if c == b'\n' || c == b';' || (!colon && (c == b' ' || c == b'\t')) {
                break;
            }
            self.i += 1;
        }
        String::from_utf8_lossy(&self.s[st..self.i]).trim_end().to_string()
    }

    /// What a, i and c print, as `a\` and a newline before it, or on the
    /// command's own line.
    fn text(&mut self) -> PResult<Vec<u8>> {
        self.skip_ws();
        if self.peek().is_none() {
            return self.err("expected \\ after `a', `c' or `i'");
        }
        let mut start = self.i;
        if self.peek() == Some(b'\\') {
            self.i += 1;
            start = self.i;
            match self.peek() {
                None => return Ok(Vec::new()),
                Some(b'\n') => start += 1,
                Some(_) => {}
            }
            // The first character is text, even a backslash before the end
            // of the line.
            self.i += 1;
        }
        while let Some(c) = self.peek().filter(|c| *c != b'\n') {
            self.i += if c == b'\\' { 2 } else { 1 };
        }
        self.i = self.i.min(self.s.len());
        let raw = &self.s[start.min(self.i)..self.i];
        let mut v = Vec::with_capacity(raw.len() + 1);
        let mut i = 0;
        while i < raw.len() {
            let (b, n) = match raw[i + 1..].first() {
                Some(b'n') if raw[i] == b'\\' => (b'\n', 2),
                Some(d) if raw[i] == b'\\' => escape(&raw[i + 1..]).map_or((*d, 2), |(b, n)| (b, 1 + n)),
                None if raw[i] == b'\\' => break,
                _ => (raw[i], 1),
            };
            v.push(b);
            i += n;
        }
        v.push(b'\n');
        self.i = self.s.len().min(self.i + 1);
        Ok(v)
    }

    fn replacement(&self, raw: &[u8]) -> (Vec<RPart>, usize, bool) {
        let mut parts = Vec::new();
        let mut lit = Vec::new();
        let mut maxg = 0usize;
        let mut has_case = false;
        let mut i = 0;
        let flush = |lit: &mut Vec<u8>, parts: &mut Vec<RPart>| {
            if !lit.is_empty() {
                parts.push(RPart::Lit(std::mem::take(lit)));
            }
        };
        while i < raw.len() {
            let c = raw[i];
            i += 1;
            if c == b'&' {
                flush(&mut lit, &mut parts);
                parts.push(RPart::Group(0));
                continue;
            }
            if c != b'\\' || i >= raw.len() {
                lit.push(c);
                continue;
            }
            let d = raw[i];
            i += 1;
            match d {
                b'0'..=b'9' => {
                    flush(&mut lit, &mut parts);
                    let g = (d - b'0') as usize;
                    maxg = maxg.max(g);
                    parts.push(RPart::Group(g));
                }
                b'n' => lit.push(b'\n'),
                b'L' | b'U' | b'l' | b'u' | b'E' => {
                    flush(&mut lit, &mut parts);
                    has_case = true;
                    parts.push(match d {
                        b'L' => RPart::Lower,
                        b'U' => RPart::Upper,
                        b'l' => RPart::LowOne,
                        b'u' => RPart::UpOne,
                        _ => RPart::End,
                    });
                }
                _ => match escape(&raw[i - 1..]) {
                    Some((b, n)) => {
                        lit.push(b);
                        i += n - 1;
                    }
                    None => lit.push(d),
                },
            }
        }
        flush(&mut lit, &mut parts);
        (parts, maxg, has_case)
    }

    fn translit(&mut self) -> PResult<Translit> {
        let delim = match self.peek() {
            Some(d) if d != b'\n' && d != b'\\' => d,
            _ => return self.err("unterminated `y' command"),
        };
        self.i += 1;
        let unesc = |raw: Vec<u8>| -> Vec<u8> {
            let mut o = Vec::new();
            let mut i = 0;
            while i < raw.len() {
                if raw[i] == b'\\' && i + 1 < raw.len() {
                    let (b, n) = match raw[i + 1] {
                        b'n' => (b'\n', 1),
                        x => escape(&raw[i + 1..]).unwrap_or((x, 1)),
                    };
                    o.push(b);
                    i += 1 + n;
                } else {
                    o.push(raw[i]);
                    i += 1;
                }
            }
            o
        };
        let a = match self.delimited(delim, false) {
            Ok(v) => unesc(v),
            Err(_) => return self.err("unterminated `y' command"),
        };
        self.wants_cr |= a.contains(&b'\r');
        let b = match self.delimited(delim, false) {
            Ok(v) => unesc(v),
            Err(_) => return self.err("unterminated `y' command"),
        };
        let chars = |v: &[u8]| -> Vec<Vec<u8>> {
            let mut out = Vec::new();
            let mut i = 0;
            while i < v.len() {
                let n = qregex::char_len_at(v, i);
                out.push(v[i..i + n].to_vec());
                i += n;
            }
            out
        };
        let (ca, cb) = (chars(&a), chars(&b));
        if ca.len() != cb.len() {
            return self.err("strings for `y' command are different lengths");
        }
        if ca.iter().chain(cb.iter()).all(|c| c.len() == 1 && c[0] < 0x80) {
            let mut t = [0u8; 256];
            for (i, x) in t.iter_mut().enumerate() {
                *x = i as u8;
            }
            // Of two for the same character, the first counts.
            for (x, y) in ca.iter().zip(cb.iter()).rev() {
                t[x[0] as usize] = y[0];
            }
            Ok(Translit::Ascii(t))
        } else {
            Ok(Translit::Map(ca.into_iter().zip(cb).collect()))
        }
    }

    fn subst(&mut self) -> PResult<Subst> {
        let delim = match self.peek() {
            Some(d) if d != b'\n' && d != b'\\' => d,
            _ => return self.err("unterminated `s' command"),
        };
        self.i += 1;
        let raw = match self.delimited(delim, true) {
            Ok(r) => r,
            Err(_) => return self.err("unterminated `s' command"),
        };
        let rraw = match self.delimited(delim, false) {
            Ok(r) => r,
            Err(_) => return self.err("unterminated `s' command"),
        };
        let (mut global, mut nth, mut print, mut icase, mut multi) = (false, 0u64, false, false, false);
        let mut eval = None;
        let mut wfile = None;
        loop {
            match self.peek() {
                Some(b'g') if global => return self.err_next("multiple `g' options to `s' command"),
                Some(b'g') => global = true,
                Some(b'p') if print || eval == Some(true) => return self.err_next("multiple `p' options to `s' command"),
                Some(b'p') => print = true,
                Some(b'i') | Some(b'I') => icase = true,
                Some(b'm') | Some(b'M') => multi = true,
                // A p before it prints what is run, one after it the result.
                Some(b'e') => eval = Some(std::mem::take(&mut print)),
                Some(b'0'..=b'9') => {
                    if nth != 0 {
                        return self.err_next("multiple number options to `s' command");
                    }
                    nth = self.number().unwrap_or(0);
                    if nth == 0 {
                        return self.err("number option to `s' command may not be zero");
                    }
                    continue;
                }
                Some(b'w') => {
                    self.i += 1;
                    let f = self.filename()?;
                    wfile = Some(self.wdest(&f));
                    break;
                }
                Some(b' ' | b'\t' | b'\r') => {}
                None | Some(b'\n' | b';' | b'}' | b'#') => break,
                _ => return self.err_next("unknown option to `s'"),
            }
            self.i += 1;
        }
        // An error in the regex is reported after the command's end.
        let end = self.i;
        self.i += matches!(self.peek(), Some(b'\n' | b';')) as usize;
        let looked = std::mem::take(&mut self.wants_cr);
        let re = self.compile_re(&raw, icase, multi)?;
        // One that only removes them does without: they are gone as part of the line end.
        let removes = rraw.is_empty() && !print && wfile.is_none();
        self.drops_cr |= self.wants_cr && removes;
        self.wants_cr = looked || self.wants_cr && !removes;
        let (repl, maxg, has_case) = self.replacement(&rraw);
        if let Some(ri) = re {
            if maxg > self.regexes[ri].groups() {
                return self.err(&format!("invalid reference \\{maxg} on `s' command's RHS"));
            }
        }
        self.i = end;
        Ok(Subst {
            re,
            repl,
            global,
            nth: nth.max(1),
            print,
            eval,
            wfile,
            need_caps: maxg > 0,
            has_case,
        })
    }

    fn end_cmd(&mut self) -> PResult<()> {
        self.skip_ws();
        match self.peek() {
            None | Some(b'\n') | Some(b';') => {
                if self.peek().is_some() {
                    self.i += 1;
                }
                Ok(())
            }
            Some(b'}') | Some(b'#') => Ok(()),
            _ => self.err_next("extra characters after command"),
        }
    }

    fn parse(&mut self) -> PResult<()> {
        loop {
            self.skip_ws_nl();
            let c = match self.peek() {
                None => break,
                Some(c) => c,
            };
            if c == b'#' {
                self.rest_of_line();
                continue;
            }
            let a1 = self.addr()?;
            let mut a2 = None;
            if a1.is_some() {
                self.skip_ws();
                if self.peek() == Some(b',') {
                    self.i += 1;
                    self.skip_ws();
                    a2 = Some(match self.peek() {
                        Some(b'+') => {
                            self.i += 1;
                            Addr2::Plus(self.number().unwrap_or(0))
                        }
                        Some(b'~') => {
                            self.i += 1;
                            Addr2::Tilde(self.number().unwrap_or(0))
                        }
                        _ => match self.addr()? {
                            Some(Addr::Zero) => Addr2::A(Addr::Line(0)),
                            Some(a) => Addr2::A(a),
                            None => return self.err_next("unexpected `,'"),
                        },
                    });
                }
            }
            if matches!(a1, Some(Addr::Zero)) && !matches!(a2, Some(Addr2::A(Addr::Re(_)))) {
                return self.err_next("invalid usage of line address 0");
            }
            self.skip_ws();
            let mut neg = false;
            while self.peek() == Some(b'!') {
                if neg {
                    return self.err_next("multiple `!'s");
                }
                neg = true;
                self.i += 1;
                self.skip_ws();
            }
            let c = match self.peek() {
                None => return self.err("missing command"),
                Some(c) => c,
            };
            self.i += 1;
            let k = match c {
                b'{' => {
                    self.blocks.push(self.cmds.len());
                    self.cmds.push(Cmd { a1, a2, neg, k: K::Block(END) });
                    continue;
                }
                b'}' => {
                    if a1.is_some() {
                        return self.err("} doesn't want any addresses");
                    }
                    let open = match self.blocks.pop() {
                        Some(o) => o,
                        None => return self.err("unexpected `}'"),
                    };
                    let here = self.cmds.len();
                    self.cmds[open].k = K::Block(here + 1);
                    self.cmds.push(Cmd { a1: None, a2: None, neg: false, k: K::EndBlock });
                    self.end_cmd()?;
                    continue;
                }
                b'=' => K::Eq,
                b'a' => K::Append(self.text()?),
                b'i' => K::Insert(self.text()?),
                b'c' => K::Change(self.text()?),
                b'b' | b't' | b'T' => {
                    let l = self.label(false);
                    let idx = self.cmds.len();
                    if !l.is_empty() {
                        self.jumps.push((idx, l));
                    }
                    match c {
                        b'b' => K::Branch(END),
                        b't' => K::BranchT(END),
                        _ => K::BranchTNot(END),
                    }
                }
                b':' => {
                    if a1.is_some() {
                        return self.err(": doesn't want any addresses");
                    }
                    let l = self.label(true);
                    if l.is_empty() {
                        return self.err("\":\" lacks a label");
                    }
                    self.labels.insert(l, self.cmds.len());
                    K::Nop
                }
                b'd' => K::Delete,
                b'D' => K::DeleteFirst,
                b'F' => K::Fname,
                b'g' => K::GetH,
                b'G' => K::GetHAppend,
                b'h' => K::Hold,
                b'H' => K::HoldAppend,
                b'l' => {
                    // (It is there to show what a line has in it.)
                    self.wants_cr = true;
                    self.skip_ws();
                    K::List(self.number().map(|n| n as usize))
                }
                b'n' => K::Next,
                b'N' => K::NextAppend,
                b'p' => K::Print,
                b'P' => K::PrintFirst,
                b'q' | b'Q' => {
                    if a2.is_some() {
                        return self.err("command only uses one address");
                    }
                    self.skip_ws();
                    let code = self.number().unwrap_or(0) as i32;
                    if c == b'q' { K::Quit(code) } else { K::QuitSilent(code) }
                }
                b'r' => K::ReadFile(self.filename()?),
                b'R' => K::ReadLine(self.filename()?),
                b'w' | b'W' => {
                    let f = self.filename()?;
                    let d = self.wdest(&f);
                    if c == b'w' { K::Write(d) } else { K::WriteFirst(d) }
                }
                b's' => K::Subst(Box::new(self.subst()?)),
                b'x' => K::Exchange,
                b'y' => K::Translit(Box::new(self.translit()?)),
                b'z' => K::Zap,
                b'e' => {
                    self.skip_ws();
                    K::Run(Some(self.rest_of_line()).filter(|c| !c.is_empty()))
                }
                b'v' => {
                    self.label(false);
                    K::Nop
                }
                _ => return self.err(&format!("unknown command: `{}'", c as char)),
            };
            let is_text = matches!(k, K::Append(_) | K::Insert(_) | K::Change(_));
            self.cmds.push(Cmd { a1, a2, neg, k });
            if !is_text {
                self.end_cmd()?;
            }
        }
        if !self.blocks.is_empty() {
            return Err("-e expression #1, char 0: unmatched `{'".into());
        }
        for (idx, l) in std::mem::take(&mut self.jumps) {
            let t = match self.labels.get(&l) {
                Some(&t) => t,
                None => return Err(format!("can't find label for jump to `{l}'")),
            };
            match &mut self.cmds[idx].k {
                K::Branch(x) | K::BranchT(x) | K::BranchTNot(x) => *x = t,
                _ => {}
            }
        }
        Ok(())
    }
}

fn compile(script: &[u8], ext: bool, delim: u8) -> PResult<Prog> {
    let quiet_hash = script.starts_with(b"#n") && (script.len() == 2 || script[2] == b'\n');
    let mut p = Parser {
        s: script,
        i: 0,
        ext,
        delim,
        regexes: Vec::new(),
        wfiles: Vec::new(),
        cmds: Vec::new(),
        blocks: Vec::new(),
        labels: HashMap::new(),
        jumps: Vec::new(),
        wants_cr: false,
        drops_cr: false,
    };
    p.parse()?;
    Ok(Prog { cmds: p.cmds, regexes: p.regexes, wfiles: p.wfiles, quiet_hash, wants_cr: p.wants_cr, drops_cr: p.drops_cr })
}

// ---------------------------------------------------------------------------
// Input

struct LineReader {
    f: Option<File>,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
    eof: bool,
    text: TextInput,
}

impl LineReader {
    fn new(f: Option<File>, text: bool) -> LineReader {
        LineReader { f, buf: vec![0; OUTBUF], pos: 0, len: 0, eof: false, text: TextInput::new(text) }
    }

    /// Read one line (without delimiter) into `out`; Some(chomped) or None at EOF.
    fn read_line(&mut self, stdin: &mut dyn Read, delim: u8, out: &mut Vec<u8>) -> io::Result<Option<bool>> {
        out.clear();
        let mut any = false;
        loop {
            if self.pos < self.len {
                any = true;
                let avail = &self.buf[self.pos..self.len];
                if let Some(k) = memchr(delim, avail) {
                    out.extend_from_slice(&avail[..k]);
                    self.pos += k + 1;
                    return Ok(Some(true));
                }
                out.extend_from_slice(avail);
                self.pos = self.len;
            }
            if self.eof {
                return Ok(if any { Some(false) } else { None });
            }
            let n = loop {
                let r = match &mut self.f {
                    Some(f) => self.text.read(&mut self.buf, |d| f.read(d)),
                    None => self.text.read(&mut self.buf, |d| stdin.read(d)),
                };
                match r {
                    Ok(n) => break n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            };
            self.pos = 0;
            self.len = n;
            if n == 0 {
                self.eof = true;
            }
        }
    }
}

struct Input {
    files: Vec<String>,
    idx: usize,
    cur: Option<LineReader>,
    cur_file: usize,
    next: Option<(Vec<u8>, bool, usize)>,
    separate: bool,
    delim: u8,
    errors: bool,
    cwd: PathBuf,
    spare: Vec<u8>,
    /// CR LF is a line end.
    text: bool,
}

impl Input {
    fn open_next(&mut self, err: &mut dyn Write) -> bool {
        while self.idx < self.files.len() {
            let name = self.files[self.idx].clone();
            self.idx += 1;
            if name == "-" || matches!(qcore::special_dev(&name), Some(Dev::Stdin)) {
                self.cur = Some(LineReader::new(None, self.text));
                self.cur_file = self.idx - 1;
                return true;
            }
            if matches!(qcore::special_dev(&name), Some(Dev::Null)) {
                continue;
            }
            let p = resolve(&self.cwd, &name);
            if p.is_dir() {
                let _ = writeln!(err, "{P}: couldn't edit {name}: not a regular file");
                self.errors = true;
                continue;
            }
            match open_file(&self.cwd, &name) {
                Ok(f) => {
                    self.cur = Some(LineReader::new(Some(f), self.text));
                    self.cur_file = self.idx - 1;
                    return true;
                }
                Err(e) => {
                    let _ = writeln!(err, "{P}: can't read {name}: {}", qcore::strerror(&e));
                    self.errors = true;
                }
            }
        }
        false
    }

    fn fill(&mut self, stdin: &mut dyn Read, err: &mut dyn Write, cross: bool) -> io::Result<()> {
        while self.next.is_none() {
            if self.cur.is_none() && (!cross || !self.open_next(err)) {
                return Ok(());
            }
            let mut v = std::mem::take(&mut self.spare);
            let r = match self.cur.as_mut() {
                Some(c) => c.read_line(stdin, self.delim, &mut v),
                None => return Ok(()),
            };
            match r {
                Ok(Some(ch)) => self.next = Some((v, ch, self.cur_file)),
                Ok(None) => {
                    self.cur = None;
                    if !cross {
                        return Ok(());
                    }
                }
                Err(e) => {
                    let _ = writeln!(err, "{P}: read error on {}: {}", self.files[self.cur_file], qcore::strerror(&e));
                    self.errors = true;
                    self.cur = None;
                }
            }
        }
        Ok(())
    }

    fn next_line(&mut self, stdin: &mut dyn Read, err: &mut dyn Write) -> io::Result<Option<(Vec<u8>, bool, usize)>> {
        if self.next.is_none() {
            self.fill(stdin, err, true)?;
        }
        Ok(self.next.take())
    }
}

// ---------------------------------------------------------------------------
// Output

/// The new contents of a file that `-i` edits.
struct Edited {
    f: File,
    /// Its lines end in CR LF.
    crlf: bool,
    /// The last byte was a CR.
    cr: bool,
    out: Vec<u8>,
}

impl Write for Edited {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if !self.crlf {
            return self.f.write(data);
        }
        self.out.clear();
        let mut rest = data;
        while let Some(k) = memchr(b'\n', rest) {
            self.out.extend_from_slice(&rest[..k]);
            if k > 0 && rest[k - 1] != b'\r' || k == 0 && !self.cr {
                self.out.push(b'\r');
            }
            self.out.push(b'\n');
            self.cr = false;
            rest = &rest[k + 1..];
        }
        self.out.extend_from_slice(rest);
        if let Some(&c) = rest.last() {
            self.cr = c == b'\r';
        }
        self.f.write_all(&self.out)?;
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.f.flush()
    }
}

/// Whether every line of the file ends in CR LF. (For the others that is known after
/// the first one.)
fn all_crlf(path: &std::path::Path) -> bool {
    let Ok(mut f) = File::open(path) else { return false };
    let (mut buf, mut cr, mut any) = (vec![0; OUTBUF], false, false);
    loop {
        let n = match f.read(&mut buf) {
            Ok(0) | Err(_) => return any,
            Ok(n) => n,
        };
        let mut i = 0;
        while let Some(k) = memchr(b'\n', &buf[i..n]) {
            let at = i + k;
            if !(if at == 0 { cr } else { buf[at - 1] == b'\r' }) {
                return false;
            }
            any = true;
            i = at + 1;
        }
        cr = buf[n - 1] == b'\r';
    }
}

struct Outs<'a> {
    stdout: BufWriter<&'a mut dyn Write>,
    stdout_missing: bool,
    stderr: &'a mut dyn Write,
    inplace: Option<(BufWriter<Edited>, bool)>,
    files: Vec<Option<(BufWriter<File>, bool)>>,
    unbuffered: bool,
    host: &'a dyn qcore::Host,
}

impl Outs<'_> {
    /// What a shell command prints.
    fn output_of(&mut self, cmd: &str) -> io::Result<Vec<u8>> {
        self.flush()?;
        let mut child = self.host.popen_read(cmd)?;
        let mut out = Vec::new();
        child.read_to_end(&mut out)?;
        child.wait();
        Ok(out)
    }

    fn target(&mut self, d: Dest) -> Option<(&mut dyn Write, &mut bool)> {
        match d {
            Dest::Main => match &mut self.inplace {
                Some((w, m)) => Some((w as &mut dyn Write, m)),
                None => Some((&mut self.stdout as &mut dyn Write, &mut self.stdout_missing)),
            },
            Dest::Stdout => Some((&mut self.stdout as &mut dyn Write, &mut self.stdout_missing)),
            Dest::Stderr => None,
            Dest::File(i) => match self.files.get_mut(i) {
                Some(Some((w, m))) => Some((w as &mut dyn Write, m)),
                _ => None,
            },
        }
    }

    /// Write pattern-space-like data (newline only if `chomped`).
    fn ps(&mut self, d: Dest, data: &[u8], chomped: bool, delim: u8) -> io::Result<()> {
        // Nearly every line.
        if d == Dest::Main && chomped && !self.stdout_missing && self.inplace.is_none() {
            self.stdout.write_all(data)?;
            return self.stdout.write_all(&[delim]);
        }
        if d == Dest::Stderr {
            self.stderr.write_all(data)?;
            return self.stderr.write_all(&[delim]);
        }
        if let Some((w, missing)) = self.target(d) {
            if *missing {
                w.write_all(&[delim])?;
            }
            w.write_all(data)?;
            if chomped {
                w.write_all(&[delim])?;
                *missing = false;
            } else {
                *missing = true;
            }
        }
        Ok(())
    }

    fn text(&mut self, d: Dest, data: &[u8], delim: u8) -> io::Result<()> {
        if d == Dest::Stderr {
            return self.stderr.write_all(data);
        }
        if let Some((w, missing)) = self.target(d) {
            if *missing {
                w.write_all(&[delim])?;
                *missing = false;
            }
            w.write_all(data)?;
        }
        Ok(())
    }

    /// Lines of a command's own, the last of which ends as the input's do.
    fn lines(&mut self, text: &[u8], delim: u8) -> io::Result<()> {
        match text.split_last() {
            Some((b'\n', t)) => self.ps(Dest::Main, t, true, delim),
            _ => self.text(Dest::Main, text, delim),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stdout.flush()?;
        if let Some((w, _)) = &mut self.inplace {
            w.flush()?;
        }
        for (w, _) in self.files.iter_mut().flatten() {
            w.flush()?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Execution

/// Where a command's range of lines is.
#[derive(Clone, Copy, PartialEq)]
enum Range {
    Before,
    /// Inside, to this line where that is known.
    Until(u64),
    Over,
}

enum Queued {
    Text(Vec<u8>),
    File(String),
    Line(Vec<u8>, bool),
}

struct Exec<'p> {
    p: &'p Prog,
    quiet: bool,
    posix_last: bool,
    line_len: usize,
    delim: u8,
    ps: Vec<u8>,
    hs: Vec<u8>,
    /// Whether the pattern space's last line ended in a newline, and the
    /// hold space's.
    chomped: bool,
    hs_chomped: bool,
    /// `q` ends the last line.
    end_line: bool,
    line: u64,
    tflag: bool,
    queue: Vec<Queued>,
    ranges: Vec<Range>,
    last_re: Option<usize>,
    quit: Option<i32>,
    cur_file: usize,
    rfiles: HashMap<String, LineReader>,
    /// CR LF is a line end.
    text: bool,
    cwd: PathBuf,
    caches: Vec<Option<Box<qregex::Cache>>>,
    /// What `s` writes to, kept for the next line.
    spare: Vec<u8>,
}

fn to_upper(c: char) -> char {
    qcore::upper_char(c)
}

fn to_lower(c: char) -> char {
    qcore::lower_char(c)
}

#[derive(Clone, Copy, PartialEq)]
enum Case {
    None,
    Up,
    Low,
}

fn push_cased(out: &mut Vec<u8>, data: &[u8], persist: Case, one: &mut Case) {
    if persist == Case::None && *one == Case::None {
        out.extend_from_slice(data);
        return;
    }
    let mut i = 0;
    while i < data.len() {
        let n = qregex::char_len_at(data, i);
        let chunk = &data[i..i + n];
        let mode = if *one != Case::None { *one } else { persist };
        *one = Case::None;
        match std::str::from_utf8(chunk).ok().and_then(|s| s.chars().next()) {
            Some(c) if mode != Case::None => {
                let m = if mode == Case::Up { to_upper(c) } else { to_lower(c) };
                let mut b = [0u8; 4];
                out.extend_from_slice(m.encode_utf8(&mut b).as_bytes());
            }
            _ => out.extend_from_slice(chunk),
        }
        i += n;
    }
}

fn list_line(data: &[u8], width: usize, delim: u8) -> Vec<u8> {
    let mut o = Vec::new();
    let mut col = 0usize;
    let mut emit = |piece: &[u8], o: &mut Vec<u8>, w: usize| {
        if width > 0 && col + w > width - 1 {
            o.extend_from_slice(&[b'\\', delim]);
            col = 0;
        }
        o.extend_from_slice(piece);
        col += w;
    };
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        let esc: Option<&[u8]> = match b {
            b'\\' => Some(b"\\\\"),
            0x07 => Some(b"\\a"),
            0x08 => Some(b"\\b"),
            0x0C => Some(b"\\f"),
            b'\n' => Some(b"\\n"),
            b'\r' => Some(b"\\r"),
            b'\t' => Some(b"\\t"),
            0x0B => Some(b"\\v"),
            _ => None,
        };
        match esc {
            Some(e) => emit(e, &mut o, 2),
            None if (0x20..0x7F).contains(&b) => emit(&[b], &mut o, 1),
            None => {
                let s = format!("\\{:03o}", b);
                emit(s.as_bytes(), &mut o, 4);
            }
        }
        i += 1;
    }
    o.push(b'$');
    o.push(delim);
    o
}

enum Flow {
    /// End the cycle (autoprint unless `false`).
    EndCycle(bool),
    /// Restart the cycle without reading new input (D).
    Restart,
}

impl Exec<'_> {
    fn regex_idx(&mut self, r: Option<usize>) -> Option<usize> {
        match r {
            Some(i) => {
                self.last_re = Some(i);
                Some(i)
            }
            None => self.last_re,
        }
    }

    fn cache(&mut self, i: usize) -> &mut qregex::Cache {
        let re = &self.p.regexes[i];
        self.caches[i].get_or_insert_with(|| Box::new(re.new_cache()))
    }

    fn match_addr(&mut self, a: Addr, last: bool) -> bool {
        match a {
            Addr::Line(n) => self.line == n,
            Addr::Last => last,
            Addr::Zero => false,
            Addr::Step(f, s) => self.line >= f && (self.line - f) % s == 0,
            Addr::Re(r) => {
                match self.regex_idx(r) {
                    Some(i) => {
                        let ps = std::mem::take(&mut self.ps);
                        let p = self.p;
                        let m = p.regexes[i].is_match_with(self.cache(i), &ps);
                        self.ps = ps;
                        m
                    }
                    None => false,
                }
            }
        }
    }

    /// The start of the input, and with -s or -i of each file: line numbers,
    /// ranges (`0,/re/` is inside), what `R` reads and the hold space.
    fn start(&mut self) {
        self.line = 0;
        self.rfiles.clear();
        self.hs.clear();
        self.hs_chomped = true;
        let fresh = |c: &Cmd| if matches!(c.a1, Some(Addr::Zero)) { Range::Until(0) } else { Range::Before };
        self.ranges = self.p.cmds.iter().map(fresh).collect();
    }

    fn in_range(&mut self, ci: usize, a: Addr, b: Addr2, last: bool) -> bool {
        // One that starts at a line number does so once.
        let over = if matches!(a, Addr::Line(_) | Addr::Zero) { Range::Over } else { Range::Before };
        let line = self.line;
        // `N` can skip a line that starts or ends a range.
        let (inside, state) = match (self.ranges[ci], a, b) {
            (Range::Over, ..) => (false, over),
            (Range::Until(_), _, Addr2::A(Addr::Line(n))) => (line <= n, if line < n { Range::Until(n) } else { over }),
            (Range::Until(_), _, Addr2::A(x)) => (true, if self.match_addr(x, last) { over } else { Range::Until(0) }),
            (Range::Until(n), ..) => (true, if line < n { Range::Until(n) } else { over }),
            (Range::Before, Addr::Line(n), _) if line < n => (false, Range::Before),
            (Range::Before, Addr::Line(n), Addr2::A(Addr::Line(m))) if line > m => (line == n, over),
            (Range::Before, _, _) if !matches!(a, Addr::Line(_)) && !self.match_addr(a, last) => (false, Range::Before),
            (Range::Before, _, _) => {
                let end = match b {
                    Addr2::A(Addr::Line(n)) => n,
                    Addr2::A(Addr::Last) if last => line,
                    Addr2::A(x @ Addr::Step(..)) if self.match_addr(x, last) => line,
                    Addr2::A(_) => u64::MAX,
                    Addr2::Plus(n) => line.saturating_add(n),
                    // From a multiple of n, to the next one.
                    Addr2::Tilde(n) => line.checked_div(n).map_or(0, |k| (k + 1).saturating_mul(n)),
                };
                (true, if line < end { Range::Until(end) } else { over })
            }
        };
        self.ranges[ci] = state;
        inside
    }

    fn selected(&mut self, ci: usize, last: bool) -> bool {
        let c = &self.p.cmds[ci];
        let (a1, a2, neg) = (c.a1, c.a2, c.neg);
        let r = match (a1, a2) {
            (None, _) => true,
            (Some(a), None) => self.match_addr(a, last),
            (Some(a), Some(b)) => self.in_range(ci, a, b, last),
        };
        r != neg
    }

    fn flush_queue(&mut self, outs: &mut Outs, stdin: &mut dyn Read) -> io::Result<()> {
        for q in std::mem::take(&mut self.queue) {
            outs.text(Dest::Main, b"", self.delim)?;
            match q {
                Queued::Text(t) => outs.text(Dest::Main, &t, self.delim)?,
                Queued::Line(t, ended) => outs.ps(Dest::Main, &t, ended, self.delim)?,
                Queued::File(f) => {
                    let mut data = Vec::new();
                    if matches!(qcore::special_dev(&f), Some(Dev::Stdin)) || f == "-" {
                        let _ = stdin.read_to_end(&mut data);
                    } else if let Ok(mut fh) = open_file(&self.cwd, &f) {
                        let _ = fh.read_to_end(&mut data);
                        if self.text && !data.contains(&0) {
                            let n = qcore::crlf::squeeze(&mut data);
                            data.truncate(n);
                        }
                    }
                    if !data.is_empty() {
                        outs.text(Dest::Main, &data, self.delim)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn subst(&mut self, s: &Subst) -> bool {
        let ri = match s.re.or(self.last_re) {
            Some(i) => {
                self.last_re = Some(i);
                i
            }
            None => return false,
        };
        let p = self.p;
        let re = &p.regexes[ri];
        let mut cache = self.caches[ri].take().unwrap_or_else(|| Box::new(re.new_cache()));
        let text = &self.ps;
        let mut out = std::mem::take(&mut self.spare);
        out.clear();
        let (mut pos, mut copied, mut n) = (0usize, 0usize, 0u64);
        let mut did = false;
        let mut prev_end: Option<usize> = None;
        while pos <= text.len() {
            let groups;
            let (m, caps): (_, &[_]) = if s.need_caps {
                groups = re.captures_at_with(&mut cache, text, pos).unwrap_or_default();
                (groups.first().copied().flatten(), &groups)
            } else {
                (re.find_at_with(&mut cache, text, pos), &[])
            };
            let Some((ms, me)) = m else { break };
            if ms == me && prev_end == Some(ms) {
                if ms >= text.len() {
                    break;
                }
                pos = ms + qregex::char_len_at(text, ms);
                continue;
            }
            n += 1;
            if n >= s.nth {
                out.extend_from_slice(&text[copied..ms]);
                let (mut persist, mut one) = (Case::None, Case::None);
                for part in &s.repl {
                    match part {
                        RPart::Lit(l) => push_cased(&mut out, l, persist, &mut one),
                        RPart::Group(g) => {
                            if let Some((a, b)) = if *g == 0 { &m } else { caps.get(*g).unwrap_or(&None) } {
                                push_cased(&mut out, &text[*a..*b], persist, &mut one);
                            }
                        }
                        RPart::Upper => {
                            persist = Case::Up;
                            one = Case::None;
                        }
                        RPart::Lower => {
                            persist = Case::Low;
                            one = Case::None;
                        }
                        RPart::UpOne => one = Case::Up,
                        RPart::LowOne => one = Case::Low,
                        RPart::End => {
                            persist = Case::None;
                            one = Case::None;
                        }
                    }
                }
                let _ = s.has_case;
                copied = me;
                did = true;
                if !s.global {
                    break;
                }
            }
            prev_end = Some(me);
            if me == ms {
                if me >= text.len() {
                    break;
                }
                pos = me + qregex::char_len_at(text, me);
            } else {
                pos = me;
            }
        }
        self.caches[ri] = Some(cache);
        if did {
            out.extend_from_slice(&self.ps[copied..]);
            std::mem::swap(&mut self.ps, &mut out);
        }
        self.spare = out;
        did
    }

    fn translit(&mut self, t: &Translit) {
        match t {
            Translit::Ascii(tab) => {
                for b in self.ps.iter_mut() {
                    *b = tab[*b as usize];
                }
            }
            Translit::Map(m) => {
                let mut out = Vec::with_capacity(self.ps.len());
                let mut i = 0;
                while i < self.ps.len() {
                    let n = qregex::char_len_at(&self.ps, i);
                    let ch = &self.ps[i..i + n];
                    match m.iter().find(|(a, _)| a.as_slice() == ch) {
                        Some((_, b)) => out.extend_from_slice(b),
                        None => out.extend_from_slice(ch),
                    }
                    i += n;
                }
                self.ps = out;
            }
        }
    }

    /// Run the script on the current pattern space.
    fn run(&mut self, input: &mut Input, outs: &mut Outs, stdin: &mut dyn Read) -> io::Result<Flow> {
        let p = self.p;
        let mut pc = 0usize;
        let delim = self.delim;
        while pc < p.cmds.len() {
            // Only `$` has to know whether there is another line: looking may
            // mean waiting for it (`tail -f log | sed ...`).
            let last = p.cmds[pc].on_last() && !self.has_more(input, stdin, outs)?;
            if !self.selected(pc, last) {
                if let K::Block(end) = p.cmds[pc].k {
                    pc = end;
                } else {
                    pc += 1;
                }
                continue;
            }
            let cmd = &p.cmds[pc];
            pc += 1;
            match &cmd.k {
                K::Block(_) | K::EndBlock | K::Nop => {}
                K::Eq => outs.lines(format!("{}\n", self.line).as_bytes(), delim)?,
                K::Append(t) => self.queue.push(Queued::Text(t.clone())),
                K::Insert(t) => outs.lines(t, delim)?,
                K::Change(t) => {
                    let mid_range = cmd.a2.is_some() && !cmd.neg && matches!(self.ranges[pc - 1], Range::Until(_));
                    if !mid_range {
                        outs.lines(t, delim)?;
                    }
                    return Ok(Flow::EndCycle(false));
                }
                K::Branch(t) => {
                    pc = *t;
                }
                K::BranchT(t) => {
                    if self.tflag {
                        self.tflag = false;
                        pc = *t;
                    }
                }
                K::BranchTNot(t) => {
                    if !self.tflag {
                        pc = *t;
                    } else {
                        self.tflag = false;
                    }
                }
                K::Delete => return Ok(Flow::EndCycle(false)),
                K::DeleteFirst => match memchr(delim, &self.ps) {
                    None => return Ok(Flow::EndCycle(false)),
                    Some(k) => {
                        self.ps.drain(..=k);
                        return Ok(Flow::Restart);
                    }
                },
                K::Fname => {
                    let n = input.files.get(self.cur_file).map(|s| s.as_str()).unwrap_or("-");
                    outs.lines(format!("{n}\n").as_bytes(), delim)?
                }
                K::GetH => {
                    self.ps.clone_from(&self.hs);
                    self.chomped = self.hs_chomped;
                }
                K::GetHAppend => {
                    self.ps.push(delim);
                    self.ps.extend_from_slice(&self.hs);
                    self.chomped = self.hs_chomped;
                }
                K::Hold => {
                    self.hs.clone_from(&self.ps);
                    self.hs_chomped = self.chomped;
                }
                K::HoldAppend => {
                    self.hs.push(delim);
                    self.hs.extend_from_slice(&self.ps);
                    self.hs_chomped = self.chomped;
                }
                K::List(n) => {
                    let w = n.unwrap_or(self.line_len);
                    let s = list_line(&self.ps, w, delim);
                    outs.text(Dest::Main, &s, delim)?;
                }
                K::Next | K::NextAppend => {
                    let append = matches!(cmd.k, K::NextAppend);
                    if !append && !self.quiet {
                        outs.ps(Dest::Main, &self.ps, self.chomped, delim)?;
                    }
                    if !self.has_more(input, stdin, outs)? {
                        // GNU: at end of input, n/N autoprint and stop.
                        return Ok(Flow::EndCycle(append && !self.posix_last));
                    }
                    self.flush_queue(outs, stdin)?;
                    match input.next_line(stdin, outs.stderr)? {
                        Some((l, ch, f)) => {
                            self.line += 1;
                            self.chomped = ch;
                            self.cur_file = f;
                            if append {
                                self.ps.push(delim);
                                self.ps.extend_from_slice(&l);
                                input.spare = l;
                            } else {
                                input.spare = std::mem::replace(&mut self.ps, l);
                            }
                        }
                        None => {
                            self.quit = Some(0);
                            return Ok(Flow::EndCycle(append));
                        }
                    }
                }
                K::Print => outs.ps(Dest::Main, &self.ps, self.chomped, delim)?,
                K::PrintFirst => {
                    let end = memchr(delim, &self.ps);
                    outs.ps(Dest::Main, &self.ps[..end.unwrap_or(self.ps.len())], self.chomped || end.is_some(), delim)?;
                }
                K::Quit(code) => {
                    self.quit = Some(*code);
                    self.end_line = true;
                    return Ok(Flow::EndCycle(true));
                }
                K::QuitSilent(code) => {
                    self.quit = Some(*code);
                    self.queue.clear();
                    return Ok(Flow::EndCycle(false));
                }
                K::ReadFile(f) => self.queue.push(Queued::File(f.clone())),
                K::ReadLine(f) => {
                    let cwd = self.cwd.clone();
                    let text = self.text;
                    let rd = self.rfiles.entry(f.clone()).or_insert_with(|| {
                        if f == "-" || matches!(qcore::special_dev(f), Some(Dev::Stdin)) {
                            LineReader::new(None, text)
                        } else {
                            match open_file(&cwd, f) {
                                Ok(fh) => LineReader::new(Some(fh), text),
                                Err(_) => {
                                    let mut r = LineReader::new(None, text);
                                    r.eof = true;
                                    r
                                }
                            }
                        }
                    });
                    let mut l = Vec::new();
                    if let Ok(Some(ended)) = rd.read_line(stdin, delim, &mut l) {
                        self.queue.push(Queued::Line(l, ended));
                    }
                }
                K::Subst(s) => {
                    if self.subst(s) {
                        self.tflag = true;
                        if let Some(show) = s.eval {
                            if show {
                                outs.ps(Dest::Main, &self.ps, self.chomped, delim)?;
                            }
                            self.run_line(outs)?;
                        }
                        if s.print {
                            outs.ps(Dest::Main, &self.ps, self.chomped, delim)?;
                        }
                        if let Some(d) = s.wfile {
                            outs.ps(d, &self.ps, self.chomped, delim)?;
                        }
                    }
                }
                K::Write(d) => outs.ps(*d, &self.ps, self.chomped, delim)?,
                K::WriteFirst(d) => {
                    let end = memchr(delim, &self.ps);
                    outs.ps(*d, &self.ps[..end.unwrap_or(self.ps.len())], self.chomped || end.is_some(), delim)?;
                }
                K::Exchange => {
                    std::mem::swap(&mut self.ps, &mut self.hs);
                    std::mem::swap(&mut self.chomped, &mut self.hs_chomped);
                }
                K::Translit(t) => self.translit(t),
                K::Zap => self.ps.clear(),
                K::Run(None) => {
                    self.run_line(outs)?;
                    self.chomped = true;
                }
                K::Run(Some(c)) => {
                    let out = outs.output_of(c)?;
                    outs.text(Dest::Main, &out, delim)?;
                }
            }
        }
        Ok(Flow::EndCycle(true))
    }

    /// The pattern space is a command: its output takes its place.
    fn run_line(&mut self, outs: &mut Outs) -> io::Result<()> {
        self.ps = outs.output_of(&String::from_utf8_lossy(&self.ps))?;
        if self.ps.last() == Some(&self.delim) {
            self.ps.pop();
        }
        Ok(())
    }

    fn has_more(&mut self, input: &mut Input, stdin: &mut dyn Read, outs: &mut Outs) -> io::Result<bool> {
        input.fill(stdin, outs.stderr, !input.separate)?;
        Ok(input.next.is_some())
    }

    /// Process all input. Returns the exit code from q/Q if any.
    fn process(&mut self, input: &mut Input, outs: &mut Outs, stdin: &mut dyn Read) -> io::Result<Option<i32>> {
        let mut restart = false;
        loop {
            if qcore::interrupted() {
                return Ok(Some(130));
            }
            if !restart {
                let prev_file = self.cur_file;
                match input.next_line(stdin, outs.stderr)? {
                    Some((l, ch, f)) => {
                        if input.separate && f != prev_file && self.line > 0 {
                            self.start();
                        }
                        input.spare = std::mem::replace(&mut self.ps, l);
                        self.chomped = ch;
                        self.cur_file = f;
                        self.line += 1;
                        self.tflag = false;
                    }
                    None => return Ok(None),
                }
            }
            restart = false;
            let flow = self.run(input, outs, stdin)?;
            match flow {
                Flow::EndCycle(print) => {
                    if print && !self.quiet {
                        outs.ps(Dest::Main, &self.ps, self.chomped, self.delim)?;
                    }
                }
                Flow::Restart => {
                    restart = true;
                }
            }
            if self.end_line {
                outs.text(Dest::Main, b"", self.delim)?;
            }
            // What `a` and `r` add waits for a line to be read.
            if !restart && !self.queue.is_empty() {
                self.flush_queue(outs, stdin)?;
            }
            if outs.unbuffered {
                outs.flush()?;
            }
            if let Some(q) = self.quit {
                return Ok(Some(q));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Entry point

const LONG: &[(&str, Arg)] = &[
    ("quiet", Arg::No),
    ("silent", Arg::No),
    ("expression", Arg::Req),
    ("file", Arg::Req),
    ("regexp-extended", Arg::No),
    ("in-place", Arg::Opt),
    ("separate", Arg::No),
    ("null-data", Arg::No),
    ("zero-terminated", Arg::No),
    ("unbuffered", Arg::No),
    ("posix", Arg::No),
    ("debug", Arg::No),
    ("line-length", Arg::Req),
    ("follow-symlinks", Arg::No),
    ("binary", Arg::No),
    ("sandbox", Arg::No),
    ("help", Arg::No),
    ("version", Arg::No),
];

fn usage(ctx: &mut Ctx, msg: &str) -> i32 {
    let _ = writeln!(ctx.stderr, "{P}: {msg}\nUsage: sed [OPTION]... {{script-only-if-no-other-script}} [input-file]...");
    1
}

/// A script from a file, which Windows editors begin with a byte order mark and end
/// lines in CR LF.
fn script_text(mut d: Vec<u8>) -> Vec<u8> {
    let n = qcore::crlf::squeeze(&mut d);
    d.truncate(n);
    if d.starts_with(b"\xEF\xBB\xBF") {
        d.drain(..3);
    }
    if d.last() == Some(&b'\n') {
        d.pop();
    }
    d
}

pub fn sed_main(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut quiet = false;
    let mut script: Vec<u8> = Vec::new();
    let mut have_script = false;
    let mut ext = false;
    let mut inplace: Option<String> = None;
    let mut separate = false;
    let mut delim = b'\n';
    let mut unbuffered = false;
    let mut posix = false;
    let mut line_len = 70usize;
    let mut files: Vec<String> = Vec::new();
    let mut text = true;
    let add_script = |script: &mut Vec<u8>, s: &[u8]| {
        if !script.is_empty() {
            script.push(b'\n');
        }
        script.extend_from_slice(s);
    };
    let mut i = 1;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if a == "--" {
            files.extend(args[i..].iter().cloned());
            break;
        }
        if let Some(long) = a.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (long, None),
            };
            let (name, kind) = match resolve_long(name, LONG) {
                Ok(x) => x,
                Err(e) => return usage(ctx, &e),
            };
            let val = match kind {
                Arg::No => None,
                Arg::Opt => inline,
                Arg::Req => match inline {
                    Some(v) => Some(v),
                    None if i < args.len() => {
                        i += 1;
                        Some(args[i - 1].clone())
                    }
                    None => return usage(ctx, &format!("option '--{name}' requires an argument")),
                },
            };
            match name {
                "quiet" | "silent" => quiet = true,
                "expression" => {
                    add_script(&mut script, &qcore::bytes::into_raw(val.unwrap_or_default()));
                    have_script = true;
                }
                "file" => {
                    let f = val.unwrap_or_default();
                    match crate::common::read_operand(ctx, &f) {
                        Ok(d) => {
                            add_script(&mut script, &script_text(d));
                            have_script = true;
                        }
                        Err(e) => {
                            let _ = writeln!(ctx.stderr, "{P}: couldn't open file {f}: {}", qcore::strerror(&e));
                            return 1;
                        }
                    }
                }
                "regexp-extended" => ext = true,
                "in-place" => {
                    inplace = Some(val.unwrap_or_default());
                    separate = true;
                }
                "separate" => separate = true,
                "null-data" | "zero-terminated" => delim = 0,
                "unbuffered" => unbuffered = true,
                "posix" => posix = true,
                "binary" => text = false,
                "line-length" => match val.as_deref().and_then(parse_num) {
                    Some(n) => line_len = n as usize,
                    None => return usage(ctx, "invalid line length"),
                },
                "help" => {
                    let _ = writeln!(ctx.stdout, "Usage: sed [OPTION]... {{script-only-if-no-other-script}} [input-file]...\n  -n -e SCRIPT -f FILE -E/-r -i[SUFFIX] -s -z -u -l N --posix --debug");
                    return 0;
                }
                "version" => {
                    let _ = writeln!(ctx.stdout, "sed (qpsh qtext) 4.9");
                    return 0;
                }
                _ => {}
            }
            continue;
        }
        if a.len() > 1 && a.starts_with('-') {
            let b = a.as_bytes();
            let mut j = 1;
            while j < b.len() {
                let c = b[j];
                j += 1;
                match c {
                    b'n' => quiet = true,
                    b'r' | b'E' => ext = true,
                    b's' => separate = true,
                    b'z' => delim = 0,
                    b'u' => unbuffered = true,
                    b'b' => text = false,
                    b'i' => {
                        inplace = Some(String::from_utf8_lossy(&b[j..]).into_owned());
                        separate = true;
                        j = b.len();
                    }
                    b'e' | b'f' | b'l' => {
                        let v = if j < b.len() {
                            let v = String::from_utf8_lossy(&b[j..]).into_owned();
                            j = b.len();
                            v
                        } else if i < args.len() {
                            i += 1;
                            args[i - 1].clone()
                        } else {
                            return usage(ctx, &format!("option requires an argument -- '{}'", c as char));
                        };
                        match c {
                            b'e' => {
                                add_script(&mut script, &qcore::bytes::raw(&v));
                                have_script = true;
                            }
                            b'f' => match crate::common::read_operand(ctx, &v) {
                                Ok(d) => {
                                    add_script(&mut script, &script_text(d));
                                    have_script = true;
                                }
                                Err(e) => {
                                    let _ = writeln!(ctx.stderr, "{P}: couldn't open file {v}: {}", qcore::strerror(&e));
                                    return 1;
                                }
                            },
                            _ => match parse_num(&v) {
                                Some(n) => line_len = n as usize,
                                None => return usage(ctx, "invalid line length"),
                            },
                        }
                    }
                    _ => return usage(ctx, &format!("invalid option -- '{}'", c as char)),
                }
            }
            continue;
        }
        files.push(a.clone());
    }
    if !have_script {
        if files.is_empty() {
            return usage(ctx, "no script specified");
        }
        let s = files.remove(0);
        script = qcore::bytes::into_raw(s);
    }
    let prog = match compile(&script, ext, delim) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(ctx.stderr, "{P}: {e}");
            return if e.starts_with("can't find label") { 4 } else { 1 };
        }
    };
    if prog.quiet_hash {
        quiet = true;
    }
    text &= !prog.wants_cr && !qcore::crlf::keep_cr(|k| ctx.var(k).map(|v| v.to_string()));
    if files.is_empty() {
        if inplace.is_some() {
            let _ = writeln!(ctx.stderr, "{P}: no input files");
            return 1;
        }
        files.push("-".to_string());
    }
    // Open w files.
    let cwd = ctx.cwd.to_path_buf();
    let mut wf = Vec::new();
    for name in &prog.wfiles {
        match qcore::create_file(&resolve(&cwd, name), false) {
            Ok(f) => wf.push(Some((BufWriter::new(f), false))),
            Err(e) => {
                let _ = writeln!(ctx.stderr, "{P}: couldn't open file {name}: {}", qcore::strerror(&e));
                return 4;
            }
        }
    }
    let mut ex = Exec {
        p: &prog,
        quiet,
        posix_last: posix,
        line_len,
        delim,
        ps: Vec::new(),
        hs: Vec::new(),
        chomped: true,
        hs_chomped: true,
        end_line: false,
        line: 0,
        tflag: false,
        queue: Vec::new(),
        ranges: Vec::new(),
        last_re: None,
        quit: None,
        cur_file: 0,
        rfiles: HashMap::new(),
        text,
        cwd: cwd.clone(),
        caches: (0..prog.regexes.len()).map(|_| None).collect(),
        spare: Vec::new(),
    };
    ex.start();
    let size = ctx.out_buffer(OUTBUF);
    let stdin: &mut dyn Read = &mut *ctx.stdin;
    let mut outs = Outs {
        stdout: BufWriter::with_capacity(size, &mut *ctx.stdout),
        stdout_missing: false,
        stderr: &mut *ctx.stderr,
        inplace: None,
        files: wf,
        unbuffered,
        host: ctx.host,
    };
    let mut status = 0;
    let mut errors = false;
    let result: io::Result<()> = (|| {
        match &inplace {
            None => {
                let mut input = Input { files: files.clone(), idx: 0, cur: None, cur_file: 0, next: None, separate, delim, errors: false, cwd: cwd.clone(), spare: Vec::new(), text };
                if let Some(q) = ex.process(&mut input, &mut outs, stdin)? {
                    status = q;
                }
                errors |= input.errors;
            }
            Some(suffix) => {
                for f in &files {
                    if f == "-" {
                        let _ = writeln!(outs.stderr, "{P}: couldn't edit -: not a regular file");
                        errors = true;
                        continue;
                    }
                    let path = resolve(&cwd, f);
                    if !path.is_file() {
                        let _ = if path.exists() {
                            writeln!(outs.stderr, "{P}: couldn't edit {f}: not a regular file")
                        } else {
                            writeln!(outs.stderr, "{P}: can't read {f}: No such file or directory")
                        };
                        errors = true;
                        continue;
                    }
                    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| cwd.clone());
                    let base = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    let tmp = dir.join(format!(".sed{}_{}.tmp", std::process::id(), base));
                    let tf = match File::create(&tmp) {
                        Ok(t) => t,
                        Err(e) => {
                            let _ = writeln!(outs.stderr, "{P}: couldn't open temporary file {}: {}", qcore::display_path(&tmp), qcore::strerror(&e));
                            errors = true;
                            continue;
                        }
                    };
                    // A file keeps the line ends it has.
                    let crlf = text && !prog.drops_cr && all_crlf(&path);
                    outs.inplace = Some((BufWriter::with_capacity(OUTBUF, Edited { f: tf, crlf, cr: false, out: Vec::new() }), false));
                    ex.start();
                    let mut input = Input { files: vec![f.clone()], idx: 0, cur: None, cur_file: 0, next: None, separate: true, delim, errors: false, cwd: cwd.clone(), spare: Vec::new(), text };
                    let q = ex.process(&mut input, &mut outs, stdin);
                    let (mut w, _) = outs.inplace.take().unwrap_or_else(|| unreachable!());
                    w.flush()?;
                    drop(w);
                    let q = match q {
                        Ok(q) => q,
                        Err(e) => {
                            let _ = std::fs::remove_file(&tmp);
                            return Err(e);
                        }
                    };
                    if !suffix.is_empty() {
                        let bname = if suffix.contains('*') { suffix.replace('*', &base) } else { format!("{base}{suffix}") };
                        let bpath = if bname.contains('/') || bname.contains('\\') { resolve(&dir, &bname) } else { dir.join(&bname) };
                        let _ = std::fs::remove_file(&bpath);
                        if let Err(e) = std::fs::rename(&path, &bpath) {
                            let _ = writeln!(outs.stderr, "{P}: cannot rename {f}: {}", qcore::strerror(&e));
                        }
                    }
                    if let Err(e) = std::fs::rename(&tmp, &path) {
                        let _ = writeln!(outs.stderr, "{P}: cannot rename {}: {}", qcore::display_path(&tmp), qcore::strerror(&e));
                        let _ = std::fs::remove_file(&tmp);
                        errors = true;
                    }
                    errors |= input.errors;
                    if let Some(q) = q {
                        status = q;
                        break;
                    }
                }
            }
        }
        outs.flush()
    })();
    if let Err(e) = result {
        if !qcore::is_broken_pipe(&e) {
            let _ = writeln!(outs.stderr, "{P}: couldn't write: {}", qcore::strerror(&e));
            return 4;
        }
    }
    if status == 0 && errors {
        status = 2;
    }
    status
}
