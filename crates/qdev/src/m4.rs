//! `m4` (GNU m4 1.4.19 compatible): macro expansion with GNU's
//! extensions, diversions, all builtins, Emacs-syntax regexps, eval,
//! format, tracing in GNU's format (autom4te parses it) and GNU's frozen
//! state files (-F/-R).

use qcore::Ctx;
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::rc::Rc;

// ------------------------------------------------------------ builtins

macro_rules! builtins {
    ($($v:ident = $n:literal blind $b:literal),* $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        enum Bi { $($v),* }
        const ALL: &[Bi] = &[$(Bi::$v),*];
        impl Bi {
            fn name(self) -> &'static str { match self { $(Bi::$v => $n),* } }
            /// Recognised only when followed by '(' (GNU's "blind" macros).
            fn blind(self) -> bool { match self { $(Bi::$v => $b),* } }
            fn by_name(s: &[u8]) -> Option<Bi> { match s { $(x if x == $n.as_bytes() => Some(Bi::$v),)* _ => None } }
        }
    };
}

builtins! {
    Builtin = "builtin" blind true,
    Changecom = "changecom" blind false,
    Changequote = "changequote" blind false,
    Debugfile = "debugfile" blind false,
    Debugmode = "debugmode" blind false,
    Decr = "decr" blind true,
    Define = "define" blind true,
    Defn = "defn" blind true,
    Divert = "divert" blind false,
    Divnum = "divnum" blind false,
    Dnl = "dnl" blind false,
    Dumpdef = "dumpdef" blind false,
    Errprint = "errprint" blind true,
    Esyscmd = "esyscmd" blind true,
    Eval = "eval" blind true,
    Format = "format" blind true,
    Ifdef = "ifdef" blind true,
    Ifelse = "ifelse" blind true,
    Include = "include" blind true,
    Incr = "incr" blind true,
    Index = "index" blind true,
    Indir = "indir" blind true,
    Len = "len" blind true,
    M4exit = "m4exit" blind false,
    M4wrap = "m4wrap" blind true,
    Maketemp = "maketemp" blind true,
    Mkstemp = "mkstemp" blind true,
    Patsubst = "patsubst" blind true,
    Popdef = "popdef" blind true,
    Pushdef = "pushdef" blind true,
    Regexp = "regexp" blind true,
    Shift = "shift" blind true,
    Sinclude = "sinclude" blind true,
    Substr = "substr" blind true,
    Syscmd = "syscmd" blind true,
    Sysval = "sysval" blind false,
    Traceoff = "traceoff" blind false,
    Traceon = "traceon" blind false,
    Translit = "translit" blind true,
    Undefine = "undefine" blind true,
    Undivert = "undivert" blind false,
    File = "__file__" blind false,
    Line = "__line__" blind false,
    Program = "__program__" blind false,
}

#[derive(Clone)]
enum Def {
    Text(Rc<[u8]>),
    Func(Bi),
}

/// A fast hasher for macro names (std's SipHash is slow for this).
#[derive(Default, Clone, Copy)]
struct Fx(u64);

impl std::hash::Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ b as u64).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
        }
    }
}

type FxBuild = std::hash::BuildHasherDefault<Fx>;

// ------------------------------------------------------------ input

struct Source {
    data: Rc<[u8]>,
    pos: usize,
    /// File name and line (files only).
    file: Option<Rc<str>>,
    line: usize,
    /// A builtin token (from defn) instead of text.
    func: Option<Bi>,
}

enum Tok {
    Word(Vec<u8>),
    Str(Vec<u8>),
    Comment(Vec<u8>),
    Char(u8),
    Func(Bi),
}

struct Arg {
    text: Vec<u8>,
    func: Option<Bi>,
}

impl Arg {
    fn text(t: Vec<u8>) -> Arg {
        Arg { text: t, func: None }
    }
}

/// Fatal error unwinding (message already printed) or m4exit.
enum Stop {
    Exit(i32),
}

type Res<T> = Result<T, Stop>;

const DEBUG_A: u32 = 1;
const DEBUG_E: u32 = 2;
const DEBUG_Q: u32 = 4;
const DEBUG_T: u32 = 8;
const DEBUG_L: u32 = 16;
const DEBUG_F: u32 = 32;
const DEBUG_P: u32 = 64;
const DEBUG_C: u32 = 128;
const DEBUG_I: u32 = 256;
const DEBUG_X: u32 = 512;

fn parse_debug(s: &str) -> Option<u32> {
    if s.is_empty() {
        return Some(DEBUG_A | DEBUG_E | DEBUG_Q);
    }
    let mut f = 0;
    for c in s.chars() {
        f |= match c {
            'a' => DEBUG_A,
            'e' => DEBUG_E,
            'q' => DEBUG_Q,
            't' => DEBUG_T,
            'l' => DEBUG_L,
            'f' => DEBUG_F,
            'p' => DEBUG_P,
            'c' => DEBUG_C,
            'i' => DEBUG_I,
            'x' => DEBUG_X,
            'V' => 0x3FF,
            _ => return None,
        };
    }
    Some(f)
}

struct M4<'a, 'b> {
    ctx: &'a mut Ctx<'b>,
    syms: HashMap<Vec<u8>, Vec<Def>, FxBuild>,
    input: Vec<Source>,
    lq: Vec<u8>,
    rq: Vec<u8>,
    bc: Vec<u8>,
    ec: Vec<u8>,
    /// Current diversion; 0 is standard output.
    div: i64,
    divs: BTreeMap<i64, Vec<u8>>,
    out: Vec<u8>,
    wrap: Vec<Vec<u8>>,
    include_dirs: Vec<String>,
    debug: u32,
    traced: std::collections::HashSet<Vec<u8>, FxBuild>,
    debugfile: Option<std::fs::File>,
    fatal_warnings: bool,
    quiet: bool,
    gnu: bool,
    prefix: bool,
    nesting_limit: usize,
    depth: usize,
    retcode: i32,
    sysval: i32,
    call_id: u64,
    regex_cache: HashMap<Vec<u8>, Option<Rc<qregex::Regex>>, FxBuild>,
    /// Location of the macro call being executed (for messages).
    loc_file: Rc<str>,
    loc_line: usize,
    arglength: usize,
}

const WS: &[u8] = b" \t\n\r\x0b\x0c";

impl<'a, 'b> M4<'a, 'b> {
    fn new(ctx: &'a mut Ctx<'b>) -> Self {
        M4 {
            ctx,
            syms: HashMap::default(),
            input: Vec::new(),
            lq: b"`".to_vec(),
            rq: b"'".to_vec(),
            bc: b"#".to_vec(),
            ec: b"\n".to_vec(),
            div: 0,
            divs: BTreeMap::new(),
            out: Vec::with_capacity(1 << 16),
            wrap: Vec::new(),
            include_dirs: Vec::new(),
            debug: 0,
            traced: Default::default(),
            debugfile: None,
            fatal_warnings: false,
            quiet: false,
            gnu: true,
            prefix: false,
            nesting_limit: 1024,
            depth: 0,
            retcode: 0,
            sysval: 0,
            call_id: 0,
            regex_cache: HashMap::default(),
            loc_file: Rc::from(""),
            loc_line: 0,
            arglength: usize::MAX,
        }
    }

    fn define_builtins(&mut self) {
        for &b in ALL {
            let n = if self.prefix { format!("m4_{}", b.name()) } else { b.name().to_string() };
            self.syms.insert(n.into_bytes(), vec![Def::Func(b)]);
        }
        if self.gnu {
            self.syms.insert(b"__gnu__".to_vec(), vec![Def::Text(Rc::from(&b""[..]))]);
        }
        // Native Windows (GNU m4 built for Windows defines the same).
        let os: &[u8] = if self.gnu { b"__windows__" } else { b"windows" };
        self.syms.insert(os.to_vec(), vec![Def::Text(Rc::from(&b""[..]))]);
    }

    // -------------------------------------------------------- messages

    fn location(&self) -> String {
        if self.loc_file.is_empty() {
            String::new()
        } else {
            format!("{}:{}:", self.loc_file, self.loc_line)
        }
    }

    fn flush_out(&mut self) {
        if !self.out.is_empty() {
            let _ = self.ctx.stdout.write_all(&self.out);
            self.out.clear();
        }
        let _ = self.ctx.stdout.flush();
    }

    fn message(&mut self, text: &str) {
        self.flush_out();
        let loc = self.location();
        let _ = writeln!(self.ctx.stderr, "m4:{loc} {text}");
    }

    fn error(&mut self, text: &str) {
        self.message(text);
    }

    fn warn(&mut self, text: &str) -> Res<()> {
        if !self.quiet {
            self.message(&format!("Warning: {text}"));
        }
        if self.fatal_warnings {
            self.retcode = 1;
        }
        Ok(())
    }

    fn fatal(&mut self, text: &str) -> Stop {
        self.message(&format!("ERROR: {text}"));
        Stop::Exit(1)
    }

    // -------------------------------------------------------- input

    fn push_text(&mut self, t: Vec<u8>) {
        if !t.is_empty() {
            self.input.push(Source { data: Rc::from(t), pos: 0, file: None, line: 0, func: None });
        }
    }

    fn push_file(&mut self, name: &str, data: Vec<u8>) {
        self.input.push(Source { data: Rc::from(data), pos: 0, file: Some(Rc::from(name)), line: 1, func: None });
    }

    /// The innermost file on the stack: (name, line).
    fn cur_loc(&self) -> (Rc<str>, usize) {
        for s in self.input.iter().rev() {
            if let Some(f) = &s.file {
                return (f.clone(), s.line);
            }
        }
        (self.loc_file.clone(), self.loc_line)
    }

