//! `sed` (GNU sed 4.x compatible stream editor).

use crate::common::{open_file, parse_num, resolve, resolve_long, Arg, OUTBUF};
use qcore::{Ctx, Dev};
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
    print: u8,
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
    Nop,
}

struct Cmd {
    a1: Option<Addr>,
    a2: Option<Addr2>,
    neg: bool,
    k: K,
}

struct Prog {
    cmds: Vec<Cmd>,
    regexes: Vec<Regex>,
    wfiles: Vec<String>,
    quiet_hash: bool,
}

const END: usize = usize::MAX;

// ---------------------------------------------------------------------------
// Parser

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    ext: bool,
    regexes: Vec<Regex>,
    wfiles: Vec<String>,
    cmds: Vec<Cmd>,
    blocks: Vec<usize>,
    labels: HashMap<String, usize>,
    jumps: Vec<(usize, String)>,
}

type PResult<T> = Result<T, String>;

fn hexval(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

impl Parser<'_> {
    fn err<T>(&self, msg: &str) -> PResult<T> {
        Err(format!("-e expression #1, char {}: {}", self.i.min(self.s.len()), msg))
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

    /// Read text up to an unescaped `delim` (GNU match_slash semantics).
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

    /// Convert GNU sed escapes (`\dNNN \oNNN \xHH \cX`) in a regex.
    fn convert_regex(&self, r: &[u8]) -> Vec<u8> {
        let special: &[u8] = if self.ext { b".[]*^$\\+?(){}|" } else { b".[]*^$\\" };
        let mut o = Vec::with_capacity(r.len());
        let mut i = 0;
        while i < r.len() {
            if r[i] == b'\\' && i + 1 < r.len() {
                let d = r[i + 1];
                let mut val: Option<(u8, usize)> = None;
                match d {
                    b'x' => {
                        let mut v = 0u32;
                        let mut k = 0;
                        while k < 2 && i + 2 + k < r.len() {
                            match hexval(r[i + 2 + k]) {
                                Some(h) => v = v * 16 + h as u32,
                                None => break,
                            }
                            k += 1;
                        }
                        if k > 0 {
                            val = Some((v as u8, 2 + k));
                        }
                    }
                    b'd' | b'o' => {
                        let (base, maxd) = if d == b'd' { (10u32, 3) } else { (8u32, 3) };
                        let mut v = 0u32;
                        let mut k = 0;
                        while k < maxd && i + 2 + k < r.len() && (r[i + 2 + k] as char).is_digit(base) {
                            v = v * base + (r[i + 2 + k] - b'0') as u32;
                            k += 1;
                        }
                        if k > 0 {
                            val = Some((v as u8, 2 + k));
                        }
                    }
                    b'c' if i + 2 < r.len() => {
                        val = Some((r[i + 2].to_ascii_uppercase() ^ 0x40, 3));
                    }
                    _ => {}
                }
                if let Some((b, adv)) = val {
                    if special.contains(&b) {
                        o.push(b'\\');
                    }
                    o.push(b);
                    i += adv;
                    continue;
                }
                o.push(b'\\');
                o.push(d);
                i += 2;
                continue;
            }
            o.push(r[i]);
            i += 1;
        }
        o
    }

    fn compile_re(&mut self, raw: &[u8], icase: bool, multi: bool) -> PResult<Option<usize>> {
        if raw.is_empty() {
            return Ok(None);
        }
        let pat = self.convert_regex(raw);
        let cfg = Config {
            syntax: if self.ext { Syntax::Extended } else { Syntax::Basic },
            icase,
            newline: multi,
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
                    return Ok(Some(Addr::Step(n, step)));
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

    /// Text argument of a/i/c (both `a\` NL text and GNU one-liner forms).
    fn text(&mut self) -> PResult<Vec<u8>> {
        self.skip_ws();
        let mut v = Vec::new();
        if self.peek() == Some(b'\\') {
            self.i += 1;
            if self.peek() == Some(b'\n') {
                self.i += 1;
            }
        }
        if self.i >= self.s.len() {
            return self.err("expected \\ after `a', `c' or `i'");
        }
        while let Some(c) = self.peek() {
            self.i += 1;
            if c == b'\\' {
                match self.peek() {
                    None => break,
                    Some(d) => {
                        self.i += 1;
                        v.push(d);
                    }
                }
                continue;
            }
            if c == b'\n' {
                break;
            }
            v.push(c);
        }
        v.push(b'\n');
        Ok(v)
    }

    fn replacement(&self, raw: &[u8], delim: u8) -> (Vec<RPart>, usize, bool) {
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
                b't' => lit.push(b'\t'),
                b'r' => lit.push(b'\r'),
                b'f' => lit.push(0x0C),
                b'v' => lit.push(0x0B),
                b'a' => lit.push(0x07),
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
                b'x' => {
                    let mut v = 0u32;
                    let mut k = 0;
                    while k < 2 && i < raw.len() {
                        match hexval(raw[i]) {
                            Some(h) => v = v * 16 + h as u32,
                            None => break,
                        }
                        i += 1;
                        k += 1;
                    }
                    if k == 0 { lit.push(b'x') } else { lit.push(v as u8) }
                }
                b'c' if i < raw.len() => {
                    lit.push(raw[i].to_ascii_uppercase() ^ 0x40);
                    i += 1;
                }
                _ => {
                    let _ = delim;
                    lit.push(d);
                }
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
                    o.push(match raw[i + 1] {
                        b'n' => b'\n',
                        b't' => b'\t',
                        b'r' => b'\r',
                        x => x,
                    });
                    i += 2;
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
            for (x, y) in ca.iter().zip(cb.iter()) {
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
        let (mut global, mut nth, mut print, mut icase, mut multi) = (false, 0u64, 0u8, false, false);
        let mut wfile = None;
        loop {
            match self.peek() {
                Some(b'g') => global = true,
                Some(b'p') => print += 1,
                Some(b'i') | Some(b'I') => icase = true,
                Some(b'm') | Some(b'M') => multi = true,
                Some(b'e') => return self.err("the `e' flag is not supported"),
                Some(b'0'..=b'9') => {
                    if nth != 0 {
                        return self.err("multiple number options to `s' command");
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
                _ => break,
            }
            self.i += 1;
        }
        let re = self.compile_re(&raw, icase, multi)?;
        let (repl, maxg, has_case) = self.replacement(&rraw, delim);
        if let Some(ri) = re {
            if maxg > self.regexes[ri].groups() {
                return self.err(&format!("invalid reference \\{maxg} on `s' command's RHS"));
            }
        }
        Ok(Subst {
            re,
            repl,
            global,
            nth: nth.max(1),
            print,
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
            _ => self.err("extra characters after command"),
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
                            Some(Addr::Zero) => return self.err("invalid usage of line address 0"),
                            Some(a) => Addr2::A(a),
                            None => return self.err("unexpected `,'"),
                        },
                    });
                }
            }
            if matches!(a1, Some(Addr::Zero)) && !matches!(a2, Some(Addr2::A(Addr::Re(_)))) {
                return self.err("invalid usage of line address 0");
            }
            self.skip_ws();
            let mut neg = false;
            while self.peek() == Some(b'!') {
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
                    self.skip_ws();
                    K::List(self.number().map(|n| n as usize))
                }
                b'n' => K::Next,
                b'N' => K::NextAppend,
                b'p' => K::Print,
                b'P' => K::PrintFirst,
                b'q' | b'Q' => {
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
                b'e' => return self.err("the `e' command is not supported"),
                b'v' => {
                    self.label(false);
                    K::Nop
                }
                _ => {
                    self.i -= 1;
                    return self.err(&format!("unknown command: `{}'", c as char));
                }
            };
            let is_text = matches!(k, K::Append(_) | K::Insert(_) | K::Change(_));
            self.cmds.push(Cmd { a1, a2, neg, k });
            if !is_text {
                self.end_cmd()?;
            }
        }
        if !self.blocks.is_empty() {
            return self.err("unmatched `{'");
        }
        for (idx, l) in std::mem::take(&mut self.jumps) {
            let t = match self.labels.get(&l) {
                Some(&t) => t,
                None => return Err(format!("-e expression #1, char 0: can't find label for jump to `{l}'")),
            };
            match &mut self.cmds[idx].k {
                K::Branch(x) | K::BranchT(x) | K::BranchTNot(x) => *x = t,
                _ => {}
            }
        }
        Ok(())
    }
}

fn compile(script: &[u8], ext: bool) -> PResult<Prog> {
    let quiet_hash = script.starts_with(b"#n") && (script.len() == 2 || script[2] == b'\n');
    let mut p = Parser {
        s: script,
        i: 0,
        ext,
        regexes: Vec::new(),
        wfiles: Vec::new(),
        cmds: Vec::new(),
        blocks: Vec::new(),
        labels: HashMap::new(),
        jumps: Vec::new(),
    };
    p.parse()?;
    Ok(Prog { cmds: p.cmds, regexes: p.regexes, wfiles: p.wfiles, quiet_hash })
}

// ---------------------------------------------------------------------------
// Input

struct LineReader {
    f: Option<File>,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
    eof: bool,
}

impl LineReader {
    fn new(f: Option<File>) -> LineReader {
        LineReader { f, buf: vec![0; OUTBUF], pos: 0, len: 0, eof: false }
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
                    Some(f) => f.read(&mut self.buf),
                    None => stdin.read(&mut self.buf),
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
}

impl Input {
    fn open_next(&mut self, err: &mut dyn Write) -> bool {
        while self.idx < self.files.len() {
            let name = self.files[self.idx].clone();
            self.idx += 1;
            if name == "-" || matches!(qcore::special_dev(&name), Some(Dev::Stdin)) {
                self.cur = Some(LineReader::new(None));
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
                    self.cur = Some(LineReader::new(Some(f)));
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
        let l = match self.next.take() {
            Some(l) => l,
            None => return Ok(None),
        };
        self.fill(stdin, err, !self.separate)?;
        Ok(Some(l))
    }
}

// ---------------------------------------------------------------------------
// Output

struct Outs<'a> {
    stdout: BufWriter<&'a mut dyn Write>,
    stdout_missing: bool,
    stderr: &'a mut dyn Write,
    inplace: Option<(BufWriter<File>, bool)>,
    files: Vec<Option<(BufWriter<File>, bool)>>,
    unbuffered: bool,
}

impl Outs<'_> {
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

#[derive(Clone, Copy, Default)]
struct RangeSt {
    active: bool,
    end_line: u64,
}

enum Queued {
    Text(Vec<u8>),
    File(String),
    Line(Vec<u8>),
}

struct Exec<'p> {
    p: &'p Prog,
    quiet: bool,
    posix_last: bool,
    line_len: usize,
    delim: u8,
    ps: Vec<u8>,
    hs: Vec<u8>,
    chomped: bool,
    line: u64,
    tflag: bool,
    queue: Vec<Queued>,
    ranges: Vec<RangeSt>,
    last_re: Option<usize>,
    quit: Option<i32>,
    cur_file: usize,
    rfiles: HashMap<String, LineReader>,
    cwd: PathBuf,
    caches: Vec<Option<qregex::Cache>>,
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
        if width > 1 && col + w > width - 1 {
            o.extend_from_slice(b"\\\n");
            col = 0;
        }
        o.extend_from_slice(piece);
        col += w;
    };
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        let n = qregex::char_len_at(data, i);
        if n > 1 && std::str::from_utf8(&data[i..i + n]).is_ok() {
            emit(&data[i..i + n], &mut o, 1);
            i += n;
            continue;
        }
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
        self.caches[i].get_or_insert_with(|| re.new_cache())
    }

    fn match_addr(&mut self, a: Addr, last: bool) -> bool {
        match a {
            Addr::Line(n) => self.line == n,
            Addr::Last => last,
            Addr::Zero => false,
            Addr::Step(f, s) => {
                if s == 0 {
                    self.line == f
                } else {
                    self.line >= f && (self.line - f) % s == 0
                }
            }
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

    fn selected(&mut self, ci: usize, last: bool) -> bool {
        let c = &self.p.cmds[ci];
        let (a1, a2, neg) = (c.a1, c.a2, c.neg);
        let r = match (a1, a2) {
            (None, _) => true,
            (Some(a), None) => self.match_addr(a, last),
            (Some(a), Some(b)) => {
                let st = self.ranges[ci];
                if st.active {
                    let end = match b {
                        Addr2::A(Addr::Line(n)) => self.line >= n,
                        Addr2::A(x) => self.match_addr(x, last),
                        Addr2::Plus(_) => self.line >= st.end_line,
                        Addr2::Tilde(n) => n == 0 || self.line % n == 0,
                    };
                    if end {
                        self.ranges[ci].active = false;
                    }
                    true
                } else {
                    let start = match a {
                        Addr::Zero => self.line == 1 || self.ranges[ci].end_line == u64::MAX,
                        _ => self.match_addr(a, last),
                    };
                    if !start {
                        false
                    } else {
                        let mut active = true;
                        let mut end_line = 0;
                        match b {
                            Addr2::A(Addr::Line(n)) => active = n > self.line,
                            Addr2::A(Addr::Re(_)) if matches!(a, Addr::Zero) => {
                                // 0,/re/: the regex may end the range on line 1.
                                let x = if let Addr2::A(x) = b { x } else { Addr::Zero };
                                active = !self.match_addr(x, last);
                            }
                            Addr2::A(Addr::Last) => active = !last,
                            Addr2::A(_) => {}
                            Addr2::Plus(n) => {
                                end_line = self.line.saturating_add(n);
                                active = n > 0;
                            }
                            Addr2::Tilde(n) => active = n > 0 && self.line % n != 0,
                        }
                        self.ranges[ci] = RangeSt { active, end_line };
                        true
                    }
                }
            }
        };
        r != neg
    }

    fn flush_queue(&mut self, outs: &mut Outs, stdin: &mut dyn Read) -> io::Result<()> {
        for q in std::mem::take(&mut self.queue) {
            match q {
                Queued::Text(t) => outs.text(Dest::Main, &t, self.delim)?,
                Queued::Line(t) => outs.text(Dest::Main, &t, self.delim)?,
                Queued::File(f) => {
                    let mut data = Vec::new();
                    if matches!(qcore::special_dev(&f), Some(Dev::Stdin)) || f == "-" {
                        let _ = stdin.read_to_end(&mut data);
                    } else if let Ok(mut fh) = open_file(&self.cwd, &f) {
                        let _ = fh.read_to_end(&mut data);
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
        let mut cache = self.caches[ri].take().unwrap_or_else(|| re.new_cache());
        let text = &self.ps;
        let mut out: Vec<u8> = Vec::new();
        let (mut pos, mut copied, mut n) = (0usize, 0usize, 0u64);
        let mut did = false;
        let mut prev_end: Option<usize> = None;
        while pos <= text.len() {
            let caps = if s.need_caps {
                re.captures_at_with(&mut cache, text, pos)
            } else {
                re.find_at_with(&mut cache, text, pos).map(|m| vec![Some(m)])
            };
            let caps = match caps {
                Some(c) => c,
                None => break,
            };
            let (ms, me) = match caps[0] {
                Some(m) => m,
                None => break,
            };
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
                            if let Some(Some((a, b))) = caps.get(*g) {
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
            self.ps = out;
        }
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
            let last = input.next.is_none();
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
                K::Eq => outs.text(Dest::Main, format!("{}\n", self.line).as_bytes(), delim)?,
                K::Append(t) => self.queue.push(Queued::Text(t.clone())),
                K::Insert(t) => outs.text(Dest::Main, t, delim)?,
                K::Change(t) => {
                    let mid_range = cmd.a2.is_some() && !cmd.neg && self.ranges[pc - 1].active;
                    if !mid_range {
                        outs.text(Dest::Main, t, delim)?;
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
                K::DeleteFirst => match memchr(b'\n', &self.ps) {
                    None => return Ok(Flow::EndCycle(false)),
                    Some(k) => {
                        self.ps.drain(..=k);
                        return Ok(Flow::Restart);
                    }
                },
                K::Fname => {
                    let n = input.files.get(self.cur_file).map(|s| s.as_str()).unwrap_or("-");
                    outs.text(Dest::Main, format!("{n}\n").as_bytes(), delim)?
                }
                K::GetH => self.ps = self.hs.clone(),
                K::GetHAppend => {
                    self.ps.push(b'\n');
                    let h = self.hs.clone();
                    self.ps.extend_from_slice(&h);
                }
                K::Hold => self.hs = self.ps.clone(),
                K::HoldAppend => {
                    self.hs.push(b'\n');
                    self.hs.extend_from_slice(&self.ps);
                }
                K::List(n) => {
                    let w = n.unwrap_or(self.line_len);
                    let s = list_line(&self.ps, w, delim);
                    outs.text(Dest::Main, &s, delim)?;
                }
                K::Next | K::NextAppend => {
                    let append = matches!(cmd.k, K::NextAppend);
                    if !self.has_more(input, stdin, outs)? {
                        // GNU: at end of input, n/N autoprint and stop.
                        return Ok(Flow::EndCycle(!(append && self.posix_last)));
                    }
                    if !append && !self.quiet {
                        outs.ps(Dest::Main, &self.ps, self.chomped, delim)?;
                    }
                    self.flush_queue(outs, stdin)?;
                    match input.next_line(stdin, outs.stderr)? {
                        Some((l, ch, f)) => {
                            self.line += 1;
                            self.chomped = ch;
                            self.cur_file = f;
                            if append {
                                self.ps.push(b'\n');
                                self.ps.extend_from_slice(&l);
                            } else {
                                self.ps = l;
                            }
                        }
                        None => {
                            self.quit = Some(0);
                            return Ok(Flow::EndCycle(append));
                        }
                    }
                }
                K::Print => outs.ps(Dest::Main, &self.ps, true, delim)?,
                K::PrintFirst => {
                    let end = memchr(b'\n', &self.ps).unwrap_or(self.ps.len());
                    outs.ps(Dest::Main, &self.ps[..end], true, delim)?;
                }
                K::Quit(code) => {
                    self.quit = Some(*code);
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
                    let rd = self.rfiles.entry(f.clone()).or_insert_with(|| {
                        if f == "-" || matches!(qcore::special_dev(f), Some(Dev::Stdin)) {
                            LineReader::new(None)
                        } else {
                            match open_file(&cwd, f) {
                                Ok(fh) => LineReader::new(Some(fh)),
                                Err(_) => {
                                    let mut r = LineReader::new(None);
                                    r.eof = true;
                                    r
                                }
                            }
                        }
                    });
                    let mut l = Vec::new();
                    if let Ok(Some(_)) = rd.read_line(stdin, b'\n', &mut l) {
                        l.push(b'\n');
                        self.queue.push(Queued::Line(l));
                    }
                }
                K::Subst(s) => {
                    if self.subst(s) {
                        self.tflag = true;
                        for _ in 0..s.print {
                            outs.ps(Dest::Main, &self.ps, true, delim)?;
                        }
                        if let Some(d) = s.wfile {
                            outs.ps(d, &self.ps, true, delim)?;
                        }
                    }
                }
                K::Write(d) => outs.ps(*d, &self.ps, true, delim)?,
                K::WriteFirst(d) => {
                    let end = memchr(b'\n', &self.ps).unwrap_or(self.ps.len());
                    outs.ps(*d, &self.ps[..end], true, delim)?;
                }
                K::Exchange => std::mem::swap(&mut self.ps, &mut self.hs),
                K::Translit(t) => self.translit(t),
                K::Zap => self.ps.clear(),
            }
        }
        Ok(Flow::EndCycle(true))
    }

    fn has_more(&mut self, input: &mut Input, stdin: &mut dyn Read, outs: &mut Outs) -> io::Result<bool> {
        if input.next.is_some() {
            return Ok(true);
        }
        input.fill(stdin, outs.stderr, true)?;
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
                            self.line = 0;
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
            self.flush_queue(outs, stdin)?;
            if outs.unbuffered {
                outs.flush()?;
            }
            if let Some(q) = self.quit {
                return Ok(Some(q));
            }
            if restart && self.ps.is_empty() {
                // `D` emptied the space entirely: behave like `d`.
                restart = false;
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
                    add_script(&mut script, val.unwrap_or_default().as_bytes());
                    have_script = true;
                }
                "file" => {
                    let f = val.unwrap_or_default();
                    match crate::common::read_operand(ctx, &f) {
                        Ok(mut d) => {
                            if d.last() == Some(&b'\n') {
                                d.pop();
                            }
                            add_script(&mut script, &d);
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
                    b'b' => {}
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
                                add_script(&mut script, v.as_bytes());
                                have_script = true;
                            }
                            b'f' => match crate::common::read_operand(ctx, &v) {
                                Ok(mut d) => {
                                    // A UTF-8 byte order mark (Windows editors) isn't a command.
                                    if d.starts_with(b"\xEF\xBB\xBF") {
                                        d.drain(..3);
                                    }
                                    if d.last() == Some(&b'\n') {
                                        d.pop();
                                    }
                                    add_script(&mut script, &d);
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
        script = s.into_bytes();
    }
    let prog = match compile(&script, ext) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(ctx.stderr, "{P}: {e}");
            return 1;
        }
    };
    if prog.quiet_hash {
        quiet = true;
    }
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
        line: 0,
        tflag: false,
        queue: Vec::new(),
        ranges: vec![RangeSt::default(); prog.cmds.len()],
        last_re: None,
        quit: None,
        cur_file: 0,
        rfiles: HashMap::new(),
        cwd: cwd.clone(),
        caches: (0..prog.regexes.len()).map(|_| None).collect(),
    };
    let stdin: &mut dyn Read = &mut *ctx.stdin;
    let mut outs = Outs {
        stdout: BufWriter::with_capacity(OUTBUF, &mut *ctx.stdout),
        stdout_missing: false,
        stderr: &mut *ctx.stderr,
        inplace: None,
        files: wf,
        unbuffered,
    };
    let mut status = 0;
    let mut errors = false;
    let result: io::Result<()> = (|| {
        match &inplace {
            None => {
                let mut input = Input { files: files.clone(), idx: 0, cur: None, cur_file: 0, next: None, separate, delim, errors: false, cwd: cwd.clone(), spare: Vec::new() };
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
                    outs.inplace = Some((BufWriter::with_capacity(OUTBUF, tf), false));
                    ex.line = 0;
                    for r in ex.ranges.iter_mut() {
                        *r = RangeSt::default();
                    }
                    let mut input = Input { files: vec![f.clone()], idx: 0, cur: None, cur_file: 0, next: None, separate: true, delim, errors: false, cwd: cwd.clone(), spare: Vec::new() };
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