    /// Drop exhausted sources (keeping files until read past).
    fn settle(&mut self) {
        while let Some(s) = self.input.last() {
            if s.func.is_some() || s.pos < s.data.len() {
                return;
            }
            self.input.pop();
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.settle();
        let s = self.input.last()?;
        if s.func.is_some() {
            return None;
        }
        Some(s.data[s.pos])
    }

    fn next_byte(&mut self) -> Option<u8> {
        self.settle();
        let s = self.input.last_mut()?;
        if s.func.is_some() {
            return None;
        }
        let c = s.data[s.pos];
        s.pos += 1;
        if c == b'\n' && s.file.is_some() {
            s.line += 1;
        }
        Some(c)
    }

    /// Does the input continue with `pat` (across sources)?
    fn looking_at(&mut self, pat: &[u8]) -> bool {
        if pat.is_empty() {
            return false;
        }
        self.settle();
        let mut k = 0;
        for s in self.input.iter().rev() {
            if s.func.is_some() {
                return false;
            }
            let avail = &s.data[s.pos..];
            for &b in avail {
                if b != pat[k] {
                    return false;
                }
                k += 1;
                if k == pat.len() {
                    return true;
                }
            }
        }
        false
    }

    fn skip(&mut self, n: usize) {
        for _ in 0..n {
            self.next_byte();
        }
    }

    fn next_token(&mut self) -> Res<Option<Tok>> {
        self.settle();
        let Some(top) = self.input.last_mut() else { return Ok(None) };
        if let Some(f) = top.func {
            self.input.pop();
            return Ok(Some(Tok::Func(f)));
        }
        let c = top.data[top.pos];
        if !self.bc.is_empty() && c == self.bc[0] && self.looking_at(&self.bc.clone()) {
            let mut t = self.bc.clone();
            self.skip(self.bc.len());
            let ec = self.ec.clone();
            loop {
                if ec.is_empty() {
                    break;
                }
                if self.looking_at(&ec) {
                    self.skip(ec.len());
                    t.extend_from_slice(&ec);
                    break;
                }
                match self.next_byte() {
                    Some(b) => t.push(b),
                    None => return Err(self.fatal("end of file in comment")),
                }
            }
            return Ok(Some(Tok::Comment(t)));
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            // Fast path within the top source.
            let s = self.input.last_mut().unwrap();
            let start = s.pos;
            let mut e = start;
            while e < s.data.len() && (s.data[e].is_ascii_alphanumeric() || s.data[e] == b'_') {
                e += 1;
            }
            let mut w = s.data[start..e].to_vec();
            s.pos = e;
            if e == s.data.len() {
                // A word may continue in the next source.
                while let Some(b) = self.peek() {
                    if b.is_ascii_alphanumeric() || b == b'_' {
                        w.push(b);
                        self.next_byte();
                    } else {
                        break;
                    }
                }
            }
            return Ok(Some(Tok::Word(w)));
        }
        if !self.lq.is_empty() && c == self.lq[0] && self.looking_at(&self.lq.clone()) {
            let (lq, rq) = (self.lq.clone(), self.rq.clone());
            self.skip(lq.len());
            let mut t = Vec::new();
            let mut level = 1usize;
            loop {
                // Fast scan in the top source for bytes that cannot start a delimiter.
                if let Some(s) = self.input.last_mut() {
                    if s.func.is_none() {
                        let d = &s.data;
                        let mut p = s.pos;
                        let line_counted = s.file.is_some();
                        while p < d.len() && d[p] != lq[0] && d[p] != rq[0] {
                            if line_counted && d[p] == b'\n' {
                                s.line += 1;
                            }
                            p += 1;
                        }
                        t.extend_from_slice(&d[s.pos..p]);
                        s.pos = p;
                    }
                }
                if self.looking_at(&rq) {
                    self.skip(rq.len());
                    level -= 1;
                    if level == 0 {
                        break;
                    }
                    t.extend_from_slice(&rq);
                } else if self.looking_at(&lq) {
                    self.skip(lq.len());
                    level += 1;
                    t.extend_from_slice(&lq);
                } else {
                    match self.next_byte() {
                        Some(b) => t.push(b),
                        None => {
                            if self.peek().is_none() && self.input.last().is_some_and(|s| s.func.is_some()) {
                                // A builtin token inside quotes: dropped.
                                self.input.pop();
                                continue;
                            }
                            return Err(self.fatal("end of file in string"));
                        }
                    }
                }
            }
            return Ok(Some(Tok::Str(t)));
        }
        self.next_byte();
        Ok(Some(Tok::Char(c)))
    }

    // -------------------------------------------------------- output

    fn emit(&mut self, b: &[u8]) {
        if self.div == 0 {
            self.out.extend_from_slice(b);
            if self.out.len() > 1 << 16 {
                let _ = self.ctx.stdout.write_all(&self.out);
                self.out.clear();
            }
        } else if self.div > 0 {
            self.divs.entry(self.div).or_default().extend_from_slice(b);
        }
    }

    fn lookup(&self, name: &[u8]) -> Option<Def> {
        self.syms.get(name).and_then(|v| v.last().cloned())
    }

    /// Expand one token into `out` (an argument) or the output.
    fn expand_token(&mut self, tok: Tok, mut out: Option<&mut Vec<u8>>) -> Res<()> {
        match tok {
            Tok::Str(s) | Tok::Comment(s) => match out {
                Some(o) => o.extend_from_slice(&s),
                None => self.emit(&s),
            },
            Tok::Char(c) => match out {
                Some(o) => o.push(c),
                None => self.emit(&[c]),
            },
            Tok::Func(_) => {}
            Tok::Word(w) => {
                let def = self.lookup(&w);
                let call = match &def {
                    None => false,
                    Some(Def::Func(b)) if b.blind() => self.peek() == Some(b'('),
                    Some(_) => true,
                };
                if !call {
                    match out.as_deref_mut() {
                        Some(o) => o.extend_from_slice(&w),
                        None => self.emit(&w),
                    }
                    return Ok(());
                }
                self.call_macro(w, def.unwrap())?;
            }
        }
        Ok(())
    }

    fn collect_args(&mut self, name: &[u8]) -> Res<Vec<Arg>> {
        let mut args = Vec::new();
        self.next_byte(); // '('
        loop {
            // Leading unquoted whitespace is skipped.
            while let Some(b) = self.peek() {
                if WS.contains(&b) {
                    self.next_byte();
                } else {
                    break;
                }
            }
            let mut text = Vec::new();
            let mut func = None;
            let mut level = 0usize;
            loop {
                let Some(tok) = self.next_token()? else {
                    let _ = name;
                    return Err(self.fatal("end of file in argument list"));
                };
                match tok {
                    Tok::Char(b'(') => {
                        level += 1;
                        text.push(b'(');
                    }
                    Tok::Char(b')') if level == 0 => {
                        args.push(Arg { text, func: func.filter(|_| true) });
                        return Ok(args);
                    }
                    Tok::Char(b')') => {
                        level -= 1;
                        text.push(b')');
                    }
                    Tok::Char(b',') if level == 0 => {
                        args.push(Arg { text, func });
                        break;
                    }
                    Tok::Func(b) => func = Some(b),
                    t => self.expand_token(t, Some(&mut text))?,
                }
            }
        }
    }

    fn quote(&self, s: &[u8]) -> Vec<u8> {
        let mut v = Vec::with_capacity(s.len() + self.lq.len() + self.rq.len());
        v.extend_from_slice(&self.lq);
        v.extend_from_slice(s);
        v.extend_from_slice(&self.rq);
        v
    }

    fn call_macro(&mut self, name: Vec<u8>, def: Def) -> Res<()> {
        let (file, line) = self.cur_loc();
        if self.depth >= self.nesting_limit {
            self.loc_file = file;
            self.loc_line = line;
            let lim = self.nesting_limit;
            self.message(&format!("ERROR: recursion limit of {lim} exceeded, use -L<N> to change it"));
            return Err(Stop::Exit(1));
        }
        self.depth += 1;
        let traced = self.debug & DEBUG_T != 0 || self.traced.contains(&name);
        self.call_id += 1;
        let id = self.call_id;
        if traced && self.debug & DEBUG_C != 0 {
            let head = self.trace_head(&file, line, id);
            self.trace_out(&format!("{head}{} ...", String::from_utf8_lossy(&name)));
        }
        let args = if self.peek() == Some(b'(') { self.collect_args(&name)? } else { Vec::new() };
        self.loc_file = file.clone();
        self.loc_line = line;
        let mut argv: Vec<Arg> = Vec::with_capacity(args.len() + 1);
        argv.push(Arg::text(name.clone()));
        argv.extend(args);
        let trace_line = if traced { Some(self.trace_call(&file, line, id, &argv)) } else { None };
        let result = match def {
            Def::Text(body) => Expansion::Text(self.substitute(&body, &argv)),
            Def::Func(b) => self.builtin(b, &argv)?,
        };
        if let Some(mut t) = trace_line {
            if self.debug & DEBUG_E != 0 {
                let shown = match &result {
                    Expansion::Text(x) => {
                        let x = self.truncate(x);
                        if self.debug & DEBUG_Q != 0 { self.quote(&x) } else { x }
                    }
                    Expansion::Func(b) => format!("<{}>", b.name()).into_bytes(),
                };
                t.push_str(" -> ");
                t.push_str(&String::from_utf8_lossy(&shown));
            }
            self.trace_out(&t);
        }
        match result {
            Expansion::Text(t) => self.push_text(t),
            Expansion::Func(b) => self.input.push(Source { data: Rc::from(&b""[..]), pos: 0, file: None, line: 0, func: Some(b) }),
        }
        self.depth -= 1;
        Ok(())
    }

    fn truncate(&self, s: &[u8]) -> Vec<u8> {
        if s.len() > self.arglength {
            let mut v = s[..self.arglength].to_vec();
            v.extend_from_slice(b"...");
            v
        } else {
            s.to_vec()
        }
    }

    fn trace_head(&self, file: &str, line: usize, id: u64) -> String {
        let mut h = String::from("m4trace:");
        if self.debug & DEBUG_F != 0 {
            h.push_str(file);
            h.push(':');
        }
        if self.debug & DEBUG_L != 0 {
            h.push_str(&line.to_string());
            h.push(':');
        }
        h.push_str(&format!(" -{}- ", self.depth));
        if self.debug & DEBUG_X != 0 {
            h.push_str(&format!("id {id}: "));
        }
        h
    }

    fn trace_call(&self, file: &str, line: usize, id: u64, argv: &[Arg]) -> String {
        let mut t = self.trace_head(file, line, id);
        t.push_str(&String::from_utf8_lossy(&argv[0].text));
        if self.debug & DEBUG_A != 0 && argv.len() > 1 {
            t.push('(');
            for (k, a) in argv[1..].iter().enumerate() {
                if k > 0 {
                    t.push_str(", ");
                }
                match a.func {
                    Some(b) => t.push_str(&format!("<{}>", b.name())),
                    None => {
                        let x = self.truncate(&a.text);
                        let x = if self.debug & DEBUG_Q != 0 { self.quote(&x) } else { x };
                        t.push_str(&String::from_utf8_lossy(&x));
                    }
                }
            }
            t.push(')');
        }
        t
    }

    fn trace_out(&mut self, line: &str) {
        match self.debugfile.as_mut() {
            Some(f) => {
                let _ = writeln!(f, "{line}");
            }
            None => {
                self.flush_out();
                let _ = writeln!(self.ctx.stderr, "{line}");
            }
        }
    }

    /// $0..$N, $#, $*, $@ in a user macro's body.
    fn substitute(&self, body: &[u8], argv: &[Arg]) -> Vec<u8> {
        let mut out = Vec::with_capacity(body.len() + 16);
        let mut i = 0;
        while i < body.len() {
            let c = body[i];
            if c != b'$' || i + 1 >= body.len() {
                // Copy a run up to the next '$'.
                let next = body[i..].iter().position(|&b| b == b'$').map(|p| i + p).unwrap_or(body.len());
                let next = if next == i { i + 1 } else { next };
                out.extend_from_slice(&body[i..next]);
                i = next;
                continue;
            }
            let n = body[i + 1];
            match n {
                b'0'..=b'9' => {
                    let mut j = i + 1;
                    let mut k = 0usize;
                    if self.gnu {
                        while j < body.len() && body[j].is_ascii_digit() {
                            k = k.saturating_mul(10).saturating_add((body[j] - b'0') as usize);
                            j += 1;
                        }
                    } else {
                        k = (n - b'0') as usize;
                        j += 1;
                    }
                    if let Some(a) = argv.get(k) {
                        out.extend_from_slice(&a.text);
                    }
                    i = j;
                }
                b'#' => {
                    out.extend_from_slice((argv.len() - 1).to_string().as_bytes());
                    i += 2;
                }
                b'*' | b'@' => {
                    for (k, a) in argv[1..].iter().enumerate() {
                        if k > 0 {
                            out.push(b',');
                        }
                        if n == b'@' {
                            out.extend_from_slice(&self.lq);
                            out.extend_from_slice(&a.text);
                            out.extend_from_slice(&self.rq);
                        } else {
                            out.extend_from_slice(&a.text);
                        }
                    }
                    i += 2;
                }
                _ => {
                    out.push(b'$');
                    i += 1;
                }
            }
        }
        out
    }

    // -------------------------------------------------------- builtins

    fn bad_argc(&mut self, name: &[u8], argc: usize, min: usize, max: usize) -> Res<bool> {
        if argc < min {
            self.warn(&format!("too few arguments to builtin `{}'", String::from_utf8_lossy(name)))?;
            return Ok(true);
        }
        if argc > max {
            self.warn(&format!("excess arguments to builtin `{}' ignored", String::from_utf8_lossy(name)))?;
        }
        Ok(false)
    }

    fn numeric(&mut self, name: &[u8], s: &[u8]) -> Res<Option<i64>> {
        let t = String::from_utf8_lossy(s);
        let tt = t.trim_start();
        if tt.is_empty() {
            self.warn(&format!("empty string treated as 0 in builtin `{}'", String::from_utf8_lossy(name)))?;
            return Ok(Some(0));
        }
        match tt.parse::<i64>() {
            Ok(v) => Ok(Some(v)),
            Err(_) => {
                self.error(&format!("non-numeric argument to builtin `{}'", String::from_utf8_lossy(name)));
                Ok(None)
            }
        }
    }

    fn define(&mut self, name: &[u8], value: Def, push: bool) {
        let e = self.syms.entry(name.to_vec()).or_default();
        if push || e.is_empty() {
            e.push(value);
        } else {
            *e.last_mut().unwrap() = value;
        }
    }

    fn builtin(&mut self, b: Bi, argv: &[Arg]) -> Res<Expansion> {
        let name = argv[0].text.clone();
        let argc = argv.len() - 1;
        let a = |k: usize| -> &[u8] { argv.get(k).map(|x| x.text.as_slice()).unwrap_or(b"") };
        let empty = Expansion::Text(Vec::new());
        Ok(match b {
            Bi::Define | Bi::Pushdef => {
                if self.bad_argc(&name, argc, 1, 2)? {
                    return Ok(empty);
                }
                let value = match argv.get(2) {
                    Some(Arg { func: Some(f), .. }) => Def::Func(*f),
                    Some(x) => Def::Text(Rc::from(x.text.as_slice())),
                    None => Def::Text(Rc::from(&b""[..])),
                };
                self.define(a(1), value, b == Bi::Pushdef);
                empty
            }
            Bi::Undefine => {
                for x in &argv[1..] {
                    if self.syms.remove(&x.text).is_none() {
                        self.warn(&format!("undefined macro `{}'", String::from_utf8_lossy(&x.text)))?;
                    }
                }
                empty
            }
            Bi::Popdef => {
                for x in &argv[1..] {
                    match self.syms.get_mut(&x.text) {
                        Some(v) => {
                            v.pop();
                            if v.is_empty() {
                                self.syms.remove(&x.text);
                            }
                        }
                        None => self.warn(&format!("undefined macro `{}'", String::from_utf8_lossy(&x.text)))?,
                    }
                }
                empty
            }
            Bi::Defn => {
                let mut out = Vec::new();
                if argc == 1 {
                    if let Some(Def::Func(f)) = self.lookup(a(1)) {
                        return Ok(Expansion::Func(f));
                    }
                }
                for x in &argv[1..] {
                    match self.lookup(&x.text) {
                        Some(Def::Text(t)) => out.extend_from_slice(&self.quote(&t)),
                        Some(Def::Func(f)) => {
                            self.warn(&format!("cannot concatenate builtin `{}'", f.name()))?;
                        }
                        None => self.warn(&format!("undefined macro `{}'", String::from_utf8_lossy(&x.text)))?,
                    }
                }
                Expansion::Text(out)
            }
            Bi::Indir => {
                if self.bad_argc(&name, argc, 1, usize::MAX)? {
                    return Ok(empty);
                }
                match self.lookup(a(1)) {
                    None => {
                        self.error(&format!("undefined macro `{}'", String::from_utf8_lossy(a(1))));
                        empty
                    }
                    Some(def) => {
                        let sub: Vec<Arg> = argv[1..].iter().map(|x| Arg { text: x.text.clone(), func: x.func }).collect();
                        match def {
                            Def::Text(body) => Expansion::Text(self.substitute(&body, &sub)),
                            Def::Func(f) => self.builtin(f, &sub)?,
                        }
                    }
                }
            }
            Bi::Builtin => {
                if self.bad_argc(&name, argc, 1, usize::MAX)? {
                    return Ok(empty);
                }
                let bname = a(1);
                let bname = if self.prefix { bname.strip_prefix(b"m4_").unwrap_or(bname) } else { bname };
                match Bi::by_name(bname) {
                    None => {
                        self.error(&format!("undefined builtin `{}'", String::from_utf8_lossy(a(1))));
                        empty
                    }
                    Some(f) => {
                        let sub: Vec<Arg> = argv[1..].iter().map(|x| Arg { text: x.text.clone(), func: x.func }).collect();
                        self.builtin(f, &sub)?
                    }
                }
            }
            Bi::Ifdef => {
                if self.bad_argc(&name, argc, 2, 3)? {
                    return Ok(empty);
                }
                Expansion::Text(if self.lookup(a(1)).is_some() { a(2).to_vec() } else { a(3).to_vec() })
            }
            Bi::Ifelse => {
                if argc == 1 {
                    return Ok(empty);
                }
                if self.bad_argc(&name, argc, 3, usize::MAX)? {
                    return Ok(empty);
                }
                let mut k = 1;
                loop {
                    if argc - (k - 1) < 3 {
                        break Expansion::Text(Vec::new());
                    }
                    if a(k) == a(k + 1) {
                        break Expansion::Text(a(k + 2).to_vec());
                    }
                    match argc - (k - 1) {
                        3 => break Expansion::Text(Vec::new()),
                        4 => break Expansion::Text(a(k + 3).to_vec()),
                        _ => k += 3,
                    }
                }
            }
            Bi::Shift => {
                let mut out = Vec::new();
                for (k, x) in argv.iter().skip(2).enumerate() {
                    if k > 0 {
                        out.push(b',');
                    }
                    out.extend_from_slice(&self.quote(&x.text));
                }
                Expansion::Text(out)
            }
            Bi::Changequote => {
                match argc {
                    0 => {
                        self.lq = b"`".to_vec();
                        self.rq = b"'".to_vec();
                    }
                    _ => {
                        self.lq = a(1).to_vec();
                        self.rq = if argc >= 2 { a(2).to_vec() } else { b"'".to_vec() };
                        if self.lq.is_empty() {
                            self.rq.clear();
                        }
                    }
                }
                empty
            }
            Bi::Changecom => {
                match argc {
                    0 => {
                        self.bc.clear();
                        self.ec.clear();
                    }
                    _ => {
                        self.bc = a(1).to_vec();
                        self.ec = if argc >= 2 { a(2).to_vec() } else { b"\n".to_vec() };
                        if self.bc.is_empty() {
                            self.ec.clear();
                        }
                    }
                }
                empty
            }
            Bi::Dnl => {
                if argc > 0 {
                    self.warn("excess arguments to builtin `dnl' ignored")?;
                }
                while let Some(c) = self.next_byte() {
                    if c == b'\n' {
                        break;
                    }
                }
                empty
            }
            Bi::Divert => {
                let n = if argc >= 1 && !a(1).is_empty() { self.numeric(&name, a(1))? } else { Some(0) };
                if let Some(n) = n {
                    self.div = n;
                }
                empty
            }
            Bi::Divnum => Expansion::Text(self.div.to_string().into_bytes()),
            Bi::Undivert => {
                if argc == 0 {
                    let keys: Vec<i64> = self.divs.keys().copied().filter(|&k| k != self.div).collect();
                    for k in keys {
                        if let Some(d) = self.divs.remove(&k) {
                            self.emit(&d);
                        }
                    }
                } else {
                    for x in &argv[1..] {
                        let s = String::from_utf8_lossy(&x.text).to_string();
                        match s.trim().parse::<i64>() {
                            Ok(n) => {
                                if n != self.div && n > 0 {
                                    if let Some(d) = self.divs.remove(&n) {
                                        self.emit(&d);
                                    }
                                }
                            }
                            Err(_) => match std::fs::read(qcore::resolve(self.ctx.cwd, &s)) {
                                Ok(d) => self.emit(&d),
                                Err(e) => self.error(&format!("cannot undivert `{s}': {}", qcore::strerror(&e))),
                            },
                        }
                    }
                }
                empty
            }
            Bi::Include | Bi::Sinclude => {
                if self.bad_argc(&name, argc, 1, 1)? {
                    return Ok(empty);
                }
                let f = String::from_utf8_lossy(a(1)).into_owned();
                match self.find_file(&f) {
                    Some((path, data)) => self.push_file(&path, data),
                    None => {
                        if b == Bi::Include {
                            self.error(&format!("cannot open `{f}': No such file or directory"));
                            self.retcode = 1;
                        }
                    }
                }
                empty
            }
            Bi::Len => {
                if self.bad_argc(&name, argc, 1, 1)? {
                    return Ok(empty);
                }
                Expansion::Text(a(1).len().to_string().into_bytes())
            }
            Bi::Index => {
                if argc < 2 {
                    self.warn("too few arguments to builtin `index'")?;
                    return Ok(Expansion::Text(b"0".to_vec()));
                }
                self.bad_argc(&name, argc, 2, 2)?;
                let (h, n) = (a(1), a(2));
                let pos = if n.is_empty() { Some(0) } else { h.windows(n.len()).position(|w| w == n) };
                Expansion::Text(pos.map(|p| p as i64).unwrap_or(-1).to_string().into_bytes())
            }
            Bi::Substr => {
                if argc < 2 {
                    self.warn("too few arguments to builtin `substr'")?;
                    return Ok(Expansion::Text(a(1).to_vec()));
                }
                self.bad_argc(&name, argc, 2, 3)?;
                let s = a(1);
                let Some(start) = self.numeric(&name, a(2))? else { return Ok(empty) };
                let len = if argc >= 3 {
                    match self.numeric(&name, a(3))? {
                        Some(l) => l,
                        None => return Ok(empty),
                    }
                } else {
                    s.len() as i64
                };
                if start < 0 || len <= 0 || start as usize >= s.len() {
                    return Ok(empty);
                }
                let st = start as usize;
                let end = (st + len as usize).min(s.len());
                Expansion::Text(s[st..end].to_vec())
            }
            Bi::Translit => {
                if self.bad_argc(&name, argc, 2, 3)? {
                    return Ok(empty);
                }
                let from = expand_ranges(a(2));
                let to = expand_ranges(a(3));
                let mut map: [i16; 256] = [-2; 256];
                for (k, &c) in from.iter().enumerate() {
                    if map[c as usize] == -2 {
                        map[c as usize] = to.get(k).map(|&t| t as i16).unwrap_or(-1);
                    }
                }
                let out: Vec<u8> = a(1)
                    .iter()
                    .filter_map(|&c| match map[c as usize] {
                        -2 => Some(c),
                        -1 => None,
                        t => Some(t as u8),
                    })
                    .collect();
                Expansion::Text(out)
            }
            Bi::Regexp => {
                if argc < 2 {
                    self.warn("too few arguments to builtin `regexp'")?;
                    return Ok(Expansion::Text(b"0".to_vec()));
                }
                self.bad_argc(&name, argc, 2, 3)?;
                let Some(re) = self.regex(a(2)) else { return Ok(empty) };
                let s = a(1);
                match re.captures_at(s, 0) {
                    None => Expansion::Text(if argc >= 3 { Vec::new() } else { b"-1".to_vec() }),
                    Some(caps) => {
                        if argc >= 3 {
                            Expansion::Text(self.replacement(a(3), s, &caps))
                        } else {
                            Expansion::Text(caps[0].map(|c| c.0).unwrap_or(0).to_string().into_bytes())
                        }
                    }
                }
            }
            Bi::Patsubst => {
                if argc < 2 {
                    self.warn("too few arguments to builtin `patsubst'")?;
                    return Ok(Expansion::Text(a(1).to_vec()));
                }
                self.bad_argc(&name, argc, 2, 3)?;
                let Some(re) = self.regex(a(2)) else { return Ok(empty) };
                let s = a(1);
                let rep = a(3);
                let mut out = Vec::with_capacity(s.len());
                let mut pos = 0;
                while pos <= s.len() {
                    let Some(caps) = re.captures_at(s, pos) else { break };
                    let Some((ms, me)) = caps[0] else { break };
                    out.extend_from_slice(&s[pos..ms]);
                    out.extend_from_slice(&self.replacement(rep, s, &caps));
                    if me == ms {
                        // Empty match: copy one character and go on.
                        if ms < s.len() {
                            out.push(s[ms]);
                        }
                        pos = ms + 1;
                    } else {
                        pos = me;
                    }
                }
                if pos < s.len() {
                    out.extend_from_slice(&s[pos..]);
                }
                Expansion::Text(out)
            }
            Bi::Format => {
                if self.bad_argc(&name, argc, 1, usize::MAX)? {
                    return Ok(empty);
                }
                Expansion::Text(format_args(a(1), &argv[2..]))
            }
            Bi::Incr | Bi::Decr => {
                if self.bad_argc(&name, argc, 1, 1)? {
                    return Ok(empty);
                }
                match self.numeric(&name, a(1))? {
                    Some(v) => {
                        let v = v as i32;
                        Expansion::Text((if b == Bi::Incr { v.wrapping_add(1) } else { v.wrapping_sub(1) }).to_string().into_bytes())
                    }
                    None => empty,
                }
            }
            Bi::Eval => {
                if self.bad_argc(&name, argc, 1, 3)? {
                    return Ok(empty);
                }
                let radix = if argc >= 2 && !a(2).is_empty() {
                    match self.numeric(&name, a(2))? {
                        Some(r) => r,
                        None => return Ok(empty),
                    }
                } else {
                    10
                };
                if !(1..=36).contains(&radix) {
                    self.error(&format!("radix {radix} in builtin `eval' out of range"));
                    return Ok(empty);
                }
                let width = if argc >= 3 {
                    match self.numeric(&name, a(3))? {
                        Some(w) if w >= 0 => w as usize,
                        Some(_) => {
                            self.error("negative width to builtin `eval'");
                            return Ok(empty);
                        }
                        None => return Ok(empty),
                    }
                } else {
                    1
                };
                let expr = a(1).to_vec();
                if String::from_utf8_lossy(&expr).trim().is_empty() {
                    self.warn("empty string treated as 0 in builtin `eval'")?;
                    return Ok(Expansion::Text(b"0".to_vec()));
                }
                match eval_expr(&expr) {
                    Ok(v) => Expansion::Text(fmt_radix(v, radix as u32, width).into_bytes()),
                    Err(e) => {
                        let text = String::from_utf8_lossy(&expr).into_owned();
                        let msg = match e {
                            EvalErr::DivZero => format!("divide by zero in eval: {text}"),
                            EvalErr::ModZero => format!("modulo by zero in eval: {text}"),
                            EvalErr::Bad => format!("bad expression in eval: {text}"),
                            EvalErr::BadInput => format!("bad expression in eval (bad input): {text}"),
                            EvalErr::MissingParen => format!("bad expression in eval (missing right parenthesis): {text}"),
                            EvalErr::NegExp => format!("negative exponent in eval: {text}"),
                            EvalErr::Excess => format!("bad expression in eval (excess input): {text}"),
                        };
                        self.error(&msg);
                        empty
                    }
                }
            }
            Bi::Syscmd => {
                if self.bad_argc(&name, argc, 1, 1)? {
                    return Ok(empty);
                }
                self.flush_out();
                let cmd = String::from_utf8_lossy(a(1)).into_owned();
                self.sysval = self.ctx.host.system(&cmd);
                empty
            }
            Bi::Esyscmd => {
                if self.bad_argc(&name, argc, 1, 1)? {
                    return Ok(empty);
                }
                self.flush_out();
                let cmd = String::from_utf8_lossy(a(1)).into_owned();
                match self.ctx.host.popen_read(&cmd) {
                    Ok(mut r) => {
                        let mut v = Vec::new();
                        let _ = r.read_to_end(&mut v);
                        self.sysval = r.wait();
                        Expansion::Text(v)
                    }
                    Err(e) => {
                        self.error(&format!("cannot run command `{cmd}': {e}"));
                        self.sysval = 127;
                        empty
                    }
                }
            }
            Bi::Sysval => Expansion::Text(self.sysval.to_string().into_bytes()),
            Bi::Mkstemp | Bi::Maketemp => {
                if self.bad_argc(&name, argc, 1, 1)? {
                    return Ok(empty);
                }
                let tmpl = String::from_utf8_lossy(a(1)).into_owned();
                match make_temp(self.ctx.cwd, &tmpl) {
                    Some(n) => Expansion::Text(self.quote(n.as_bytes())),
                    None => {
                        self.error(&format!("cannot create file from template `{tmpl}'"));
                        empty
                    }
                }
            }
            Bi::Errprint => {
                if self.bad_argc(&name, argc, 1, usize::MAX)? {
                    return Ok(empty);
                }
                self.flush_out();
                let parts: Vec<&[u8]> = argv[1..].iter().map(|x| x.text.as_slice()).collect();
                let _ = self.ctx.stderr.write_all(&parts.join(&b' '));
                let _ = self.ctx.stderr.flush();
                empty
            }
            Bi::File => {
                let (f, _) = (self.loc_file.clone(), 0);
                Expansion::Text(self.quote(f.as_bytes()))
            }
            Bi::Line => Expansion::Text(self.loc_line.to_string().into_bytes()),
            Bi::Program => Expansion::Text(self.quote(b"m4")),
            Bi::M4exit => {
                let code = if argc >= 1 && !a(1).is_empty() { self.numeric(&name, a(1))?.unwrap_or(1) as i32 } else { 0 };
                return Err(Stop::Exit(code));
            }
            Bi::M4wrap => {
                let parts: Vec<&[u8]> = argv[1..].iter().map(|x| x.text.as_slice()).collect();
                self.wrap.push(parts.join(&b' '));
                empty
            }
            Bi::Traceon | Bi::Traceoff => {
                if argc == 0 {
                    if b == Bi::Traceon {
                        self.debug |= DEBUG_T;
                    } else {
                        self.debug &= !DEBUG_T;
                        self.traced.clear();
                    }
                } else {
                    for x in &argv[1..] {
                        if b == Bi::Traceon {
                            self.traced.insert(x.text.clone());
                        } else {
                            self.traced.remove(&x.text);
                        }
                    }
                }
                empty
            }
            Bi::Debugmode => {
                let s = String::from_utf8_lossy(a(1)).into_owned();
                if argc == 0 || s.is_empty() {
                    self.debug = if argc == 0 { 0 } else { DEBUG_A | DEBUG_E | DEBUG_Q };
                } else if let Some(rest) = s.strip_prefix('+') {
                    match parse_debug(rest) {
                        Some(f) => self.debug |= f,
                        None => self.error(&format!("bad debug flags: `{s}'")),
                    }
                } else if let Some(rest) = s.strip_prefix('-') {
                    match parse_debug(rest) {
                        Some(f) => self.debug &= !f,
                        None => self.error(&format!("bad debug flags: `{s}'")),
                    }
                } else {
                    match parse_debug(&s) {
                        Some(f) => self.debug = f | (self.debug & DEBUG_T),
                        None => self.error(&format!("bad debug flags: `{s}'")),
                    }
                }
                empty
            }
            Bi::Debugfile => {
                if argc == 0 {
                    self.debugfile = None;
                } else {
                    let f = String::from_utf8_lossy(a(1)).into_owned();
                    if f.is_empty() {
                        self.debugfile = std::fs::OpenOptions::new().write(true).open(qcore::NULL_DEVICE).ok();
                    } else {
                        match std::fs::OpenOptions::new().create(true).append(true).open(qcore::resolve(self.ctx.cwd, &f)) {
                            Ok(h) => self.debugfile = Some(h),
                            Err(e) => self.error(&format!("cannot set debug file `{f}': {}", qcore::strerror(&e))),
                        }
                    }
                }
                empty
            }
            Bi::Dumpdef => {
                let mut names: Vec<Vec<u8>> = if argc == 0 { self.syms.keys().cloned().collect() } else { argv[1..].iter().map(|x| x.text.clone()).collect() };
                names.sort();
                names.dedup();
                let mut lines = String::new();
                for n in names {
                    match self.lookup(&n) {
                        Some(Def::Text(t)) => lines.push_str(&format!("{}:\t{}\n", String::from_utf8_lossy(&n), String::from_utf8_lossy(&self.quote(&t)))),
                        Some(Def::Func(f)) => lines.push_str(&format!("{}:\t<{}>\n", String::from_utf8_lossy(&n), f.name())),
                        None => self.error(&format!("undefined macro `{}'", String::from_utf8_lossy(&n))),
                    }
                }
                match self.debugfile.as_mut() {
                    Some(f) => {
                        let _ = f.write_all(lines.as_bytes());
                    }
                    None => {
                        self.flush_out();
                        let _ = self.ctx.stderr.write_all(lines.as_bytes());
                    }
                }
                empty
            }
        })
    }

    /// `\N` and `\&` in a regexp replacement.
    fn replacement(&self, rep: &[u8], s: &[u8], caps: &[Option<(usize, usize)>]) -> Vec<u8> {
        let mut out = Vec::with_capacity(rep.len());
        let mut i = 0;
        while i < rep.len() {
            if rep[i] == b'\\' && i + 1 < rep.len() {
                let c = rep[i + 1];
                if c.is_ascii_digit() || c == b'&' {
                    let k = if c == b'&' { 0 } else { (c - b'0') as usize };
                    if let Some(Some((a, e))) = caps.get(k) {
                        out.extend_from_slice(&s[*a..*e]);
                    }
                } else {
                    out.push(c);
                }
                i += 2;
            } else if rep[i] == b'\\' {
                i += 1;
            } else {
                out.push(rep[i]);
                i += 1;
            }
        }
        out
    }

    fn regex(&mut self, pat: &[u8]) -> Option<Rc<qregex::Regex>> {
        if let Some(r) = self.regex_cache.get(pat) {
            return r.clone();
        }
        let bre = emacs_to_bre(pat);
        let r = match qregex::Regex::new(&String::from_utf8_lossy(&bre), qregex::Syntax::Basic) {
            Ok(r) => Some(Rc::new(r)),
            Err(e) => {
                let msg = gnu_regex_message(&e.to_string());
                self.error(&format!("bad regular expression: `{}': {msg}", String::from_utf8_lossy(pat)));
                None
            }
        };
        self.regex_cache.insert(pat.to_vec(), r.clone());
        r
    }

    fn find_file(&self, name: &str) -> Option<(String, Vec<u8>)> {
        let direct = qcore::resolve(self.ctx.cwd, name);
        if let Ok(d) = std::fs::read(&direct) {
            return Some((name.to_string(), d));
        }
        let absolute = name.starts_with('/') || name.as_bytes().get(1) == Some(&b':');
        if absolute {
            return None;
        }
        let mut dirs = self.include_dirs.clone();
        if let Some(p) = self.ctx.var("M4PATH") {
            dirs.extend(p.split([';']).filter(|d| !d.is_empty()).map(|d| d.to_string()));
        }
        for d in dirs {
            let shown = format!("{}/{name}", d.trim_end_matches(['/', '\\']));
            if let Ok(data) = std::fs::read(qcore::resolve(self.ctx.cwd, &shown)) {
                return Some((shown, data));
            }
        }
        None
    }

    // -------------------------------------------------------- driving

    fn run_input(&mut self) -> Res<()> {
        while let Some(tok) = self.next_token()? {
            self.expand_token(tok, None)?;
        }
        Ok(())
    }

    /// End of input: m4wrap text (last registered first), then diversions.
    fn finish(&mut self) -> Res<()> {
        while let Some(w) = self.wrap.pop() {
            self.push_text(w);
            self.run_input()?;
        }
        self.div = 0;
        let keys: Vec<i64> = self.divs.keys().copied().collect();
        for k in keys {
            if k > 0 {
                if let Some(d) = self.divs.remove(&k) {
                    self.emit(&d);
                }
            }
        }
        Ok(())
    }

    // -------------------------------------------------------- frozen state

    fn freeze(&mut self, path: &str) -> std::io::Result<()> {
        let mut f = Vec::new();
        f.extend_from_slice(b"# This is a frozen state file generated by GNU M4 1.4.19\nV1\n");
        if self.lq != b"`" || self.rq != b"'" {
            f.extend_from_slice(format!("Q{},{}\n", self.lq.len(), self.rq.len()).as_bytes());
            f.extend_from_slice(&self.lq);
            f.extend_from_slice(&self.rq);
            f.push(b'\n');
        }
        if self.bc != b"#" || self.ec != b"\n" {
            f.extend_from_slice(format!("C{},{}\n", self.bc.len(), self.ec.len()).as_bytes());
            f.extend_from_slice(&self.bc);
            f.extend_from_slice(&self.ec);
            f.push(b'\n');
        }
        let mut names: Vec<&Vec<u8>> = self.syms.keys().collect();
        names.sort();
        for n in names {
            for d in &self.syms[n] {
                match d {
                    Def::Func(b) => {
                        f.extend_from_slice(format!("F{},{}\n", n.len(), b.name().len()).as_bytes());
                        f.extend_from_slice(n);
                        f.extend_from_slice(b.name().as_bytes());
                    }
                    Def::Text(t) => {
                        f.extend_from_slice(format!("T{},{}\n", n.len(), t.len()).as_bytes());
                        f.extend_from_slice(n);
                        f.extend_from_slice(t);
                    }
                }
                f.push(b'\n');
            }
        }
        for (k, d) in &self.divs {
            if *k > 0 && !d.is_empty() {
                f.extend_from_slice(format!("D{},{}\n", k, d.len()).as_bytes());
                f.extend_from_slice(d);
                f.push(b'\n');
            }
        }
        f.extend_from_slice(format!("D{},0\n\n", self.div).as_bytes());
        f.extend_from_slice(b"# End of frozen state file\n");
        std::fs::write(qcore::resolve(self.ctx.cwd, path), f)
    }

    fn reload(&mut self, path: &str) -> Result<(), String> {
        let data = std::fs::read(qcore::resolve(self.ctx.cwd, path)).map_err(|e| format!("cannot open `{path}': {}", qcore::strerror(&e)))?;
        let bad = || format!("ill-formed frozen file `{path}'");
        let mut i = 0;
        let read_line = |i: &mut usize| -> Option<Vec<u8>> {
            if *i >= data.len() {
                return None;
            }
            let e = data[*i..].iter().position(|&b| b == b'\n').map(|p| *i + p).unwrap_or(data.len());
            let l = data[*i..e].to_vec();
            *i = (e + 1).min(data.len() + 1);
            Some(l)
        };
        self.syms.clear();
        while let Some(line) = read_line(&mut i) {
            let Some(&kind) = line.first() else { continue };
            match kind {
                b'#' => {}
                b'V' => {}
                b'Q' | b'C' | b'F' | b'T' | b'D' => {
                    let spec = String::from_utf8_lossy(&line[1..]).into_owned();
                    let (a, b) = spec.split_once(',').ok_or_else(bad)?;
                    let (n1, n2): (i64, usize) = (a.parse().map_err(|_| bad())?, b.parse().map_err(|_| bad())?);
                    let l1 = if kind == b'D' { 0 } else { n1 as usize };
                    if i + l1 + n2 > data.len() {
                        return Err(bad());
                    }
                    let s1 = data[i..i + l1].to_vec();
                    let s2 = data[i + l1..i + l1 + n2].to_vec();
                    i += l1 + n2;
                    if data.get(i) == Some(&b'\n') {
                        i += 1;
                    }
                    match kind {
                        b'Q' => {
                            self.lq = s1;
                            self.rq = s2;
                        }
                        b'C' => {
                            self.bc = s1;
                            self.ec = s2;
                        }
                        b'F' => match Bi::by_name(&s2) {
                            Some(f) => self.syms.entry(s1).or_default().push(Def::Func(f)),
                            None => return Err(bad()),
                        },
                        b'T' => self.syms.entry(s1).or_default().push(Def::Text(Rc::from(s2))),
                        _ => {
                            if n2 > 0 {
                                self.divs.entry(n1).or_default().extend_from_slice(&s2);
                            }
                            self.div = n1;
                        }
                    }
                }
                _ => return Err(bad()),
            }
        }
        Ok(())
    }
}

enum Expansion {
    Text(Vec<u8>),
    Func(Bi),
}

// ------------------------------------------------------------ helpers

fn expand_ranges(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        if i + 2 < s.len() && s[i + 1] == b'-' {
            let (a, b) = (s[i], s[i + 2]);
            if a <= b {
                out.extend(a..=b);
            } else {
                out.extend((b..=a).rev());
            }
            i += 3;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    out
}

/// GNU m4 regexps (Emacs syntax: `+ ?` are operators, `\+ \?` literal,
/// `\{ \}` literal) as qregex basic syntax (GNU BRE).
fn emacs_to_bre(p: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(p.len() + 8);
    let mut i = 0;
    while i < p.len() {
        let c = p[i];
        match c {
            b'[' => {
                // Copy the bracket expression as is.
                let start = i;
                i += 1;
                if i < p.len() && p[i] == b'^' {
                    i += 1;
                }
                if i < p.len() && p[i] == b']' {
                    i += 1;
                }
                while i < p.len() && p[i] != b']' {
                    i += 1;
                }
                let end = (i + 1).min(p.len());
                o.extend_from_slice(&p[start..end]);
                i = end;
                continue;
            }
            b'\\' if i + 1 < p.len() => {
                let n = p[i + 1];
                match n {
                    b'+' | b'?' | b'{' | b'}' => o.push(n),
                    b'`' => o.push(b'^'),
                    b'\'' => o.push(b'$'),
                    _ => {
                        o.push(b'\\');
                        o.push(n);
                    }
                }
                i += 2;
                continue;
            }
            b'+' | b'?' => {
                o.push(b'\\');
                o.push(c);
            }
            b'{' | b'}' => o.push(c),
            _ => o.push(c),
        }
        i += 1;
    }
    o
}

fn gnu_regex_message(e: &str) -> String {
    let l = e.to_ascii_lowercase();
    if l.contains("paren") || l.contains("group") {
        "Unmatched ( or \\(".into()
    } else if l.contains("bracket") {
        "Unmatched [, [^, [:, [., or [=".into()
    } else if l.contains("backref") || l.contains("back reference") {
        "Invalid back reference".into()
    } else if l.contains("repetition") || l.contains("preceding") {
        "Invalid preceding regular expression".into()
    } else {
        e.to_string()
    }
}

fn fmt_radix(v: i32, radix: u32, width: usize) -> String {
    let neg = v < 0;
    let mut n = (v as i64).unsigned_abs();
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut s = Vec::new();
    if radix == 1 {
        // Unary: that many 1s.
        s = vec![b'1'; n as usize];
    } else {
        loop {
            s.push(digits[(n % radix as u64) as usize]);
            n /= radix as u64;
            if n == 0 {
                break;
            }
        }
        s.reverse();
    }
    let mut body = String::from_utf8(s).unwrap();
    while body.len() < width {
        body.insert(0, '0');
    }
    if neg { format!("-{body}") } else { body }
}

fn make_temp(cwd: &std::path::Path, tmpl: &str) -> Option<String> {
    let xs = tmpl.len() - tmpl.trim_end_matches('X').len();
    let base = &tmpl[..tmpl.len() - xs];
    let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1) ^ std::process::id() as u64;
    let chars = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    for _ in 0..100 {
        let mut name = base.to_string();
        for _ in 0..xs.max(1).min(xs) {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            name.push(chars[(seed % chars.len() as u64) as usize] as char);
        }
        let p = qcore::resolve(cwd, &name);
        if std::fs::OpenOptions::new().write(true).create_new(true).open(&p).is_ok() {
            return Some(name);
        }
        if xs == 0 {
            return None;
        }
    }
    None
}

// ------------------------------------------------------------ format

fn format_args(fmt: &[u8], args: &[Arg]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut ai = 0;
    let mut next = |ai: &mut usize| -> Vec<u8> {
        let v = args.get(*ai).map(|a| a.text.clone()).unwrap_or_default();
        *ai += 1;
        v
    };
    let num = |s: &[u8]| -> i64 {
        let t = String::from_utf8_lossy(s);
        let t = t.trim();
        if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
            i64::from_str_radix(h, 16).unwrap_or(0)
        } else {
            t.parse::<i64>().or_else(|_| t.parse::<f64>().map(|f| f as i64)).unwrap_or(0)
        }
    };
    let fnum = |s: &[u8]| -> f64 { String::from_utf8_lossy(s).trim().parse::<f64>().unwrap_or(0.0) };
    let mut i = 0;
    while i < fmt.len() {
        if fmt[i] != b'%' {
            out.push(fmt[i]);
            i += 1;
            continue;
        }
        i += 1;
        if i < fmt.len() && fmt[i] == b'%' {
            out.push(b'%');
            i += 1;
            continue;
        }
        let (mut left, mut plus, mut space, mut alt, mut zero) = (false, false, false, false, false);
        while i < fmt.len() {
            match fmt[i] {
                b'-' => left = true,
                b'+' => plus = true,
                b' ' => space = true,
                b'#' => alt = true,
                b'0' => zero = true,
                _ => break,
            }
            i += 1;
        }
        let mut width: Option<usize> = None;
        if i < fmt.len() && fmt[i] == b'*' {
            let w = num(&next(&mut ai));
            if w < 0 {
                left = true;
            }
            width = Some(w.unsigned_abs() as usize);
            i += 1;
        } else {
            let s = i;
            while i < fmt.len() && fmt[i].is_ascii_digit() {
                i += 1;
            }
            if i > s {
                width = std::str::from_utf8(&fmt[s..i]).ok().and_then(|x| x.parse().ok());
            }
        }
        let mut prec: Option<usize> = None;
        if i < fmt.len() && fmt[i] == b'.' {
            i += 1;
            if i < fmt.len() && fmt[i] == b'*' {
                let p = num(&next(&mut ai));
                prec = if p >= 0 { Some(p as usize) } else { None };
                i += 1;
            } else {
                let s = i;
                while i < fmt.len() && fmt[i].is_ascii_digit() {
                    i += 1;
                }
                prec = Some(std::str::from_utf8(&fmt[s..i]).ok().and_then(|x| x.parse().ok()).unwrap_or(0));
            }
        }
        while i < fmt.len() && matches!(fmt[i], b'h' | b'l' | b'L' | b'q' | b'j' | b'z' | b't') {
            i += 1;
        }
        if i >= fmt.len() {
            break;
        }
        let conv = fmt[i];
        i += 1;
        let body: Vec<u8> = match conv {
            b'd' | b'i' => {
                let v = num(&next(&mut ai)) as i32 as i64;
                let mut d = v.unsigned_abs().to_string();
                if let Some(p) = prec {
                    while d.len() < p {
                        d.insert(0, '0');
                    }
                }
                let sign = if v < 0 { "-" } else if plus { "+" } else if space { " " } else { "" };
                pad_num(sign, &d, width, left, zero && prec.is_none())
            }
            b'u' | b'o' | b'x' | b'X' => {
                let v = num(&next(&mut ai)) as i32 as u32;
                let mut d = match conv {
                    b'o' => format!("{v:o}"),
                    b'x' => format!("{v:x}"),
                    b'X' => format!("{v:X}"),
                    _ => v.to_string(),
                };
                if let Some(p) = prec {
                    while d.len() < p {
                        d.insert(0, '0');
                    }
                }
                let pre = if alt && v != 0 {
                    match conv {
                        b'o' => "0",
                        b'x' => "0x",
                        b'X' => "0X",
                        _ => "",
                    }
                } else {
                    ""
                };
                pad_num(pre, &d, width, left, zero && prec.is_none())
            }
            b'c' => {
                let v = num(&next(&mut ai));
                pad_str(&[v as u8], width, left)
            }
            b's' => {
                let mut s = next(&mut ai);
                if let Some(p) = prec {
                    s.truncate(p);
                }
                pad_str(&s, width, left)
            }
            b'f' | b'F' | b'e' | b'E' | b'g' | b'G' => {
                let v = fnum(&next(&mut ai));
                let p = prec.unwrap_or(6);
                let mut d = match conv {
                    b'f' | b'F' => format!("{:.*}", p, v.abs()),
                    b'e' | b'E' => c_exp(v.abs(), p, conv == b'E'),
                    _ => c_g(v.abs(), p.max(1), conv == b'G', alt),
                };
                if alt && !d.contains('.') && matches!(conv, b'f' | b'F') {
                    d.push('.');
                }
                let sign = if v < 0.0 { "-" } else if plus { "+" } else if space { " " } else { "" };
                pad_num(sign, &d, width, left, zero)
            }
            _ => Vec::new(),
        };
        out.extend_from_slice(&body);
    }
    out
}

fn pad_num(sign: &str, digits: &str, width: Option<usize>, left: bool, zero: bool) -> Vec<u8> {
    let len = sign.len() + digits.len();
    let w = width.unwrap_or(0);
    if len >= w {
        return format!("{sign}{digits}").into_bytes();
    }
    let pad = w - len;
    if left {
        format!("{sign}{digits}{}", " ".repeat(pad)).into_bytes()
    } else if zero {
        format!("{sign}{}{digits}", "0".repeat(pad)).into_bytes()
    } else {
        format!("{}{sign}{digits}", " ".repeat(pad)).into_bytes()
    }
}

fn pad_str(s: &[u8], width: Option<usize>, left: bool) -> Vec<u8> {
    let w = width.unwrap_or(0);
    if s.len() >= w {
        return s.to_vec();
    }
    let pad = vec![b' '; w - s.len()];
    if left { [s, &pad].concat() } else { [&pad[..], s].concat() }
}

fn c_exp(v: f64, p: usize, upper: bool) -> String {
    let s = format!("{:.*e}", p, v);
    let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
    let ev: i32 = e.parse().unwrap_or(0);
    let r = format!("{m}e{}{:02}", if ev < 0 { '-' } else { '+' }, ev.abs());
    if upper { r.to_uppercase() } else { r }
}

fn c_g(v: f64, p: usize, upper: bool, alt: bool) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let exp = v.abs().log10().floor() as i32;
    let r = if exp < -4 || exp >= p as i32 {
        let mut s = c_exp(v, p - 1, upper);
        if !alt {
            if let Some((m, e)) = s.split_once(if upper { 'E' } else { 'e' }) {
                let m = if m.contains('.') { m.trim_end_matches('0').trim_end_matches('.') } else { m };
                s = format!("{m}{}{e}", if upper { 'E' } else { 'e' });
            }
        }
        s
    } else {
        let decimals = (p as i32 - 1 - exp).max(0) as usize;
        let s = format!("{:.*}", decimals, v);
        if alt || !s.contains('.') { s } else { s.trim_end_matches('0').trim_end_matches('.').to_string() }
    };
    r
}

// ------------------------------------------------------------ eval

#[derive(Debug)]
enum EvalErr {
    DivZero,
    ModZero,
    Bad,
    BadInput,
    MissingParen,
    NegExp,
    Excess,
}

struct EvalP<'a> {
    s: &'a [u8],
    i: usize,
}

impl EvalP<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && WS.contains(&self.s[self.i]) {
            self.i += 1;
        }
    }
    fn eat(&mut self, op: &str) -> bool {
        self.ws();
        if self.s[self.i..].starts_with(op.as_bytes()) {
            // Don't take "<" from "<<" or "<=", "&" from "&&", etc.
            let after = self.s.get(self.i + op.len()).copied();
            let clash = match op {
                "<" => matches!(after, Some(b'<') | Some(b'=')),
                ">" => matches!(after, Some(b'>') | Some(b'=')),
                "&" => after == Some(b'&'),
                "|" => after == Some(b'|'),
                "*" => after == Some(b'*'),
                "=" => after == Some(b'='),
                "!" => after == Some(b'='),
                _ => false,
            };
            if clash {
                return false;
            }
            self.i += op.len();
            return true;
        }
        false
    }
    fn expr(&mut self) -> Result<i32, EvalErr> {
        self.lor()
    }
    fn lor(&mut self) -> Result<i32, EvalErr> {
        let mut v = self.land()?;
        while self.eat("||") {
            let r = self.land()?;
            v = (v != 0 || r != 0) as i32;
        }
        Ok(v)
    }
    fn land(&mut self) -> Result<i32, EvalErr> {
        let mut v = self.bor()?;
        while self.eat("&&") {
            let r = self.bor()?;
            v = (v != 0 && r != 0) as i32;
        }
        Ok(v)
    }
    fn bor(&mut self) -> Result<i32, EvalErr> {
        let mut v = self.bxor()?;
        while self.eat("|") {
            v |= self.bxor()?;
        }
        Ok(v)
    }
    fn bxor(&mut self) -> Result<i32, EvalErr> {
        let mut v = self.band()?;
        while self.eat("^") {
            v ^= self.band()?;
        }
        Ok(v)
    }
    fn band(&mut self) -> Result<i32, EvalErr> {
        let mut v = self.eq()?;
        while self.eat("&") {
            v &= self.eq()?;
        }
        Ok(v)
    }
    fn eq(&mut self) -> Result<i32, EvalErr> {
        let mut v = self.rel()?;
        loop {
            if self.eat("==") {
                v = (v == self.rel()?) as i32;
            } else if self.eat("!=") {
                v = (v != self.rel()?) as i32;
            } else {
                return Ok(v);
            }
        }
    }
    fn rel(&mut self) -> Result<i32, EvalErr> {
        let mut v = self.shift()?;
        loop {
            if self.eat("<=") {
                v = (v <= self.shift()?) as i32;
            } else if self.eat(">=") {
                v = (v >= self.shift()?) as i32;
            } else if self.eat("<") {
                v = (v < self.shift()?) as i32;
            } else if self.eat(">") {
                v = (v > self.shift()?) as i32;
            } else {
                return Ok(v);
            }
        }
    }
    fn shift(&mut self) -> Result<i32, EvalErr> {
        let mut v = self.add()?;
        loop {
            if self.eat("<<") {
                let r = self.add()?;
                v = v.wrapping_shl(r as u32 & 31);
            } else if self.eat(">>") {
                let r = self.add()?;
                v = v.wrapping_shr(r as u32 & 31);
            } else {
                return Ok(v);
            }
        }
    }
    fn add(&mut self) -> Result<i32, EvalErr> {
        let mut v = self.mul()?;
        loop {
            if self.eat("+") {
                v = v.wrapping_add(self.mul()?);
            } else if self.eat("-") {
                v = v.wrapping_sub(self.mul()?);
            } else {
                return Ok(v);
            }
        }
    }
    fn mul(&mut self) -> Result<i32, EvalErr> {
        let mut v = self.pow()?;
        loop {
            if self.eat("*") {
                v = v.wrapping_mul(self.pow()?);
            } else if self.eat("/") {
                let r = self.pow()?;
                if r == 0 {
                    return Err(EvalErr::DivZero);
                }
                v = v.wrapping_div(r);
            } else if self.eat("%") {
                let r = self.pow()?;
                if r == 0 {
                    return Err(EvalErr::ModZero);
                }
                v = v.wrapping_rem(r);
            } else {
                return Ok(v);
            }
        }
    }
    fn pow(&mut self) -> Result<i32, EvalErr> {
        let b = self.unary()?;
        if self.eat("**") {
            let e = self.pow()?;
            if e < 0 {
                return Err(EvalErr::NegExp);
            }
            let mut r: i32 = 1;
            for _ in 0..e {
                r = r.wrapping_mul(b);
            }
            return Ok(r);
        }
        Ok(b)
    }
    fn unary(&mut self) -> Result<i32, EvalErr> {
        if self.eat("+") {
            return self.unary();
        }
        if self.eat("-") {
            return Ok(self.unary()?.wrapping_neg());
        }
        if self.eat("~") {
            return Ok(!self.unary()?);
        }
        if self.eat("!") {
            return Ok((self.unary()? == 0) as i32);
        }
        self.primary()
    }
    fn primary(&mut self) -> Result<i32, EvalErr> {
        self.ws();
        if self.i >= self.s.len() {
            return Err(EvalErr::Bad);
        }
        if self.s[self.i] == b'(' {
            self.i += 1;
            let v = self.expr()?;
            self.ws();
            if self.i < self.s.len() && self.s[self.i] == b')' {
                self.i += 1;
                return Ok(v);
            }
            return Err(EvalErr::MissingParen);
        }
        let c = self.s[self.i];
        if !c.is_ascii_digit() {
            return Err(if c.is_ascii_graphic() && !b"+-*/%()<>=!&|^~".contains(&c) { EvalErr::BadInput } else { EvalErr::Bad });
        }
        // 0x hex, 0b binary, 0r radix:digits, 0 octal, decimal.
        let s = self.s;
        let mut i = self.i;
        let (radix, start) = if s[i] == b'0' && i + 1 < s.len() {
            match s[i + 1] {
                b'x' | b'X' => (16u32, i + 2),
                b'b' | b'B' => (2, i + 2),
                b'r' | b'R' => {
                    let mut j = i + 2;
                    let mut r = 0u32;
                    while j < s.len() && s[j].is_ascii_digit() {
                        r = r * 10 + (s[j] - b'0') as u32;
                        j += 1;
                    }
                    if j < s.len() && s[j] == b':' && (1..=36).contains(&r) {
                        (r, j + 1)
                    } else {
                        return Err(EvalErr::Bad);
                    }
                }
                _ => (8, i + 1),
            }
        } else {
            (10, i)
        };
        i = start;
        let mut v: i64 = 0;
        let mut any = radix == 8;
        while i < s.len() {
            let d = match s[i] {
                b'0'..=b'9' => (s[i] - b'0') as u32,
                b'a'..=b'z' => (s[i] - b'a') as u32 + 10,
                b'A'..=b'Z' => (s[i] - b'A') as u32 + 10,
                _ => break,
            };
            if d >= radix.max(if radix == 1 { 2 } else { radix }) {
                break;
            }
            v = v.wrapping_mul(radix as i64).wrapping_add(d as i64);
            any = true;
            i += 1;
        }
        if !any {
            return Err(EvalErr::Bad);
        }
        self.i = i;
        Ok(v as i32)
    }
}

fn eval_expr(s: &[u8]) -> Result<i32, EvalErr> {
    let mut p = EvalP { s, i: 0 };
    let v = p.expr()?;
    p.ws();
    if p.i < s.len() {
        let c = s[p.i];
        return Err(if c == b')' { EvalErr::Excess } else if c.is_ascii_graphic() && !b"+-*/%()<>=!&|^~".contains(&c) { EvalErr::BadInput } else { EvalErr::Bad });
    }
    Ok(v)
}

// ------------------------------------------------------------ main

const HELP: &str = "Usage: m4 [OPTION]... [FILE]...
Process macros in FILEs.  If no FILE or if FILE is `-', standard input
is read.

Operation modes:
      --help                   display this help and exit
      --version                output version information and exit
  -E, --fatal-warnings         once: warnings become errors, twice: stop
                               execution at first error
  -i, --interactive            unbuffer output, ignore interrupts
  -P, --prefix-builtins        force a `m4_' prefix to all builtins
  -Q, --quiet, --silent        suppress some warnings for builtins
      --warn-macro-sequence[=REGEXP]
                               warn if macro definition matches REGEXP

Preprocessor features:
  -D, --define=NAME[=VALUE]    define NAME as having VALUE, or empty
  -I, --include=DIRECTORY      append DIRECTORY to include path
  -s, --synclines              generate `#line NUM \"FILE\"' lines
  -U, --undefine=NAME          undefine NAME

Limits control:
  -g, --gnu                    override -G to re-enable GNU extensions
  -G, --traditional            suppress all GNU extensions
  -L, --nesting-limit=NUMBER   change nesting limit, 0 for unlimited [1024]

Frozen state files:
  -F, --freeze-state=FILE      produce a frozen state on FILE at end
  -R, --reload-state=FILE      reload a frozen state from FILE at start

Debugging:
  -d, --debug[=FLAGS]          set debug level (no FLAGS implies `aeq')
      --debugfile[=FILE]       redirect debug and trace output to FILE
  -l, --arglength=NUM          restrict macro tracing size
  -t, --trace=NAME             trace NAME when it is defined
";

pub fn m4(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut defines: Vec<(bool, String)> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut include_dirs: Vec<String> = Vec::new();
    let mut traces: Vec<String> = Vec::new();
    let (mut prefix, mut gnu, mut quiet, mut fatal) = (false, true, false, false);
    let mut debug: Option<u32> = None;
    let mut debugfile: Option<String> = None;
    let mut freeze: Option<String> = None;
    let mut reload: Option<String> = None;
    let mut nesting = 1024usize;
    let mut arglength = usize::MAX;
    let usage = |ctx: &mut Ctx, m: String| {
        let _ = writeln!(ctx.stderr, "m4: {m}");
        let _ = writeln!(ctx.stderr, "Try `m4 --help' for more information.");
        1
    };
    let mut i = 1;
    let mut only_files = false;
    while i < args.len() {
        let a = args[i].clone();
        i += 1;
        if only_files || a == "-" || !a.starts_with('-') {
            files.push(a);
            continue;
        }
        if a == "--" {
            only_files = true;
            continue;
        }
        if let Some(long) = a.strip_prefix("--") {
            let (name, val) = match long.split_once('=') {
                Some((n, v)) => (n.to_string(), Some(v.to_string())),
                None => (long.to_string(), None),
            };
            let takes = matches!(name.as_str(), "define" | "undefine" | "include" | "trace" | "arglength" | "nesting-limit" | "freeze-state" | "reload-state" | "word-regexp" | "hashsize" | "diversions");
            let val = if takes && val.is_none() {
                if i < args.len() {
                    i += 1;
                    Some(args[i - 1].clone())
                } else {
                    return usage(ctx, format!("option '--{name}' requires an argument"));
                }
            } else {
                val
            };
            let v = val.clone().unwrap_or_default();
            match name.as_str() {
                "define" => defines.push((true, v)),
                "undefine" => defines.push((false, v)),
                "include" => include_dirs.push(v),
                "trace" => traces.push(v),
                "prefix-builtins" => prefix = true,
                "traditional" => gnu = false,
                "gnu" => gnu = true,
                "quiet" | "silent" => quiet = true,
                "fatal-warnings" | "fatal-warning" => fatal = true,
                "synclines" | "interactive" | "warn-macro-sequence" | "safer" => {}
                "debug" => match parse_debug(&v) {
                    Some(f) => debug = Some(f),
                    None => return usage(ctx, format!("bad debug flags: `{v}'")),
                },
                "debugfile" | "error-output" => debugfile = Some(v),
                "arglength" => arglength = v.parse().unwrap_or(usize::MAX),
                "nesting-limit" => nesting = v.parse().unwrap_or(1024),
                "freeze-state" => freeze = Some(v),
                "reload-state" => reload = Some(v),
                "hashsize" | "diversions" => {}
                "word-regexp" => return usage(ctx, "--word-regexp is not supported".into()),
                "help" => {
                    let _ = ctx.stdout.write_all(HELP.as_bytes());
                    return 0;
                }
                "version" => {
                    let _ = writeln!(ctx.stdout, "m4 (GNU M4) 1.4.19 (qpsh)");
                    return 0;
                }
                _ => return usage(ctx, format!("unrecognized option '--{name}'")),
            }
            continue;
        }
        let chars: Vec<char> = a[1..].chars().collect();
        let mut k = 0;
        while k < chars.len() {
            let c = chars[k];
            k += 1;
            let mut arg = |ctx: &mut Ctx| -> Result<String, i32> {
                let r: String = chars[k..].iter().collect();
                if !r.is_empty() {
                    k = chars.len();
                    return Ok(r);
                }
                if i < args.len() {
                    i += 1;
                    return Ok(args[i - 1].clone());
                }
                Err(usage(ctx, format!("option requires an argument -- '{c}'")))
            };
            match c {
                'D' => match arg(ctx) {
                    Ok(v) => defines.push((true, v)),
                    Err(e) => return e,
                },
                'U' => match arg(ctx) {
                    Ok(v) => defines.push((false, v)),
                    Err(e) => return e,
                },
                'I' => match arg(ctx) {
                    Ok(v) => include_dirs.push(v),
                    Err(e) => return e,
                },
                't' => match arg(ctx) {
                    Ok(v) => traces.push(v),
                    Err(e) => return e,
                },
                'F' => match arg(ctx) {
                    Ok(v) => freeze = Some(v),
                    Err(e) => return e,
                },
                'R' => match arg(ctx) {
                    Ok(v) => reload = Some(v),
                    Err(e) => return e,
                },
                'o' => match arg(ctx) {
                    Ok(v) => debugfile = Some(v),
                    Err(e) => return e,
                },
                'l' => match arg(ctx) {
                    Ok(v) => arglength = v.parse().unwrap_or(usize::MAX),
                    Err(e) => return e,
                },
                'L' => match arg(ctx) {
                    Ok(v) => nesting = v.parse().unwrap_or(1024),
                    Err(e) => return e,
                },
                'B' | 'S' | 'T' | 'H' => {
                    if let Err(e) = arg(ctx) {
                        return e;
                    }
                }
                'W' => return usage(ctx, "-W (changeword) is not supported".into()),
                'd' => {
                    let r: String = chars[k..].iter().collect();
                    k = chars.len();
                    match parse_debug(&r) {
                        Some(f) => debug = Some(f),
                        None => return usage(ctx, format!("bad debug flags: `{r}'")),
                    }
                }
                'P' => prefix = true,
                'G' => gnu = false,
                'g' => gnu = true,
                'Q' => quiet = true,
                'E' => fatal = true,
                's' | 'i' | 'e' => {}
                _ => return usage(ctx, format!("invalid option -- '{c}'")),
            }
        }
    }
    let mut m = M4::new(ctx);
    m.prefix = prefix;
    m.gnu = gnu;
    m.quiet = quiet;
    m.fatal_warnings = fatal;
    m.nesting_limit = if nesting == 0 { usize::MAX } else { nesting };
    m.arglength = arglength;
    m.include_dirs = include_dirs;
    m.debug = debug.unwrap_or(0);
    if let Some(f) = &debugfile {
        if f.is_empty() {
            m.debugfile = None;
        } else {
            match std::fs::OpenOptions::new().create(true).append(true).open(qcore::resolve(m.ctx.cwd, f)) {
                Ok(h) => m.debugfile = Some(h),
                Err(e) => {
                    let _ = writeln!(m.ctx.stderr, "m4: cannot set debug file `{f}': {}", qcore::strerror(&e));
                    return 1;
                }
            }
        }
    }
    match &reload {
        Some(r) => {
            if let Err(e) = m.reload(r) {
                let _ = writeln!(m.ctx.stderr, "m4: {e}");
                return 1;
            }
            if m.gnu && !m.syms.contains_key(b"__gnu__".as_slice()) {
                m.syms.insert(b"__gnu__".to_vec(), vec![Def::Text(Rc::from(&b""[..]))]);
            }
        }
        None => m.define_builtins(),
    }
    for t in traces {
        m.traced.insert(t.into_bytes());
    }
    for (def, s) in defines {
        if def {
            let (n, v) = s.split_once('=').unwrap_or((&s, ""));
            m.define(n.as_bytes(), Def::Text(Rc::from(v.as_bytes())), false);
        } else {
            m.syms.remove(s.as_bytes());
        }
    }
    if files.is_empty() {
        files.push("-".into());
    }
    let r = (|| -> Res<()> {
        for f in &files {
            let data = if f == "-" {
                let mut v = Vec::new();
                let _ = m.ctx.stdin.read_to_end(&mut v);
                Some(("stdin".to_string(), v))
            } else {
                match std::fs::read(qcore::resolve(m.ctx.cwd, f)) {
                    Ok(d) => Some((f.clone(), d)),
                    Err(e) => {
                        m.flush_out();
                        let _ = writeln!(m.ctx.stderr, "m4: cannot open `{f}': {}", qcore::strerror(&e));
                        m.retcode = 1;
                        None
                    }
                }
            };
            if let Some((name, data)) = data {
                m.push_file(&name, data);
                m.run_input()?;
            }
        }
        if freeze.is_none() {
            m.finish()?;
        } else {
            // Freezing keeps diversions in the frozen file; m4wrap runs.
            while let Some(w) = m.wrap.pop() {
                m.push_text(w);
                m.run_input()?;
            }
        }
        Ok(())
    })();
    let code = match r {
        Ok(()) => m.retcode,
        Err(Stop::Exit(c)) => {
            m.divs.clear();
            if c == 1 && m.retcode == 0 { 1 } else { c }
        }
    };
    if let Some(f) = &freeze {
        if let Err(e) = m.freeze(f) {
            let _ = writeln!(m.ctx.stderr, "m4: cannot open `{f}': {}", qcore::strerror(&e));
            return 1;
        }
    }
    m.flush_out();
    code
}
