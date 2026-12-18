//! `m4` (GNU m4 1.4.19 compatible): macro expansion with GNU's
//! extensions, diversions, all builtins, Emacs-syntax regexps, eval,
//! format, tracing in GNU's format (autom4te parses it), synclines and
//! GNU's frozen state files (-F/-R).
//!
//! Behaviour, messages and exit statuses follow GNU m4 1.4.19, checked
//! case by case against it (crates/qpsh/tests/shell_cases.txt, m4-*).

use qcore::Ctx;
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::rc::Rc;

// ------------------------------------------------------------ builtins

macro_rules! builtins {
    ($($v:ident = $n:literal blind $b:literal gnu $g:literal),* $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        enum Bi { $($v),* }
        const ALL: &[Bi] = &[$(Bi::$v),*];
        impl Bi {
            fn name(self) -> &'static str { match self { $(Bi::$v => $n),* } }
            /// Recognised only when followed by '(' (GNU's "blind" macros).
            fn blind(self) -> bool { match self { $(Bi::$v => $b),* } }
            /// A GNU extension (not defined under -G).
            fn gnu(self) -> bool { match self { $(Bi::$v => $g),* } }
            fn by_name(s: &[u8]) -> Option<Bi> { match s { $(x if x == $n.as_bytes() => Some(Bi::$v),)* _ => None } }
        }
    };
}

builtins! {
    File = "__file__" blind false gnu true,
    Line = "__line__" blind false gnu true,
    Program = "__program__" blind false gnu true,
    Builtin = "builtin" blind true gnu true,
    Changecom = "changecom" blind false gnu false,
    Changequote = "changequote" blind false gnu false,
    Debugfile = "debugfile" blind false gnu true,
    Debugmode = "debugmode" blind false gnu true,
    Decr = "decr" blind true gnu false,
    Define = "define" blind true gnu false,
    Defn = "defn" blind true gnu false,
    Divert = "divert" blind false gnu false,
    Divnum = "divnum" blind false gnu false,
    Dnl = "dnl" blind false gnu false,
    Dumpdef = "dumpdef" blind false gnu false,
    Errprint = "errprint" blind true gnu false,
    Esyscmd = "esyscmd" blind true gnu true,
    Eval = "eval" blind true gnu false,
    Format = "format" blind true gnu true,
    Ifdef = "ifdef" blind true gnu false,
    Ifelse = "ifelse" blind true gnu false,
    Include = "include" blind true gnu false,
    Incr = "incr" blind true gnu false,
    Index = "index" blind true gnu false,
    Indir = "indir" blind true gnu true,
    Len = "len" blind true gnu false,
    M4exit = "m4exit" blind false gnu false,
    M4wrap = "m4wrap" blind true gnu false,
    Maketemp = "maketemp" blind true gnu false,
    Mkstemp = "mkstemp" blind true gnu false,
    Patsubst = "patsubst" blind true gnu true,
    Popdef = "popdef" blind true gnu false,
    Pushdef = "pushdef" blind true gnu false,
    Regexp = "regexp" blind true gnu true,
    Shift = "shift" blind true gnu false,
    Sinclude = "sinclude" blind true gnu false,
    Substr = "substr" blind true gnu false,
    Syscmd = "syscmd" blind true gnu false,
    Sysval = "sysval" blind false gnu false,
    Traceoff = "traceoff" blind false gnu false,
    Traceon = "traceon" blind false gnu false,
    Translit = "translit" blind true gnu false,
    Undefine = "undefine" blind true gnu false,
    Undivert = "undivert" blind false gnu false,
}

impl Bi {
    /// Builtins that receive builtin tokens (from defn) as arguments; for
    /// every other macro such an argument becomes the empty string.
    fn groks_macro_args(self) -> bool {
        matches!(self, Bi::Builtin | Bi::Define | Bi::Indir | Bi::Pushdef)
    }
}

#[derive(Clone)]
enum Def {
    Text(Rc<Body>),
    Func(Bi),
}

impl Def {
    fn text(b: &[u8]) -> Def {
        Def::from_vec(b.to_vec())
    }

    fn from_vec(v: Vec<u8>) -> Def {
        Def::Text(Rc::new(Body { text: v, segs: std::cell::OnceCell::new() }))
    }
}

/// A user macro's body, split into pieces at its first expansion.
struct Body {
    text: Vec<u8>,
    segs: std::cell::OnceCell<Vec<Seg>>,
}

impl std::ops::Deref for Body {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.text
    }
}

#[derive(Clone, Copy)]
enum Seg {
    Lit(usize, usize),
    Arg(usize),
    Count,
    Star,
    At,
}

/// Split a body at its `$` references (`$10` is argument ten in GNU mode,
/// `$1` then `0` with -G).
fn compile_body(body: &[u8], gnu: bool) -> Vec<Seg> {
    let mut segs = Vec::new();
    let mut lit = 0;
    let mut i = 0;
    while let Some(p) = body[i..].iter().position(|&b| b == b'$') {
        let d = i + p;
        let (seg, next) = match body.get(d + 1) {
            Some(&n @ b'0'..=b'9') => {
                let mut j = d + 1;
                let mut k = 0usize;
                if gnu {
                    while j < body.len() && body[j].is_ascii_digit() {
                        k = k.saturating_mul(10).saturating_add((body[j] - b'0') as usize);
                        j += 1;
                    }
                } else {
                    k = (n - b'0') as usize;
                    j += 1;
                }
                (Some(Seg::Arg(k)), j)
            }
            Some(b'#') => (Some(Seg::Count), d + 2),
            Some(b'*') => (Some(Seg::Star), d + 2),
            Some(b'@') => (Some(Seg::At), d + 2),
            _ => (None, d + 1),
        };
        if let Some(seg) = seg {
            if d > lit {
                segs.push(Seg::Lit(lit, d));
            }
            segs.push(seg);
            lit = next;
        }
        i = next;
        if i >= body.len() {
            break;
        }
    }
    if body.len() > lit {
        segs.push(Seg::Lit(lit, body.len()));
    }
    segs
}

fn take_arg(argv: &mut [Arg], k: usize) -> Vec<u8> {
    argv.get_mut(k).map(|x| std::mem::take(&mut x.text)).unwrap_or_default()
}

/// The first `a` or `b` in `h` (SSE2, 16 bytes at a time).
fn find2(h: &[u8], a: u8, b: u8) -> Option<usize> {
    let mut i = 0;
    #[cfg(target_arch = "x86_64")]
    // SAFETY: SSE2 is part of x86-64; loads stay within `h`.
    unsafe {
        use std::arch::x86_64::*;
        let (va, vb) = (_mm_set1_epi8(a as i8), _mm_set1_epi8(b as i8));
        while i + 16 <= h.len() {
            let v = _mm_loadu_si128(h.as_ptr().add(i) as *const __m128i);
            let m = _mm_movemask_epi8(_mm_or_si128(_mm_cmpeq_epi8(v, va), _mm_cmpeq_epi8(v, vb)));
            if m != 0 {
                return Some(i + m.trailing_zeros() as usize);
            }
            i += 16;
        }
    }
    h[i..].iter().position(|&c| c == a || c == b).map(|k| i + k)
}

/// A fast hasher for macro names (std's SipHash is slow for this).
#[derive(Default, Clone, Copy)]
struct Fx(u64);

impl std::hash::Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        const K: u64 = 0x51_7c_c1_b7_27_22_0a_95;
        let mut h = self.0;
        let mut c = bytes.chunks_exact(8);
        for ch in &mut c {
            h = (h.rotate_left(5) ^ u64::from_le_bytes(ch.try_into().unwrap())).wrapping_mul(K);
        }
        let r = c.remainder();
        if !r.is_empty() {
            let mut buf = [0u8; 8];
            buf[..r.len()].copy_from_slice(r);
            h = (h.rotate_left(5) ^ u64::from_le_bytes(buf)).wrapping_mul(K);
        }
        self.0 = h;
    }
}

type FxBuild = std::hash::BuildHasherDefault<Fx>;

// ------------------------------------------------------------ input

struct Source {
    data: Vec<u8>,
    pos: usize,
    /// Location: for a file its name and (counting newlines read) line;
    /// for text a macro produced, where that macro was called (GNU keeps
    /// it, so macros called from the text report that line).
    file: Option<Rc<str>>,
    line: usize,
    is_file: bool,
    /// A builtin token (from defn) instead of text.
    func: Option<Bi>,
}

impl Source {
    /// The line now. In a file, a newline belongs to the line it ends: the
    /// line advances only when the next character is read (as in GNU).
    fn cur_line(&self) -> usize {
        if self.is_file {
            self.line - (self.pos > 0 && self.data[self.pos - 1] == b'\n') as usize
        } else {
            self.line
        }
    }
}

/// A word read from the input: a range of the top source, or (when it
/// ran across input blocks) its own copy.
enum Word {
    Ref(usize, usize),
    Own(Vec<u8>),
}

/// Buffers kept for reuse: m4 makes and drops a buffer for every argument
/// and expansion, and the system allocator is slow at that.
const POOL_MAX: usize = 256;
const POOL_BUF_MAX: usize = 1 << 20;

fn is_word_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn is_word_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// A symbol: its definition stack, and whether it is traced (which, as
/// in GNU, survives undefine).
#[derive(Default)]
struct Sym {
    defs: Vec<Def>,
    traced: bool,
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

/// Unwinding: m4exit or a fatal error (message already printed).
enum Stop {
    Exit(i32),
}

type Res<T> = Result<T, Stop>;

enum Expansion {
    Text(Vec<u8>),
    Func(Bi),
}

enum DebugOut {
    Stderr,
    Discard,
    File(std::fs::File),
}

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
const DEBUG_V: u32 = 0x3FF;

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
            'V' => DEBUG_V,
            _ => return None,
        };
    }
    Some(f)
}

const WS: &[u8] = b" \t\n\r\x0b\x0c";

struct M4<'a, 'b> {
    ctx: &'a mut Ctx<'b>,
    syms: HashMap<Vec<u8>, Sym, FxBuild>,
    /// Bytes that start something other than plain text: word starts and
    /// the first bytes of the quote and comment delimiters (`spec_arg`
    /// adds the argument delimiters).
    spec_top: [bool; 256],
    spec_arg: [bool; 256],
    scratch: Vec<u8>,
    pool: Vec<Vec<u8>>,
    argv_pool: Vec<Vec<Arg>>,
    input: Vec<Source>,
    lq: Vec<u8>,
    rq: Vec<u8>,
    bc: Vec<u8>,
    ec: Vec<u8>,
    /// Current diversion; 0 is standard output, negative discards.
    div: i64,
    divs: BTreeMap<i64, Vec<u8>>,
    out: Vec<u8>,
    wrap: Vec<(Vec<u8>, Rc<str>, usize)>,
    include_dirs: Vec<String>,
    debug: u32,
    debugout: DebugOut,
    /// Pending trace line (GNU builds it before the call, prints after).
    tbuf: String,
    /// -E given once (1: diagnostics make the exit status 1) or more (2: stop).
    fatal_level: u8,
    quiet: bool,
    gnu: bool,
    prefix: bool,
    nesting_limit: usize,
    depth: usize,
    retcode: i32,
    sysval: i32,
    call_id: u64,
    regex_cache: HashMap<Vec<u8>, Option<Rc<qregex::Regex>>, FxBuild>,
    warned_backslash0: bool,
    /// Location of the macro call being executed (for messages).
    loc_file: Rc<str>,
    loc_line: usize,
    /// Where the last file ended (location once no file is being read).
    last_file: Rc<str>,
    last_line: usize,
    arglength: usize,
    synclines: bool,
    sync_line: usize,
    sync_file: Option<Rc<str>>,
    sync_sol: bool,
}

impl<'a, 'b> M4<'a, 'b> {
    fn new(ctx: &'a mut Ctx<'b>) -> Self {
        M4 {
            ctx,
            syms: HashMap::default(),
            spec_top: [false; 256],
            spec_arg: [false; 256],
            scratch: Vec::new(),
            pool: Vec::new(),
            argv_pool: Vec::new(),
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
            debugout: DebugOut::Stderr,
            tbuf: String::new(),
            fatal_level: 0,
            quiet: false,
            gnu: true,
            prefix: false,
            nesting_limit: 1024,
            depth: 0,
            retcode: 0,
            sysval: 0,
            call_id: 0,
            regex_cache: HashMap::default(),
            warned_backslash0: false,
            loc_file: Rc::from(""),
            loc_line: 0,
            last_file: Rc::from(""),
            last_line: 0,
            arglength: usize::MAX,
            synclines: false,
            sync_line: 0,
            sync_file: None,
            sync_sol: true,
        }
    }

    fn define_builtins(&mut self) {
        for &b in ALL {
            if b.gnu() && !self.gnu {
                continue;
            }
            let n = if self.prefix { format!("m4_{}", b.name()) } else { b.name().to_string() };
            self.syms.insert(n.into_bytes(), Sym { defs: vec![Def::Func(b)], traced: false });
        }
        let empty = || Sym { defs: vec![Def::text(b"")], traced: false };
        // qpsh is a POSIX environment, so m4 identifies as Unix (as the
        // MSYS2/Cygwin m4 it replaces does).
        if self.gnu {
            self.syms.insert(b"__gnu__".to_vec(), empty());
            self.syms.insert(b"__unix__".to_vec(), empty());
        } else {
            self.syms.insert(b"unix".to_vec(), empty());
        }
    }

    /// Recompute the special-byte tables (after the delimiters change).
    fn update_spec(&mut self) {
        let mut t = [false; 256];
        for c in 0..=255u8 {
            t[c as usize] = is_word_start(c);
        }
        if let Some(&c) = self.lq.first() {
            t[c as usize] = true;
        }
        if let Some(&c) = self.bc.first() {
            t[c as usize] = true;
        }
        if self.synclines {
            // Synclines are decided at the start of each output line.
            t[b'\n' as usize] = true;
        }
        self.spec_top = t;
        for c in [b'(', b')', b','] {
            t[c as usize] = true;
        }
        self.spec_arg = t;
    }

    // -------------------------------------------------------- messages

    fn flush_out(&mut self) {
        if !self.out.is_empty() {
            let _ = self.ctx.stdout.write_all(&self.out);
            self.out.clear();
        }
        let _ = self.ctx.stdout.flush();
    }

    fn message(&mut self, text: &str) {
        self.flush_out();
        let loc = if self.loc_file.is_empty() && self.loc_line == 0 { String::new() } else { format!("{}:{}:", self.loc_file, self.loc_line) };
        let _ = writeln!(self.ctx.stderr, "m4:{loc} {text}");
    }

    /// A non-fatal diagnostic (GNU's `M4ERROR ((warning_status, ...))`).
    fn diag(&mut self, text: &str) -> Res<()> {
        self.message(text);
        match self.fatal_level {
            0 => Ok(()),
            1 => {
                self.retcode = 1;
                Ok(())
            }
            _ => Err(Stop::Exit(1)),
        }
    }

    fn warn(&mut self, text: &str) -> Res<()> {
        self.diag(&format!("Warning: {text}"))
    }

    fn fatal(&mut self, text: &str) -> Stop {
        let (f, l) = self.cur_loc();
        self.loc_file = f;
        self.loc_line = l;
        self.message(&format!("ERROR: {text}"));
        Stop::Exit(1)
    }

    // -------------------------------------------------------- input

    /// Push text to be read next; `loc` is where it came from.
    fn push_text(&mut self, t: Vec<u8>, loc: (Rc<str>, usize)) {
        if t.is_empty() {
            self.recycle(t);
        } else {
            self.input.push(Source { data: t, pos: 0, file: Some(loc.0), line: loc.1, is_file: false, func: None });
        }
    }

    fn get_buf(&mut self) -> Vec<u8> {
        self.pool.pop().unwrap_or_default()
    }

    fn recycle(&mut self, mut v: Vec<u8>) {
        if v.capacity() > 0 && v.capacity() <= POOL_BUF_MAX && self.pool.len() < POOL_MAX {
            v.clear();
            self.pool.push(v);
        }
    }

    fn push_file(&mut self, name: &str, data: Vec<u8>) {
        self.input.push(Source { data, pos: 0, file: Some(Rc::from(name)), line: 1, is_file: true, func: None });
    }

    /// The location of the input being read: (file, line).
    fn cur_loc(&self) -> (Rc<str>, usize) {
        for s in self.input.iter().rev() {
            if let Some(f) = &s.file {
                return (f.clone(), s.cur_line());
            }
        }
        (self.last_file.clone(), self.last_line)
    }

    /// Drop exhausted sources.
    fn settle(&mut self) {
        while let Some(s) = self.input.last() {
            if s.func.is_some() || s.pos < s.data.len() {
                return;
            }
            if let (Some(f), true) = (&s.file, s.is_file) {
                self.last_file = f.clone();
                self.last_line = s.cur_line();
            }
            if let Some(s) = self.input.pop() {
                if !s.is_file {
                    self.recycle(s.data);
                }
            }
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
        if c == b'\n' && s.is_file {
            s.line += 1;
        }
        Some(c)
    }

    /// Does the input continue with `pat` (across sources)?
    fn looking_at(&self, pat: &[u8]) -> bool {
        if pat.is_empty() {
            return false;
        }
        let mut k = 0;
        for s in self.input.iter().rev() {
            if s.func.is_some() {
                return false;
            }
            for &b in &s.data[s.pos..] {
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

    /// Consume a run of plain bytes from the top source (which must be
    /// text, starting with a plain byte): its range.
    fn plain_run(&mut self, in_args: bool) -> (usize, usize) {
        let table = if in_args { &self.spec_arg } else { &self.spec_top };
        let s = self.input.last_mut().unwrap();
        let d = &s.data;
        let start = s.pos;
        let mut p = start;
        while p < d.len() && !table[d[p] as usize] {
            p += 1;
        }
        if s.is_file {
            s.line += count_nl(&d[start..p]);
        }
        s.pos = p;
        (start, p)
    }

    /// Output a range of the top source (without copying it first).
    fn emit_top(&mut self, a: usize, b: usize) {
        if self.synclines || self.div != 0 {
            let mut buf = std::mem::take(&mut self.scratch);
            buf.clear();
            buf.extend_from_slice(&self.input.last().unwrap().data[a..b]);
            self.emit(&buf);
            self.scratch = buf;
            return;
        }
        let d = &self.input.last().unwrap().data[a..b];
        self.out.extend_from_slice(d);
        if self.out.len() > 1 << 16 {
            let _ = self.ctx.stdout.write_all(&self.out);
            self.out.clear();
        }
    }

    fn at_comment(&self, c: u8) -> bool {
        self.bc.first() == Some(&c) && self.looking_at(&self.bc)
    }

    fn at_quote(&self, c: u8) -> bool {
        self.lq.first() == Some(&c) && self.looking_at(&self.lq)
    }

    /// A comment (the input is at its start): copied with its delimiters.
    fn read_comment_into(&mut self, dst: &mut Vec<u8>) -> Res<()> {
        dst.extend_from_slice(&self.bc);
        self.skip(self.bc.len());
        let e0 = self.ec[0];
        loop {
            self.settle();
            let Some(s) = self.input.last_mut() else { return Err(self.fatal("end of file in comment")) };
            if s.func.is_some() {
                self.input.pop();
                continue;
            }
            let d = &s.data;
            let start = s.pos;
            let p = d[start..].iter().position(|&b| b == e0).map_or(d.len(), |k| start + k);
            dst.extend_from_slice(&d[start..p]);
            if s.is_file {
                s.line += count_nl(&d[start..p]);
            }
            s.pos = p;
            if p == d.len() {
                continue;
            }
            if self.looking_at(&self.ec) {
                dst.extend_from_slice(&self.ec);
                self.skip(self.ec.len());
                return Ok(());
            }
            let c = self.next_byte().unwrap_or(0);
            dst.push(c);
        }
    }

    /// A quoted string (the input is at its start): the contents, one level
    /// of quotes removed. It may span input blocks; builtin tokens inside
    /// are dropped.
    fn read_quoted_into(&mut self, dst: &mut Vec<u8>) -> Res<()> {
        let (l0, r0) = (self.lq[0], self.rq[0]);
        if self.lq.len() == 1 && self.rq.len() == 1 {
            return self.read_quoted_1(dst, l0, r0);
        }
        self.skip(self.lq.len());
        let mut level = 1usize;
        loop {
            self.settle();
            let Some(s) = self.input.last_mut() else { return Err(self.fatal("end of file in string")) };
            if s.func.is_some() {
                self.input.pop();
                continue;
            }
            let d = &s.data;
            let start = s.pos;
            let p = d[start..].iter().position(|&b| b == l0 || b == r0).map_or(d.len(), |k| start + k);
            dst.extend_from_slice(&d[start..p]);
            if s.is_file {
                s.line += count_nl(&d[start..p]);
            }
            s.pos = p;
            if p == d.len() {
                continue;
            }
            if self.looking_at(&self.rq) {
                self.skip(self.rq.len());
                level -= 1;
                if level == 0 {
                    return Ok(());
                }
                dst.extend_from_slice(&self.rq);
            } else if self.looking_at(&self.lq) {
                self.skip(self.lq.len());
                level += 1;
                dst.extend_from_slice(&self.lq);
            } else {
                let c = self.next_byte().unwrap_or(0);
                dst.push(c);
            }
        }
    }

    /// read_quoted_into for one-byte quotes (the usual case): nesting is
    /// tracked while scanning (the close quote is checked first, as GNU
    /// does, so equal quotes don't nest).
    fn read_quoted_1(&mut self, dst: &mut Vec<u8>, l0: u8, r0: u8) -> Res<()> {
        self.next_byte();
        let mut level = 1usize;
        loop {
            self.settle();
            let Some(s) = self.input.last_mut() else { return Err(self.fatal("end of file in string")) };
            if s.func.is_some() {
                self.input.pop();
                continue;
            }
            let d = &s.data[..];
            let start = s.pos;
            let mut p = start;
            let mut done = false;
            while let Some(k) = find2(&d[p..], l0, r0) {
                p += k;
                if d[p] == r0 {
                    level -= 1;
                    if level == 0 {
                        done = true;
                        break;
                    }
                } else {
                    level += 1;
                }
                p += 1;
            }
            if !done {
                p = d.len();
            }
            dst.extend_from_slice(&d[start..p]);
            if s.is_file {
                s.line += count_nl(&d[start..p]);
            }
            if done {
                s.pos = p + 1;
                return Ok(());
            }
            s.pos = p;
        }
    }

    /// A word (the input is at a word start). A word continues into the
    /// next input block (GNU reads across them: `define(a,b)a()c` reads
    /// the word `bc`).
    fn word(&mut self) -> Word {
        let s = self.input.last_mut().unwrap();
        let start = s.pos;
        let mut e = start;
        while e < s.data.len() && is_word_char(s.data[e]) {
            e += 1;
        }
        s.pos = e;
        if e < s.data.len() {
            return Word::Ref(start, e);
        }
        let mut w = s.data[start..e].to_vec();
        while let Some(b) = self.peek() {
            if !is_word_char(b) {
                break;
            }
            w.push(b);
            self.next_byte();
        }
        Word::Own(w)
    }

    fn word_bytes<'w>(&'w self, w: &'w Word) -> &'w [u8] {
        match w {
            Word::Ref(a, b) => &self.input.last().unwrap().data[*a..*b],
            Word::Own(v) => v,
        }
    }

    /// A word: a macro call, or text appended to `dst` (None: output).
    /// A `Word::Ref` stays valid here: its source isn't exhausted, so
    /// nothing pops it before the word is used.
    fn do_word(&mut self, dst: Option<&mut Vec<u8>>) -> Res<()> {
        let w = self.word();
        let found = self.syms.get(self.word_bytes(&w)).and_then(|s| s.defs.last().map(|d| (d.clone(), s.traced)));
        let call = match &found {
            None => false,
            Some((Def::Func(b), _)) if b.blind() => self.peek() == Some(b'('),
            Some(_) => true,
        };
        if !call {
            match (dst, &w) {
                (Some(t), _) => t.extend_from_slice(self.word_bytes(&w)),
                (None, Word::Ref(a, b)) => self.emit_top(*a, *b),
                (None, Word::Own(v)) => self.emit(v),
            }
            return Ok(());
        }
        let mut name = self.get_buf();
        name.extend_from_slice(self.word_bytes(&w));
        let (def, traced) = found.unwrap();
        self.call_macro(name, def, traced)
    }

    /// Read and expand input until it ends, sending text to the output.
    fn run_input(&mut self) -> Res<()> {
        loop {
            self.settle();
            let Some(top) = self.input.last() else { return Ok(()) };
            if top.func.is_some() {
                // A builtin token in the output is discarded.
                self.input.pop();
                continue;
            }
            let c = top.data[top.pos];
            if !self.spec_top[c as usize] {
                let (a, b) = self.plain_run(false);
                self.emit_top(a, b);
            } else if self.at_comment(c) {
                let mut buf = std::mem::take(&mut self.scratch);
                buf.clear();
                self.read_comment_into(&mut buf)?;
                self.emit(&buf);
                self.scratch = buf;
            } else if is_word_start(c) {
                self.do_word(None)?;
            } else if self.at_quote(c) {
                let mut buf = std::mem::take(&mut self.scratch);
                buf.clear();
                self.read_quoted_into(&mut buf)?;
                self.emit(&buf);
                self.scratch = buf;
            } else {
                self.next_byte();
                self.emit(&[c]);
            }
        }
    }

    /// The arguments of a call, appended to `args`.
    fn collect_args(&mut self, args: &mut Vec<Arg>) -> Res<()> {
        self.next_byte(); // '('
        loop {
            // Leading unquoted whitespace is skipped.
            loop {
                self.settle();
                match self.input.last() {
                    Some(s) if s.func.is_none() && WS.contains(&s.data[s.pos]) => {
                        self.next_byte();
                    }
                    _ => break,
                }
            }
            let mut text = self.get_buf();
            let mut func = None;
            let mut level = 0usize;
            loop {
                self.settle();
                let Some(top) = self.input.last() else { return Err(self.fatal("end of file in argument list")) };
                if let Some(f) = top.func {
                    self.input.pop();
                    func = Some(f);
                    continue;
                }
                let c = top.data[top.pos];
                if !self.spec_arg[c as usize] {
                    let (a, b) = self.plain_run(true);
                    text.extend_from_slice(&self.input.last().unwrap().data[a..b]);
                } else if self.at_comment(c) {
                    self.read_comment_into(&mut text)?;
                } else if is_word_start(c) {
                    self.do_word(Some(&mut text))?;
                } else if self.at_quote(c) {
                    self.read_quoted_into(&mut text)?;
                } else {
                    self.next_byte();
                    match c {
                        b'(' => {
                            level += 1;
                            text.push(c);
                        }
                        b')' if level == 0 => {
                            args.push(Arg { text, func });
                            return Ok(());
                        }
                        b')' => {
                            level -= 1;
                            text.push(c);
                        }
                        b',' if level == 0 => {
                            args.push(Arg { text, func });
                            break;
                        }
                        _ => text.push(c),
                    }
                }
            }
        }
    }

    // -------------------------------------------------------- output

    fn emit(&mut self, b: &[u8]) {
        if self.div < 0 || b.is_empty() {
            return;
        }
        if self.synclines {
            self.emit_synced(b);
            return;
        }
        self.emit_raw(b);
    }

    fn emit_raw(&mut self, b: &[u8]) {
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

    /// `-s`: `#line N "FILE"` before output that is out of step with the
    /// input (checked only at the start of output lines, as GNU does).
    fn emit_synced(&mut self, b: &[u8]) {
        if self.sync_sol {
            self.sync_sol = false;
            self.sync_line += 1;
            let (file, line) = self.cur_loc();
            let file_changed = self.sync_file.as_deref() != Some(&*file);
            if self.sync_line != line || file_changed {
                let mut d = format!("#line {line}");
                if file_changed {
                    d.push_str(&format!(" \"{file}\""));
                    self.sync_file = Some(file);
                }
                d.push('\n');
                self.emit_raw(d.as_bytes());
                self.sync_line = line;
            }
        }
        self.emit_raw(b);
        if b.contains(&b'\n') {
            self.sync_sol = true;
        }
    }

    fn lookup(&self, name: &[u8]) -> Option<Def> {
        self.syms.get(name).and_then(|s| s.defs.last().cloned())
    }

    fn quote(&self, s: &[u8]) -> Vec<u8> {
        let mut v = Vec::with_capacity(s.len() + self.lq.len() + self.rq.len());
        v.extend_from_slice(&self.lq);
        v.extend_from_slice(s);
        v.extend_from_slice(&self.rq);
        v
    }

    fn call_macro(&mut self, name: Vec<u8>, def: Def, sym_traced: bool) -> Res<()> {
        let (file, line) = self.cur_loc();
        if self.depth >= self.nesting_limit {
            self.loc_file = file;
            self.loc_line = line;
            let lim = self.nesting_limit;
            self.message(&format!("recursion limit of {lim} exceeded, use -L<N> to change it"));
            return Err(Stop::Exit(1));
        }
        self.depth += 1;
        let traced = sym_traced || self.debug & DEBUG_T != 0;
        self.call_id += 1;
        let id = self.call_id;
        if traced && self.debug & DEBUG_C != 0 {
            let head = self.trace_head(&file, line, id);
            self.tbuf = format!("{head}{} ...", String::from_utf8_lossy(&name));
            self.trace_flush();
        }
        let mut argv = self.argv_pool.pop().unwrap_or_default();
        argv.push(Arg::text(name));
        if self.peek() == Some(b'(') {
            self.collect_args(&mut argv)?;
        }
        if !matches!(def, Def::Func(b) if b.groks_macro_args()) {
            strip_funcs(&mut argv[1..]);
        }
        self.loc_file = file.clone();
        self.loc_line = line;
        if traced {
            self.trace_pre(&file, line, id, &argv);
        }
        let result = match def {
            Def::Text(body) => Expansion::Text(self.substitute(&body, &argv)),
            Def::Func(b) => self.builtin(b, &mut argv)?,
        };
        if traced {
            self.trace_post(&file, line, id, &argv, &result);
        }
        for a in argv.drain(..) {
            self.recycle(a.text);
        }
        if self.argv_pool.len() < POOL_MAX {
            self.argv_pool.push(argv);
        }
        match result {
            Expansion::Text(t) => self.push_text(t, (file, line)),
            Expansion::Func(b) => self.input.push(Source { data: Vec::new(), pos: 0, file: None, line: 0, is_file: false, func: Some(b) }),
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

    fn trace_pre(&mut self, file: &str, line: usize, id: u64, argv: &[Arg]) {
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
        self.tbuf = t;
        if self.debug & DEBUG_C != 0 {
            self.tbuf.push_str(" -> ???");
            self.trace_flush();
        }
    }

    fn trace_post(&mut self, file: &str, line: usize, id: u64, argv: &[Arg], result: &Expansion) {
        if self.debug & DEBUG_C != 0 {
            let h = self.trace_head(file, line, id);
            self.tbuf.push_str(&h);
            self.tbuf.push_str(&String::from_utf8_lossy(&argv[0].text));
            if argv.len() > 1 {
                self.tbuf.push_str("(...)");
            }
        }
        if self.debug & DEBUG_E != 0 {
            if let Expansion::Text(x) = result {
                if !x.is_empty() {
                    let x = self.truncate(x);
                    let x = if self.debug & DEBUG_Q != 0 { self.quote(&x) } else { x };
                    self.tbuf.push_str(" -> ");
                    self.tbuf.push_str(&String::from_utf8_lossy(&x));
                }
            }
        }
        self.trace_flush();
    }

    fn trace_flush(&mut self) {
        let mut line = std::mem::take(&mut self.tbuf);
        line.push('\n');
        self.debug_write(line.as_bytes());
    }

    fn debug_write(&mut self, b: &[u8]) {
        match &mut self.debugout {
            DebugOut::File(f) => {
                let _ = f.write_all(b);
            }
            DebugOut::Discard => {}
            DebugOut::Stderr => {
                self.flush_out();
                let _ = self.ctx.stderr.write_all(b);
            }
        }
    }

    fn set_debugfile(&mut self, f: Option<&str>) -> Result<(), String> {
        self.debugout = match f {
            None => DebugOut::Stderr,
            Some("") => DebugOut::Discard,
            Some(f) => match std::fs::OpenOptions::new().create(true).append(true).open(qcore::resolve(self.ctx.cwd, f)) {
                Ok(h) => DebugOut::File(h),
                Err(e) => return Err(format!("cannot set debug file `{f}': {}", qcore::strerror(&e))),
            },
        };
        Ok(())
    }

    /// $0..$N, $#, $*, $@ in a user macro's body: one allocation of the
    /// exact size, then copies.
    fn substitute(&mut self, body: &Body, argv: &[Arg]) -> Vec<u8> {
        let segs = body.segs.get_or_init(|| compile_body(&body.text, self.gnu));
        let rest = &argv[1..];
        let all: usize = rest.iter().map(|a| a.text.len() + 1).sum();
        let quoted = all + rest.len() * (self.lq.len() + self.rq.len());
        let mut n = 0;
        for seg in segs {
            n += match *seg {
                Seg::Lit(a, b) => b - a,
                Seg::Arg(k) => argv.get(k).map_or(0, |a| a.text.len()),
                Seg::Count => 20,
                Seg::Star => all,
                Seg::At => quoted,
            };
        }
        let mut out = self.get_buf();
        out.reserve(n);
        for seg in segs {
            match *seg {
                Seg::Lit(a, b) => out.extend_from_slice(&body.text[a..b]),
                Seg::Arg(k) => {
                    if let Some(a) = argv.get(k) {
                        out.extend_from_slice(&a.text);
                    }
                }
                Seg::Count => out.extend_from_slice(rest.len().to_string().as_bytes()),
                Seg::Star | Seg::At => {
                    for (k, a) in rest.iter().enumerate() {
                        if k > 0 {
                            out.push(b',');
                        }
                        if matches!(seg, Seg::At) {
                            out.extend_from_slice(&self.lq);
                            out.extend_from_slice(&a.text);
                            out.extend_from_slice(&self.rq);
                        } else {
                            out.extend_from_slice(&a.text);
                        }
                    }
                }
            }
        }
        out
    }

    // -------------------------------------------------------- builtins

    /// GNU's bad_argc: warns (unless -Q); true when there are too few.
    fn bad_argc(&mut self, name: &[u8], argc: usize, min: usize, max: usize) -> Res<bool> {
        if argc < min {
            if !self.quiet {
                self.warn(&format!("too few arguments to builtin `{}'", String::from_utf8_lossy(name)))?;
            }
            return Ok(true);
        }
        if argc > max && !self.quiet {
            self.warn(&format!("excess arguments to builtin `{}' ignored", String::from_utf8_lossy(name)))?;
        }
        Ok(false)
    }

    /// GNU's numeric_arg (strtol, base 10).
    fn numeric(&mut self, name: &[u8], s: &[u8]) -> Res<Option<i64>> {
        let n = String::from_utf8_lossy(name).into_owned();
        if s.is_empty() {
            self.diag(&format!("empty string treated as 0 in builtin `{n}'"))?;
            return Ok(Some(0));
        }
        let (v, used, overflow) = c_strtol(s);
        if used != s.len() {
            self.diag(&format!("non-numeric argument to builtin `{n}'"))?;
            return Ok(None);
        }
        if WS.contains(&s[0]) {
            self.diag(&format!("leading whitespace ignored in builtin `{n}'"))?;
        } else if overflow {
            self.diag(&format!("numeric overflow detected in builtin `{n}'"))?;
        }
        Ok(Some(v))
    }

    fn define(&mut self, name: &[u8], value: Def, push: bool) {
        let e = &mut self.syms.entry(name.to_vec()).or_default().defs;
        if push || e.is_empty() {
            e.push(value);
        } else {
            *e.last_mut().unwrap() = value;
        }
    }

    fn undefine(&mut self, name: &[u8]) {
        if let Some(sym) = self.syms.get_mut(name) {
            sym.defs.clear();
            if !sym.traced {
                self.syms.remove(name);
            }
        }
    }

    fn set_trace(&mut self, name: &[u8], on: bool) {
        if on {
            self.syms.entry(name.to_vec()).or_default().traced = true;
        } else if let Some(sym) = self.syms.get_mut(name) {
            sym.traced = false;
            if sym.defs.is_empty() {
                self.syms.remove(name);
            }
        }
    }

    fn call_indirect(&mut self, def: Def, mut sub: Vec<Arg>) -> Res<Expansion> {
        match def {
            Def::Text(body) => {
                strip_funcs(&mut sub[1..]);
                Ok(Expansion::Text(self.substitute(&body, &sub)))
            }
            Def::Func(f) => {
                if !f.groks_macro_args() {
                    strip_funcs(&mut sub[1..]);
                }
                self.builtin(f, &mut sub)
            }
        }
    }

    fn builtin(&mut self, b: Bi, argv: &mut [Arg]) -> Res<Expansion> {
        let name = &argv[0].text;
        let argc = argv.len() - 1;
        let a = |k: usize| -> &[u8] { argv.get(k).map(|x| x.text.as_slice()).unwrap_or(b"") };
        let empty = Expansion::Text(Vec::new());
        let text = |v: Vec<u8>| Expansion::Text(v);
        Ok(match b {
            Bi::Define | Bi::Pushdef => {
                if self.bad_argc(name, argc, 1, 2)? {
                    return Ok(empty);
                }
                let value = match argv.get_mut(2) {
                    Some(Arg { func: Some(f), .. }) => Def::Func(*f),
                    Some(x) => Def::from_vec(std::mem::take(&mut x.text)),
                    None => Def::text(b""),
                };
                self.define(&argv[1].text, value, b == Bi::Pushdef);
                empty
            }
            Bi::Undefine => {
                self.bad_argc(name, argc, 1, usize::MAX)?;
                for x in &argv[1..] {
                    self.undefine(&x.text);
                }
                empty
            }
            Bi::Popdef => {
                self.bad_argc(name, argc, 1, usize::MAX)?;
                for x in &argv[1..] {
                    if let Some(sym) = self.syms.get_mut(&x.text) {
                        sym.defs.pop();
                        if sym.defs.is_empty() && !sym.traced {
                            self.syms.remove(&x.text);
                        }
                    }
                }
                empty
            }
            Bi::Defn => {
                if self.bad_argc(name, argc, 1, usize::MAX)? {
                    return Ok(empty);
                }
                if argc == 1 {
                    if let Some(Def::Func(f)) = self.lookup(a(1)) {
                        return Ok(Expansion::Func(f));
                    }
                }
                let mut out = Vec::new();
                for x in &argv[1..] {
                    match self.lookup(&x.text) {
                        Some(Def::Text(t)) => out.extend_from_slice(&self.quote(&t)),
                        Some(Def::Func(f)) => self.warn(&format!("cannot concatenate builtin `{}'", f.name()))?,
                        None => {}
                    }
                }
                text(out)
            }
            Bi::Indir => {
                if self.bad_argc(name, argc, 1, usize::MAX)? {
                    return Ok(empty);
                }
                match self.lookup(a(1)) {
                    None => {
                        self.diag(&format!("undefined macro `{}'", String::from_utf8_lossy(a(1))))?;
                        empty
                    }
                    Some(def) => {
                        let sub: Vec<Arg> = argv[1..].iter_mut().map(|x| Arg { text: std::mem::take(&mut x.text), func: x.func }).collect();
                        self.call_indirect(def, sub)?
                    }
                }
            }
            Bi::Builtin => {
                if self.bad_argc(name, argc, 1, usize::MAX)? {
                    return Ok(empty);
                }
                match Bi::by_name(a(1)).filter(|f| self.gnu || !f.gnu()) {
                    None => {
                        self.diag(&format!("undefined builtin `{}'", String::from_utf8_lossy(a(1))))?;
                        empty
                    }
                    Some(f) => {
                        let sub: Vec<Arg> = argv[1..].iter_mut().map(|x| Arg { text: std::mem::take(&mut x.text), func: x.func }).collect();
                        self.call_indirect(Def::Func(f), sub)?
                    }
                }
            }
            Bi::Ifdef => {
                if self.bad_argc(name, argc, 2, 3)? {
                    return Ok(empty);
                }
                let k = if self.lookup(a(1)).is_some() { 2 } else { 3 };
                text(take_arg(argv, k))
            }
            Bi::Ifelse => {
                if argc == 1 {
                    return Ok(empty);
                }
                if self.bad_argc(name, argc, 3, usize::MAX)? {
                    return Ok(empty);
                }
                let mut k = 1;
                let pick = loop {
                    if a(k) == a(k + 1) {
                        break Some(k + 2);
                    }
                    match argc + 1 - k {
                        3 => break None,
                        4 => break Some(k + 3),
                        _ => k += 3,
                    }
                };
                match pick {
                    Some(k) => text(take_arg(argv, k)),
                    None => empty,
                }
            }
            Bi::Shift => {
                if self.bad_argc(name, argc, 1, usize::MAX)? {
                    return Ok(empty);
                }
                let mut out = Vec::new();
                for (k, x) in argv.iter().skip(2).enumerate() {
                    if k > 0 {
                        out.push(b',');
                    }
                    out.extend_from_slice(&self.quote(&x.text));
                }
                text(out)
            }
            Bi::Changequote => {
                self.bad_argc(name, argc, 0, 2)?;
                if argc == 0 {
                    self.lq = b"`".to_vec();
                    self.rq = b"'".to_vec();
                } else {
                    self.lq = a(1).to_vec();
                    self.rq = if argc >= 2 && !a(2).is_empty() { a(2).to_vec() } else { b"'".to_vec() };
                    if self.lq.is_empty() {
                        self.rq.clear();
                    }
                }
                self.update_spec();
                empty
            }
            Bi::Changecom => {
                self.bad_argc(name, argc, 0, 2)?;
                if argc == 0 {
                    self.bc.clear();
                    self.ec.clear();
                } else {
                    self.bc = a(1).to_vec();
                    self.ec = if argc >= 2 && !a(2).is_empty() { a(2).to_vec() } else { b"\n".to_vec() };
                    if self.bc.is_empty() {
                        self.ec.clear();
                    }
                }
                self.update_spec();
                empty
            }
            Bi::Dnl => {
                self.bad_argc(name, argc, 0, 0)?;
                while let Some(c) = self.next_byte() {
                    if c == b'\n' {
                        break;
                    }
                }
                empty
            }
            Bi::Divert => {
                self.bad_argc(name, argc, 0, 1)?;
                let n = if argc >= 1 { self.numeric(name, a(1))? } else { Some(0) };
                if let Some(n) = n {
                    self.div = n;
                }
                empty
            }
            Bi::Divnum => {
                self.bad_argc(name, argc, 0, 0)?;
                text(self.div.to_string().into_bytes())
            }
            Bi::Undivert => {
                if argc == 0 {
                    let keys: Vec<i64> = self.divs.keys().copied().filter(|&k| k != self.div).collect();
                    for k in keys {
                        self.insert_diversion(k);
                    }
                } else {
                    for x in &argv[1..] {
                        let (n, used, _) = c_strtol(&x.text);
                        if used == x.text.len() && !x.text.first().is_some_and(|c| WS.contains(c)) {
                            self.insert_diversion(n);
                        } else if !self.gnu {
                            self.diag(&format!("non-numeric argument to builtin `{}'", String::from_utf8_lossy(name)))?;
                        } else {
                            let s = String::from_utf8_lossy(&x.text).into_owned();
                            match self.find_file(&s) {
                                Ok((_, d)) => self.emit(&d),
                                Err(e) => self.diag(&format!("cannot undivert `{s}': {e}"))?,
                            }
                        }
                    }
                }
                empty
            }
            Bi::Include | Bi::Sinclude => {
                if self.bad_argc(name, argc, 1, 1)? {
                    return Ok(empty);
                }
                let f = String::from_utf8_lossy(a(1)).into_owned();
                match self.find_file(&f) {
                    Ok((path, data)) => self.push_file(&path, data),
                    Err(e) => {
                        if b == Bi::Include {
                            self.diag(&format!("cannot open `{f}': {e}"))?;
                            self.retcode = 1;
                        }
                    }
                }
                empty
            }
            Bi::Len => {
                if self.bad_argc(name, argc, 1, 1)? {
                    return Ok(empty);
                }
                text(a(1).len().to_string().into_bytes())
            }
            Bi::Index => {
                if self.bad_argc(name, argc, 2, 2)? {
                    return Ok(text(b"0".to_vec()));
                }
                let (h, n) = (a(1), a(2));
                let pos = if n.is_empty() { Some(0) } else { h.windows(n.len()).position(|w| w == n) };
                text(pos.map(|p| p as i64).unwrap_or(-1).to_string().into_bytes())
            }
            Bi::Substr => {
                if self.bad_argc(name, argc, 2, 3)? {
                    return Ok(text(a(1).to_vec()));
                }
                let s = a(1);
                let Some(start) = self.numeric(name, a(2))? else { return Ok(empty) };
                let len = if argc >= 3 {
                    match self.numeric(name, a(3))? {
                        Some(l) => l,
                        None => return Ok(empty),
                    }
                } else {
                    s.len() as i64
                };
                let (start, len) = (start as i32 as i64, len as i32 as i64);
                if start < 0 || len <= 0 || start as usize >= s.len() {
                    return Ok(empty);
                }
                let st = start as usize;
                let end = (st + len as usize).min(s.len());
                text(s[st..end].to_vec())
            }
            Bi::Translit => {
                if self.bad_argc(name, argc, 2, 3)? {
                    return Ok(text(a(1).to_vec()));
                }
                let from = expand_ranges(a(2));
                let to = expand_ranges(a(3));
                let mut map: [i16; 256] = [-2; 256];
                for (k, &c) in from.iter().enumerate() {
                    if map[c as usize] == -2 {
                        map[c as usize] = to.get(k).map(|&t| t as i16).unwrap_or(-1);
                    }
                }
                text(
                    a(1).iter()
                        .filter_map(|&c| match map[c as usize] {
                            -2 => Some(c),
                            -1 => None,
                            t => Some(t as u8),
                        })
                        .collect(),
                )
            }
            Bi::Regexp => {
                if self.bad_argc(name, argc, 2, 3)? {
                    return Ok(text(b"0".to_vec()));
                }
                let Some(re) = self.regex(a(2))? else { return Ok(empty) };
                let s = a(1);
                match re.captures_at(s, 0) {
                    None => text(if argc >= 3 { Vec::new() } else { b"-1".to_vec() }),
                    Some(caps) => {
                        if argc >= 3 {
                            text(self.replacement(a(3), s, &caps)?)
                        } else {
                            text(caps[0].map(|c| c.0).unwrap_or(0).to_string().into_bytes())
                        }
                    }
                }
            }
            Bi::Patsubst => {
                if self.bad_argc(name, argc, 2, 3)? {
                    return Ok(text(a(1).to_vec()));
                }
                let Some(re) = self.regex(a(2))? else { return Ok(empty) };
                let s = a(1);
                let rep = a(3);
                let mut out = Vec::with_capacity(s.len());
                let mut pos = 0;
                while pos <= s.len() {
                    let Some(caps) = re.captures_at(s, pos) else {
                        out.extend_from_slice(&s[pos..]);
                        break;
                    };
                    let Some((ms, me)) = caps[0] else { break };
                    out.extend_from_slice(&s[pos..ms]);
                    let r = self.replacement(rep, s, &caps)?;
                    out.extend_from_slice(&r);
                    pos = me;
                    if me == ms {
                        // An empty match: copy one character and go on.
                        if pos < s.len() {
                            out.push(s[pos]);
                        }
                        pos += 1;
                    }
                }
                text(out)
            }
            Bi::Format => {
                if self.bad_argc(name, argc, 1, usize::MAX)? {
                    return Ok(empty);
                }
                text(self.format(a(1), &argv[2..])?)
            }
            Bi::Incr | Bi::Decr => {
                if self.bad_argc(name, argc, 1, 1)? {
                    return Ok(empty);
                }
                match self.numeric(name, a(1))? {
                    Some(v) => {
                        let v = v as i32;
                        text((if b == Bi::Incr { v.wrapping_add(1) } else { v.wrapping_sub(1) }).to_string().into_bytes())
                    }
                    None => empty,
                }
            }
            Bi::Eval => self.eval(name, argc, argv)?,
            Bi::Syscmd => {
                if self.bad_argc(name, argc, 1, 1)? {
                    return Ok(empty);
                }
                self.flush_out();
                let cmd = String::from_utf8_lossy(a(1)).into_owned();
                self.sysval = self.ctx.host.system(&cmd);
                empty
            }
            Bi::Esyscmd => {
                if self.bad_argc(name, argc, 1, 1)? {
                    return Ok(empty);
                }
                self.flush_out();
                let cmd = String::from_utf8_lossy(a(1)).into_owned();
                match self.ctx.host.popen_read(&cmd) {
                    Ok(mut r) => {
                        let mut v = Vec::new();
                        let _ = r.read_to_end(&mut v);
                        self.sysval = r.wait();
                        text(v)
                    }
                    Err(e) => {
                        self.diag(&format!("cannot run command `{cmd}': {e}"))?;
                        self.sysval = 127;
                        empty
                    }
                }
            }
            Bi::Sysval => {
                self.bad_argc(name, argc, 0, 0)?;
                text(self.sysval.to_string().into_bytes())
            }
            Bi::Mkstemp | Bi::Maketemp => {
                if self.bad_argc(name, argc, 1, 1)? {
                    return Ok(empty);
                }
                let tmpl = String::from_utf8_lossy(a(1)).into_owned();
                match make_temp(self.ctx.cwd, &tmpl) {
                    Ok(n) => text(self.quote(n.as_bytes())),
                    Err(e) => {
                        let shown = format!("{tmpl}{}", "X".repeat(6 - trailing_x(&tmpl).min(6)));
                        self.diag(&format!("{}: cannot create tempfile `{shown}': {e}", String::from_utf8_lossy(name)))?;
                        empty
                    }
                }
            }
            Bi::Errprint => {
                if self.bad_argc(name, argc, 1, usize::MAX)? {
                    return Ok(empty);
                }
                self.flush_out();
                let parts: Vec<&[u8]> = argv[1..].iter().map(|x| x.text.as_slice()).collect();
                let _ = self.ctx.stderr.write_all(&parts.join(&b' '));
                let _ = self.ctx.stderr.flush();
                empty
            }
            Bi::File => {
                self.bad_argc(name, argc, 0, 0)?;
                let f = self.loc_file.clone();
                text(self.quote(f.as_bytes()))
            }
            Bi::Line => {
                self.bad_argc(name, argc, 0, 0)?;
                text(self.loc_line.to_string().into_bytes())
            }
            Bi::Program => {
                self.bad_argc(name, argc, 0, 0)?;
                text(self.quote(b"m4"))
            }
            Bi::M4exit => {
                self.bad_argc(name, argc, 0, 1)?;
                let mut code = 0i64;
                if argc >= 1 {
                    code = self.numeric(name, a(1))?.unwrap_or(1);
                }
                if !(0..=255).contains(&code) {
                    self.diag(&format!("exit status out of range: `{code}'"))?;
                    code = 1;
                }
                return Err(Stop::Exit(code as i32));
            }
            Bi::M4wrap => {
                if self.bad_argc(name, argc, 1, usize::MAX)? {
                    return Ok(empty);
                }
                let t = if self.gnu {
                    let parts: Vec<&[u8]> = argv[1..].iter().map(|x| x.text.as_slice()).collect();
                    parts.join(&b' ')
                } else {
                    a(1).to_vec()
                };
                let loc = (self.loc_file.clone(), self.loc_line);
                self.wrap.push((t, loc.0, loc.1));
                empty
            }
            Bi::Traceon | Bi::Traceoff => {
                let on = b == Bi::Traceon;
                if argc == 0 {
                    // All macros defined now (GNU marks the symbols).
                    for sym in self.syms.values_mut() {
                        sym.traced = on && !sym.defs.is_empty();
                    }
                    self.syms.retain(|_, s| !s.defs.is_empty() || s.traced);
                } else {
                    for x in &argv[1..] {
                        self.set_trace(&x.text, on);
                    }
                }
                empty
            }
            Bi::Debugmode => {
                self.bad_argc(name, argc, 0, 1)?;
                // A change drops the trace line pending for this very call
                // (as GNU's does).
                if argc == 0 {
                    self.tbuf.clear();
                    self.debug = 0;
                } else {
                    let s = String::from_utf8_lossy(a(1)).into_owned();
                    let (op, flags) = match s.chars().next() {
                        Some(c @ ('+' | '-')) => (Some(c), &s[1..]),
                        _ => (None, &s[..]),
                    };
                    match parse_debug(flags) {
                        None => self.diag(&format!("Debugmode: bad debug flags: `{s}'"))?,
                        Some(f) => {
                            self.tbuf.clear();
                            match op {
                                Some('+') => self.debug |= f,
                                Some(_) => self.debug &= !f,
                                None => self.debug = f,
                            }
                        }
                    }
                }
                empty
            }
            Bi::Debugfile => {
                self.bad_argc(name, argc, 0, 1)?;
                let f = if argc == 0 { None } else { Some(String::from_utf8_lossy(a(1)).into_owned()) };
                if let Err(e) = self.set_debugfile(f.as_deref()) {
                    self.diag(&e)?;
                }
                empty
            }
            Bi::Dumpdef => {
                let mut names: Vec<Vec<u8>> = if argc == 0 { self.syms.iter().filter(|(_, s)| !s.defs.is_empty()).map(|(k, _)| k.clone()).collect() } else { argv[1..].iter().map(|x| x.text.clone()).collect() };
                names.sort();
                names.dedup();
                let mut lines = Vec::new();
                for n in names {
                    match self.lookup(&n) {
                        Some(Def::Text(t)) => {
                            lines.extend_from_slice(&n);
                            lines.extend_from_slice(b":\t");
                            if self.debug & DEBUG_Q != 0 {
                                lines.extend_from_slice(&self.quote(&t));
                            } else {
                                lines.extend_from_slice(&t);
                            }
                            lines.push(b'\n');
                        }
                        Some(Def::Func(f)) => {
                            lines.extend_from_slice(&n);
                            lines.extend_from_slice(format!(":\t<{}>\n", f.name()).as_bytes());
                        }
                        None => self.diag(&format!("undefined macro `{}'", String::from_utf8_lossy(&n)))?,
                    }
                }
                self.debug_write(&lines);
                empty
            }
        })
    }

    fn insert_diversion(&mut self, n: i64) {
        if n == self.div || n <= 0 {
            return;
        }
        if let Some(d) = self.divs.remove(&n) {
            self.emit(&d);
        }
    }

    /// `\N` and `\&` in a regexp replacement.
    fn replacement(&mut self, rep: &[u8], s: &[u8], caps: &[Option<(usize, usize)>]) -> Res<Vec<u8>> {
        let mut out = Vec::with_capacity(rep.len());
        let mut i = 0;
        while i < rep.len() {
            let c = rep[i];
            if c != b'\\' {
                out.push(c);
                i += 1;
                continue;
            }
            let Some(&n) = rep.get(i + 1) else {
                self.warn("trailing \\ ignored in replacement")?;
                break;
            };
            i += 2;
            match n {
                b'0' | b'&' => {
                    if n == b'0' && !self.warned_backslash0 {
                        self.warned_backslash0 = true;
                        self.warn("\\0 will disappear, use \\& instead in replacements")?;
                    }
                    if let Some(Some((a, e))) = caps.first() {
                        out.extend_from_slice(&s[*a..*e]);
                    }
                }
                b'1'..=b'9' => {
                    let k = (n - b'0') as usize;
                    if k >= caps.len() {
                        self.warn(&format!("sub-expression {k} not present"))?;
                    } else if let Some((a, e)) = caps[k] {
                        out.extend_from_slice(&s[a..e]);
                    }
                }
                _ => out.push(n),
            }
        }
        Ok(out)
    }

    fn regex(&mut self, pat: &[u8]) -> Res<Option<Rc<qregex::Regex>>> {
        if let Some(r) = self.regex_cache.get(pat) {
            return Ok(r.clone());
        }
        let compiled = emacs_to_bre(pat).and_then(|bre| {
            let cfg = qregex::Config { syntax: qregex::Syntax::Basic, anchor_nl: true, ..Default::default() };
            qregex::Regex::with_config(&[bre], &cfg).map_err(|e| e.msg)
        });
        let r = match compiled {
            Ok(r) => Some(Rc::new(r)),
            Err(msg) => {
                self.diag(&format!("bad regular expression: `{}': {msg}", String::from_utf8_lossy(pat)))?;
                None
            }
        };
        self.regex_cache.insert(pat.to_vec(), r.clone());
        Ok(r)
    }

    /// The file as named, then in the -I directories, then in M4PATH.
    fn find_file(&self, name: &str) -> Result<(String, Vec<u8>), String> {
        let first_err = match std::fs::read(qcore::resolve(self.ctx.cwd, name)) {
            Ok(d) => return Ok((name.to_string(), d)),
            Err(e) => qcore::strerror(&e),
        };
        if qcore::is_absolute(name) || name.is_empty() {
            return Err(first_err);
        }
        let mut dirs = self.include_dirs.clone();
        if let Some(p) = self.ctx.var("M4PATH") {
            let sep = if p.contains(';') { ';' } else { ':' };
            dirs.extend(p.split(sep).filter(|d| !d.is_empty()).map(|d| d.to_string()));
        }
        for d in dirs {
            let shown = format!("{}/{name}", d.trim_end_matches(['/', '\\']));
            if let Ok(data) = std::fs::read(qcore::resolve(self.ctx.cwd, &shown)) {
                return Ok((shown, data));
            }
        }
        Err(first_err)
    }

    // -------------------------------------------------------- eval

    fn eval(&mut self, name: &[u8], argc: usize, argv: &[Arg]) -> Res<Expansion> {
        let empty = Expansion::Text(Vec::new());
        if self.bad_argc(name, argc, 1, 3)? {
            return Ok(empty);
        }
        let a = |k: usize| -> &[u8] { argv.get(k).map(|x| x.text.as_slice()).unwrap_or(b"") };
        let mut radix = 10i64;
        if !a(2).is_empty() {
            match self.numeric(name, a(2))? {
                Some(r) => radix = r as i32 as i64,
                None => return Ok(empty),
            }
        }
        if !(1..=36).contains(&radix) {
            self.diag(&format!("radix {radix} in builtin `{}' out of range", String::from_utf8_lossy(name)))?;
            return Ok(empty);
        }
        let mut width = 1i64;
        if argc >= 3 {
            match self.numeric(name, a(3))? {
                Some(w) => width = w as i32 as i64,
                None => return Ok(empty),
            }
        }
        if width < 0 {
            self.diag(&format!("negative width to builtin `{}'", String::from_utf8_lossy(name)))?;
            return Ok(empty);
        }
        let expr = a(1);
        let mut value = 0i32;
        if expr.is_empty() {
            self.diag(&format!("empty string treated as 0 in builtin `{}'", String::from_utf8_lossy(name)))?;
        } else {
            let mut p = EvalP { s: expr, i: 0, last: 0, assigns: 0 };
            let r = p.evaluate();
            for _ in 0..p.assigns {
                self.warn("recommend ==, not =, for equality operator")?;
            }
            let t = String::from_utf8_lossy(expr).into_owned();
            match r {
                Ok(v) => value = v,
                Err(e) => {
                    let msg = match e {
                        EvalErr::Syntax => format!("bad expression in eval: {t}"),
                        EvalErr::Unknown => format!("bad expression in eval (bad input): {t}"),
                        EvalErr::Excess => format!("bad expression in eval (excess input): {t}"),
                        EvalErr::MissingRight => format!("bad expression in eval (missing right parenthesis): {t}"),
                        EvalErr::InvalidOp => format!("invalid operator in eval: {t}"),
                        EvalErr::DivZero => format!("divide by zero in eval: {t}"),
                        EvalErr::ModZero => format!("modulo by zero in eval: {t}"),
                        EvalErr::NegExp => format!("negative exponent in eval: {t}"),
                    };
                    self.diag(&msg)?;
                    if matches!(e, EvalErr::InvalidOp) {
                        self.retcode = 1;
                    }
                    return Ok(empty);
                }
            }
        }
        Ok(Expansion::Text(fmt_radix(value, radix as u32, width as usize).into_bytes()))
    }

    // -------------------------------------------------------- format

    /// GNU's arg_int / arg_double diagnostics for a format argument.
    fn fmt_num_check(&mut self, s: &[u8], used: usize, overflow: bool) -> Res<()> {
        if used != s.len() {
            self.diag(&format!("non-numeric argument {}", String::from_utf8_lossy(s)))?;
        } else if WS.contains(&s[0]) {
            self.diag("leading whitespace ignored")?;
        } else if overflow {
            self.diag("numeric overflow detected")?;
        }
        Ok(())
    }

    fn fmt_long(&mut self, s: Option<&[u8]>) -> Res<i64> {
        let Some(s) = s else { return Ok(0) };
        if s.is_empty() {
            self.diag("empty string treated as 0")?;
            return Ok(0);
        }
        let (v, used, overflow) = c_strtol(s);
        self.fmt_num_check(s, used, overflow || v != v as i32 as i64)?;
        Ok(v)
    }

    fn fmt_double(&mut self, s: Option<&[u8]>) -> Res<f64> {
        let Some(s) = s else { return Ok(0.0) };
        if s.is_empty() {
            self.diag("empty string treated as 0")?;
            return Ok(0.0);
        }
        let (v, used) = c_strtod(s);
        self.fmt_num_check(s, used, v.is_infinite() && used > 0 && !is_inf_literal(&s[..used]))?;
        Ok(v)
    }

    fn format(&mut self, fmt: &[u8], args: &[Arg]) -> Res<Vec<u8>> {
        let mut out = Vec::new();
        let mut ai = 0usize;
        let mut valid = true;
        let mut i = 0;
        let next = |ai: &mut usize| -> Option<&[u8]> {
            let v = args.get(*ai).map(|a| a.text.as_slice());
            *ai += 1;
            v
        };
        while i < fmt.len() {
            if fmt[i] != b'%' {
                let e = fmt[i..].iter().position(|&c| c == b'%').map(|p| i + p).unwrap_or(fmt.len());
                out.extend_from_slice(&fmt[i..e]);
                i = e;
                continue;
            }
            i += 1;
            if fmt.get(i) == Some(&b'%') {
                out.push(b'%');
                i += 1;
                continue;
            }
            let mut f = Spec::default();
            while let Some(&c) = fmt.get(i) {
                match c {
                    b'-' => f.left = true,
                    b'+' => f.plus = true,
                    b' ' => f.space = true,
                    b'#' => f.alt = true,
                    b'0' => f.zero = true,
                    b'\'' => {}
                    _ => break,
                }
                i += 1;
            }
            if fmt.get(i) == Some(&b'*') {
                let w = self.fmt_long(next(&mut ai))? as i32;
                if w < 0 {
                    f.left = true;
                }
                f.width = w.unsigned_abs() as usize;
                i += 1;
            } else {
                while let Some(&c @ b'0'..=b'9') = fmt.get(i) {
                    f.width = f.width.saturating_mul(10).saturating_add((c - b'0') as usize);
                    i += 1;
                }
            }
            if fmt.get(i) == Some(&b'.') {
                i += 1;
                if fmt.get(i) == Some(&b'*') {
                    let p = self.fmt_long(next(&mut ai))? as i32;
                    f.prec = if p >= 0 { Some(p as usize) } else { None };
                    i += 1;
                } else {
                    let mut p = 0usize;
                    while let Some(&c @ b'0'..=b'9') = fmt.get(i) {
                        p = p.saturating_mul(10).saturating_add((c - b'0') as usize);
                        i += 1;
                    }
                    f.prec = Some(p);
                }
            }
            if matches!(fmt.get(i), Some(b'h') | Some(b'l')) {
                i += 1;
            }
            let Some(&conv) = fmt.get(i) else {
                valid = false;
                break;
            };
            i += 1;
            match conv {
                b'c' => {
                    // GNU formats each piece as a C string: a NUL ends it.
                    let v = self.fmt_long(next(&mut ai))?;
                    let piece = f.pad_str(&[v as u8]);
                    let end = piece.iter().position(|&c| c == 0).unwrap_or(piece.len());
                    out.extend_from_slice(&piece[..end]);
                }
                b's' => {
                    let mut s = next(&mut ai).unwrap_or(b"").to_vec();
                    if let Some(p) = f.prec {
                        s.truncate(p);
                    }
                    out.extend_from_slice(&f.pad_str(&s));
                }
                b'd' | b'i' => {
                    let v = self.fmt_long(next(&mut ai))? as i32 as i64;
                    let sign = if v < 0 { "-" } else if f.plus { "+" } else if f.space { " " } else { "" };
                    let digits = f.int_digits(v.unsigned_abs().to_string());
                    out.extend_from_slice(&f.pad_num(sign, &digits));
                }
                b'o' | b'u' | b'x' | b'X' => {
                    let v = self.fmt_long(next(&mut ai))? as i32 as u32;
                    let mut digits = f.int_digits(match conv {
                        b'o' => format!("{v:o}"),
                        b'x' => format!("{v:x}"),
                        b'X' => format!("{v:X}"),
                        _ => v.to_string(),
                    });
                    let mut prefix = "";
                    if f.alt {
                        match conv {
                            b'o' if !digits.starts_with('0') => digits.insert(0, '0'),
                            b'x' if v != 0 => prefix = "0x",
                            b'X' if v != 0 => prefix = "0X",
                            _ => {}
                        }
                    }
                    out.extend_from_slice(&f.pad_num(prefix, &digits));
                }
                b'a' | b'A' | b'e' | b'E' | b'f' | b'F' | b'g' | b'G' => {
                    let v = self.fmt_double(next(&mut ai))?;
                    let sign = if v.is_sign_negative() && !v.is_nan() { "-" } else if f.plus { "+" } else if f.space { " " } else { "" };
                    let body = c_float(v.abs(), conv, f.prec, f.alt);
                    if v.is_finite() {
                        out.extend_from_slice(&f.pad_num(sign, &body));
                    } else {
                        let g = Spec { zero: false, ..f };
                        out.extend_from_slice(&g.pad_num(sign, &body));
                    }
                }
                _ => valid = false,
            }
        }
        if !valid {
            self.warn(&format!("unrecognized specifier in `{}'", String::from_utf8_lossy(fmt)))?;
        }
        Ok(out)
    }

    // -------------------------------------------------------- driving

    /// End of input: the m4wrap texts (all at once, last registered read
    /// first; a word can run from one into the next), until none is left.
    fn run_wrapped(&mut self) -> Res<()> {
        while !self.wrap.is_empty() {
            for (w, f, l) in std::mem::take(&mut self.wrap) {
                self.push_text(w, (f, l));
            }
            self.run_input()?;
        }
        Ok(())
    }

    fn undivert_all(&mut self) {
        self.div = 0;
        let keys: Vec<i64> = self.divs.keys().copied().filter(|&k| k > 0).collect();
        for k in keys {
            if let Some(d) = self.divs.remove(&k) {
                self.emit(&d);
            }
        }
    }

    fn process_file(&mut self, f: &str) -> Res<()> {
        let data = if f == "-" {
            let mut v = Vec::new();
            let _ = self.ctx.stdin.read_to_end(&mut v);
            Some(("stdin".to_string(), v))
        } else {
            // Searched in the include path, like include().
            match self.find_file(f) {
                Ok(found) => Some(found),
                Err(e) => {
                    self.flush_out();
                    let _ = writeln!(self.ctx.stderr, "m4: cannot open `{f}': {e}");
                    self.retcode = 1;
                    None
                }
            }
        };
        if let Some((name, data)) = data {
            self.push_file(&name, data);
            self.run_input()?;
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
            for d in &self.syms[n].defs {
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
        let mut last = 0;
        for (k, d) in &self.divs {
            if *k > 0 && !d.is_empty() {
                f.extend_from_slice(format!("D{},{}\n", k, d.len()).as_bytes());
                f.extend_from_slice(d);
                f.push(b'\n');
                last = *k;
            }
        }
        if self.div != last {
            f.extend_from_slice(format!("D{},0\n\n", self.div).as_bytes());
        }
        f.extend_from_slice(b"# End of frozen state file\n");
        std::fs::write(qcore::resolve(self.ctx.cwd, path), f)
    }

    /// Load a frozen file. Err((message, exit status)).
    fn reload(&mut self, path: &str) -> Result<(), (String, i32)> {
        let data = std::fs::read(qcore::resolve(self.ctx.cwd, path)).map_err(|e| (format!("m4: cannot open {path}: {}", qcore::strerror(&e)), 1))?;
        let mut i = 0usize;
        let mut line = 1usize;
        let bad = |line: usize, extra: &str| (format!("m4:{path}:{line}: ill-formed frozen file{extra}"), 1);
        let mut seen_version = false;
        loop {
            // Skip comment lines.
            while data.get(i) == Some(&b'#') {
                while i < data.len() && data[i] != b'\n' {
                    i += 1;
                }
                i += 1;
                line += 1;
            }
            let Some(&kind) = data.get(i) else { break };
            i += 1;
            let expecting = |line: usize, c: char| (format!("m4:{path}:{line}: expecting character `{c}' in frozen file"), 1);
            if !seen_version && kind != b'V' {
                return Err(expecting(line, 'V'));
            }
            let num = |i: &mut usize| -> Option<i64> {
                let s = *i;
                if data.get(*i) == Some(&b'-') {
                    *i += 1;
                }
                while data.get(*i).is_some_and(|c| c.is_ascii_digit()) {
                    *i += 1;
                }
                std::str::from_utf8(&data[s..*i]).ok()?.parse().ok()
            };
            match kind {
                b'V' => {
                    let v = num(&mut i).ok_or_else(|| bad(line, ""))?;
                    if v > 1 {
                        return Err((format!("m4:{path}:{line}: frozen file version {v} greater than max supported of 1"), 63));
                    }
                    if v < 1 {
                        return Err(bad(line, ", version directive expected"));
                    }
                    seen_version = true;
                    if data.get(i) != Some(&b'\n') {
                        return Err(bad(line, ""));
                    }
                    i += 1;
                    line += 1;
                }
                b'Q' | b'C' | b'F' | b'T' | b'D' => {
                    let n1 = num(&mut i).ok_or_else(|| bad(line, ""))?;
                    if data.get(i) != Some(&b',') {
                        return Err(expecting(line, ','));
                    }
                    i += 1;
                    let n2 = num(&mut i).ok_or_else(|| bad(line, ""))? as usize;
                    if data.get(i) != Some(&b'\n') {
                        return Err(expecting(line, '\n'));
                    }
                    i += 1;
                    line += 1;
                    let l1 = if kind == b'D' { 0 } else { n1.max(0) as usize };
                    if i + l1 + n2 > data.len() {
                        return Err(bad(line, ""));
                    }
                    let s1 = data[i..i + l1].to_vec();
                    let s2 = data[i + l1..i + l1 + n2].to_vec();
                    line += s1.iter().chain(s2.iter()).filter(|&&c| c == b'\n').count();
                    i += l1 + n2;
                    if data.get(i) != Some(&b'\n') {
                        return Err(bad(line, ""));
                    }
                    i += 1;
                    line += 1;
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
                            Some(f) => self.syms.entry(s1).or_default().defs.push(Def::Func(f)),
                            None => return Err((format!("m4:{path}:{line}: undefined builtin `{}'", String::from_utf8_lossy(&s2)), 1)),
                        },
                        b'T' => self.syms.entry(s1).or_default().defs.push(Def::from_vec(s2)),
                        _ => {
                            if n2 > 0 {
                                self.divs.entry(n1).or_default().extend_from_slice(&s2);
                            }
                            self.div = n1;
                        }
                    }
                }
                _ => return Err(bad(line, "")),
            }
        }
        Ok(())
    }
}

fn count_nl(b: &[u8]) -> usize {
    b.iter().filter(|&&c| c == b'\n').count()
}

fn strip_funcs(args: &mut [Arg]) {
    for a in args {
        if a.func.take().is_some() {
            a.text.clear();
        }
    }
}

// ------------------------------------------------------------ helpers

/// C strtol, base 10: (value, bytes used, overflow). No digits: used = 0.
fn c_strtol(s: &[u8]) -> (i64, usize, bool) {
    let mut i = 0;
    while i < s.len() && WS.contains(&s[i]) {
        i += 1;
    }
    let neg = match s.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let start = i;
    let mut v: i128 = 0;
    let mut overflow = false;
    while let Some(&c @ b'0'..=b'9') = s.get(i) {
        v = v * 10 + (c - b'0') as i128;
        if v > i64::MAX as i128 + 1 {
            overflow = true;
            v = i64::MAX as i128 + 1;
        }
        i += 1;
    }
    if i == start {
        return (0, 0, false);
    }
    let v = if neg { -v } else { v };
    if v > i64::MAX as i128 {
        return (i64::MAX, i, true);
    }
    (v as i64, i, overflow)
}

fn is_inf_literal(s: &[u8]) -> bool {
    let t = String::from_utf8_lossy(s).trim().trim_start_matches(['+', '-']).to_ascii_lowercase();
    t == "inf" || t == "infinity"
}

/// C strtod: (value, bytes used); decimal, hex floats, inf and nan.
fn c_strtod(s: &[u8]) -> (f64, usize) {
    let mut i = 0;
    while i < s.len() && WS.contains(&s[i]) {
        i += 1;
    }
    let mut neg = false;
    if let Some(&c @ (b'+' | b'-')) = s.get(i) {
        neg = c == b'-';
        i += 1;
    }
    let sign = if neg { -1.0 } else { 1.0 };
    let rest = &s[i..];
    let lower: Vec<u8> = rest.iter().take(8).map(|c| c.to_ascii_lowercase()).collect();
    if lower.starts_with(b"infinity") {
        return (sign * f64::INFINITY, i + 8);
    }
    if lower.starts_with(b"inf") {
        return (sign * f64::INFINITY, i + 3);
    }
    if lower.starts_with(b"nan") {
        return (f64::NAN, i + 3);
    }
    let hexdigit = |k: usize| rest.get(k).is_some_and(|c| c.is_ascii_hexdigit());
    if lower.starts_with(b"0x") && (hexdigit(2) || (rest.get(2) == Some(&b'.') && hexdigit(3))) {
        let mut j = i + 2;
        let mut mant: f64 = 0.0;
        let mut exp: i64 = 0;
        let mut seen_dot = false;
        while let Some(&c) = s.get(j) {
            if c == b'.' && !seen_dot {
                seen_dot = true;
            } else if let Some(d) = (c as char).to_digit(16) {
                mant = mant * 16.0 + d as f64;
                if seen_dot {
                    exp -= 4;
                }
            } else {
                break;
            }
            j += 1;
        }
        if matches!(s.get(j), Some(b'p') | Some(b'P')) {
            let mut k = j + 1;
            let eneg = match s.get(k) {
                Some(b'-') => {
                    k += 1;
                    true
                }
                Some(b'+') => {
                    k += 1;
                    false
                }
                _ => false,
            };
            let es = k;
            let mut e: i64 = 0;
            while let Some(&c @ b'0'..=b'9') = s.get(k) {
                e = (e * 10 + (c - b'0') as i64).min(100_000);
                k += 1;
            }
            if k > es {
                exp += if eneg { -e } else { e };
                j = k;
            }
        }
        return (sign * mant * 2f64.powi(exp.clamp(-5000, 5000) as i32), j);
    }
    // Decimal: digits [. digits] [e [sign] digits]
    let mut j = i;
    let mut num = String::new();
    while let Some(&c @ b'0'..=b'9') = s.get(j) {
        num.push(c as char);
        j += 1;
    }
    let int_digits = num.len();
    let mut frac_digits = 0;
    if s.get(j) == Some(&b'.') {
        let mut k = j + 1;
        let mut frac = String::new();
        while let Some(&c @ b'0'..=b'9') = s.get(k) {
            frac.push(c as char);
            k += 1;
        }
        frac_digits = frac.len();
        if int_digits + frac_digits > 0 {
            num.push('.');
            num.push_str(&frac);
            j = k;
        }
    }
    if int_digits + frac_digits == 0 {
        return (0.0, 0);
    }
    if matches!(s.get(j), Some(b'e') | Some(b'E')) {
        let mut k = j + 1;
        let mut e = String::from("e");
        if let Some(&c @ (b'+' | b'-')) = s.get(k) {
            e.push(c as char);
            k += 1;
        }
        if s.get(k).is_some_and(|c| c.is_ascii_digit()) {
            while let Some(&c @ b'0'..=b'9') = s.get(k) {
                e.push(c as char);
                k += 1;
            }
            num.push_str(&e);
            j = k;
        }
    }
    let num = if num.starts_with('.') { format!("0{num}") } else { num };
    (sign * num.parse::<f64>().unwrap_or(0.0), j)
}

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

/// Characters >= RAW stand for a byte that is not part of valid UTF-8.
const RAW: u32 = 0x110000;

fn decode_char(p: &[u8], i: usize) -> (u32, usize) {
    let b = p[i];
    let n = match b {
        0..=0x7F => 1,
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => 0,
    };
    if n > 0 && i + n <= p.len() {
        if let Ok(s) = std::str::from_utf8(&p[i..i + n]) {
            if let Some(c) = s.chars().next() {
                return (c as u32, n);
            }
        }
    }
    (RAW + b as u32, 1)
}

fn encode_char(c: u32, o: &mut Vec<u8>) {
    if c >= RAW {
        o.push((c - RAW) as u8);
    } else if let Some(ch) = char::from_u32(c) {
        let mut buf = [0u8; 4];
        o.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
    }
}

/// An Emacs-syntax bracket expression (no character classes, backslash
/// literal) as an equivalent POSIX one. `i` is just past the `[`.
fn convert_bracket(p: &[u8], mut i: usize, o: &mut Vec<u8>) -> Result<usize, String> {
    const UNMATCHED: &str = "Unmatched [, [^, [:, [., or [=";
    let neg = p.get(i) == Some(&b'^');
    if neg {
        i += 1;
    }
    let mut set: Vec<(u32, u32)> = Vec::new();
    let mut first = true;
    loop {
        if i >= p.len() {
            return Err(UNMATCHED.into());
        }
        if p[i] == b']' && !first {
            i += 1;
            break;
        }
        first = false;
        let (c, n) = decode_char(p, i);
        i += n;
        if i + 1 < p.len() && p[i] == b'-' && p[i + 1] != b']' {
            let (c2, n2) = decode_char(p, i + 1);
            i += 1 + n2;
            if c <= c2 {
                set.push((c, c2));
            }
        } else {
            set.push((c, c));
        }
    }
    set.sort();
    let mut merged: Vec<(u32, u32)> = Vec::new();
    for (a, b) in set {
        match merged.last_mut() {
            Some(l) if a <= l.1.saturating_add(1) => l.1 = l.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    // Characters that are special somewhere in a POSIX bracket go to fixed
    // places: `]` first, `^` not first, `[` and `-` last.
    let specials = [b']' as u32, b'^' as u32, b'[' as u32, b'-' as u32];
    let mut has = [false; 4];
    let mut plain: Vec<(u32, u32)> = Vec::new();
    for (mut a, b) in merged {
        for (k, &sp) in specials.iter().enumerate() {
            if a <= sp && sp <= b {
                has[k] = true;
            }
        }
        let mut cuts: Vec<u32> = specials.iter().copied().filter(|&sp| a <= sp && sp <= b).collect();
        cuts.sort();
        for sp in cuts {
            if a < sp {
                plain.push((a, sp - 1));
            }
            a = sp + 1;
        }
        if a <= b {
            plain.push((a, b));
        }
    }
    if !neg && plain.is_empty() && has == [false, true, false, false] {
        o.extend_from_slice(b"\\^");
        return Ok(i);
    }
    if !neg && plain.is_empty() && has == [false; 4] {
        // An empty range: matches nothing.
        o.extend_from_slice(b"[^\x01-\xf4\x8f\xbf\xbf]");
        return Ok(i);
    }
    o.push(b'[');
    if neg {
        o.push(b'^');
    }
    if has[0] {
        o.push(b']');
    }
    for (a, b) in plain {
        encode_char(a, o);
        if b > a {
            if b > a + 1 {
                o.push(b'-');
            }
            encode_char(b, o);
        }
    }
    if has[1] {
        o.push(b'^');
    }
    if has[2] {
        o.push(b'[');
    }
    if has[3] {
        o.push(b'-');
    }
    o.push(b']');
    Ok(i)
}

/// GNU m4 regexps (Emacs syntax: `+ ?` are operators, `\+ \?` and `\{ \}`
/// literal, `.` doesn't match newline, no character classes) as qregex
/// basic syntax.
fn emacs_to_bre(p: &[u8]) -> Result<Vec<u8>, String> {
    let mut o = Vec::with_capacity(p.len() + 8);
    let mut i = 0;
    while i < p.len() {
        let c = p[i];
        match c {
            b'[' => {
                i = convert_bracket(p, i + 1, &mut o)?;
                continue;
            }
            b'\\' => {
                let Some(&n) = p.get(i + 1) else { return Err("Trailing backslash".into()) };
                match n {
                    b'+' | b'?' | b'{' | b'}' => o.push(n),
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
            b'.' => o.extend_from_slice(b"[^\n]"),
            _ => o.push(c),
        }
        i += 1;
    }
    Ok(o)
}

fn fmt_radix(v: i32, radix: u32, width: usize) -> String {
    let neg = v < 0;
    let mut n = (v as i64).unsigned_abs();
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let body = if radix == 1 {
        format!("{}{}", "0".repeat(width.saturating_sub(n as usize)), "1".repeat(n as usize))
    } else {
        let mut s = Vec::new();
        loop {
            s.push(digits[(n % radix as u64) as usize]);
            n /= radix as u64;
            if n == 0 {
                break;
            }
        }
        s.reverse();
        let s = String::from_utf8(s).unwrap();
        format!("{}{s}", "0".repeat(width.saturating_sub(s.len())))
    };
    if neg { format!("-{body}") } else { body }
}

fn trailing_x(t: &str) -> usize {
    t.len() - t.trim_end_matches('X').len()
}

/// mkstemp: the trailing X's (padded to six) become random characters;
/// the file is created.
fn make_temp(cwd: &std::path::Path, tmpl: &str) -> Result<String, String> {
    let have = trailing_x(tmpl);
    let base = &tmpl[..tmpl.len() - have];
    let xs = have.max(6);
    let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1) ^ ((std::process::id() as u64) << 32);
    let chars = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut last = String::from("File exists");
    for _ in 0..100 {
        let mut name = base.to_string();
        for _ in 0..xs {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            name.push(chars[(seed % chars.len() as u64) as usize] as char);
        }
        match std::fs::OpenOptions::new().write(true).create_new(true).open(qcore::resolve(cwd, &name)) {
            Ok(_) => return Ok(name),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                last = qcore::strerror(&e);
                break;
            }
        }
    }
    Err(last)
}

// ------------------------------------------------------------ format specs

#[derive(Default, Clone, Copy)]
struct Spec {
    left: bool,
    plus: bool,
    space: bool,
    alt: bool,
    zero: bool,
    width: usize,
    prec: Option<usize>,
}

impl Spec {
    fn int_digits(&self, d: String) -> String {
        match self.prec {
            Some(0) if d == "0" => String::new(),
            Some(p) if d.len() < p => format!("{}{d}", "0".repeat(p - d.len())),
            _ => d,
        }
    }

    /// Pad a number; `0` pads after the sign unless `-` is given or (for
    /// integers) a precision.
    fn pad_num(&self, sign: &str, digits: &str) -> Vec<u8> {
        let len = sign.len() + digits.len();
        if len >= self.width {
            return format!("{sign}{digits}").into_bytes();
        }
        let pad = self.width - len;
        let is_float = digits.contains(['.', 'e', 'E', 'p', 'P', 'n', 'N', 'i', 'I']);
        if self.left {
            format!("{sign}{digits}{}", " ".repeat(pad)).into_bytes()
        } else if self.zero && (self.prec.is_none() || is_float) {
            format!("{sign}{}{digits}", "0".repeat(pad)).into_bytes()
        } else {
            format!("{}{sign}{digits}", " ".repeat(pad)).into_bytes()
        }
    }

    fn pad_str(&self, s: &[u8]) -> Vec<u8> {
        if s.len() >= self.width {
            return s.to_vec();
        }
        let pad = vec![b' '; self.width - s.len()];
        if self.left { [s, &pad].concat() } else { [&pad[..], s].concat() }
    }
}

/// C's %e/%f/%g/%a of a non-negative number (the caller adds the sign).
fn c_float(v: f64, conv: u8, prec: Option<usize>, alt: bool) -> String {
    let upper = conv.is_ascii_uppercase();
    let case = |s: String| if upper { s.to_uppercase() } else { s };
    if v.is_nan() {
        return case("nan".into());
    }
    if v.is_infinite() {
        return case("inf".into());
    }
    match conv.to_ascii_lowercase() {
        b'f' => {
            let mut s = format!("{:.*}", prec.unwrap_or(6), v);
            if alt && !s.contains('.') {
                s.push('.');
            }
            s
        }
        b'e' => case(c_exp(v, prec.unwrap_or(6), alt)),
        b'g' => {
            let p = match prec {
                Some(0) => 1,
                Some(p) => p,
                None => 6,
            };
            let e = c_exp(v, p - 1, false);
            let x: i32 = e.split_once('e').and_then(|(_, x)| x.parse().ok()).unwrap_or(0);
            let mut s = if x < -4 || x >= p as i32 { c_exp(v, p - 1, alt) } else { format!("{:.*}", (p as i32 - 1 - x).max(0) as usize, v) };
            if !alt {
                let (m, ex) = match s.find('e') {
                    Some(k) => (s[..k].to_string(), s[k..].to_string()),
                    None => (s.clone(), String::new()),
                };
                let m = if m.contains('.') { m.trim_end_matches('0').trim_end_matches('.').to_string() } else { m };
                s = format!("{m}{ex}");
            } else if !s.contains('.') {
                match s.find('e') {
                    Some(k) => s.insert(k, '.'),
                    None => s.push('.'),
                }
            }
            case(s)
        }
        _ => case(hex_float(v, prec, alt)),
    }
}

fn c_exp(v: f64, p: usize, alt: bool) -> String {
    let s = format!("{:.*e}", p, v);
    let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
    let ev: i32 = e.parse().unwrap_or(0);
    let m = if alt && !m.contains('.') { format!("{m}.") } else { m.to_string() };
    format!("{m}e{}{:02}", if ev < 0 { '-' } else { '+' }, ev.abs())
}

fn hex_float(v: f64, prec: Option<usize>, alt: bool) -> String {
    let bits = v.to_bits();
    let raw_exp = ((bits >> 52) & 0x7ff) as i64;
    let mut mant = bits & ((1u64 << 52) - 1);
    let (mut lead, exp) = if v == 0.0 {
        (0u64, 0i64)
    } else if raw_exp == 0 {
        (0, -1022)
    } else {
        (1, raw_exp - 1023)
    };
    let digits = match prec {
        None => {
            let mut d = format!("{mant:013x}");
            while d.ends_with('0') {
                d.pop();
            }
            d
        }
        Some(p) if p < 13 => {
            let shift = (13 - p) * 4;
            let rem = mant & ((1u64 << shift) - 1);
            mant >>= shift;
            let half = 1u64 << (shift - 1);
            if rem > half || (rem == half && mant & 1 == 1) {
                mant += 1;
                if p == 0 || mant >> (p * 4) != 0 {
                    mant = 0;
                    lead += 1;
                }
            }
            if p == 0 { String::new() } else { format!("{mant:0w$x}", w = p) }
        }
        Some(p) => format!("{mant:013x}{}", "0".repeat(p - 13)),
    };
    let dot = if digits.is_empty() && !alt { "" } else { "." };
    format!("0x{lead}{dot}{digits}p{}{}", if exp < 0 { '-' } else { '+' }, exp.abs())
}

// ------------------------------------------------------------ eval

#[derive(Debug, Clone, Copy)]
enum EvalErr {
    Syntax,
    Unknown,
    Excess,
    MissingRight,
    InvalidOp,
    DivZero,
    ModZero,
    NegExp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ET {
    Num(i32),
    Plus,
    Minus,
    Exp,
    Times,
    Div,
    Mod,
    Assign,
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
    Shl,
    Shr,
    LNot,
    LAnd,
    LOr,
    Not,
    And,
    Or,
    Xor,
    LP,
    RP,
    BadOp,
    Error,
    End,
}

/// GNU m4 1.4.19's eval: the same lexer, grammar and error kinds
/// (including where they are reported), in 32-bit wrapping arithmetic.
struct EvalP<'a> {
    s: &'a [u8],
    i: usize,
    last: usize,
    assigns: usize,
}

type ER = Result<i32, EvalErr>;

impl EvalP<'_> {
    fn at(&self, k: usize) -> u8 {
        self.s.get(self.i + k).copied().unwrap_or(0)
    }

    fn lex(&mut self) -> ET {
        while self.i < self.s.len() && WS.contains(&self.s[self.i]) {
            self.i += 1;
        }
        self.last = self.i;
        if self.i >= self.s.len() {
            return ET::End;
        }
        let c = self.s[self.i];
        if c.is_ascii_digit() {
            return self.number();
        }
        self.i += 1;
        let n = self.at(0);
        let two = |p: &mut Self, t: ET| {
            p.i += 1;
            t
        };
        match c {
            b'+' if n == b'+' || n == b'=' => ET::BadOp,
            b'+' => ET::Plus,
            b'-' if n == b'-' || n == b'=' => ET::BadOp,
            b'-' => ET::Minus,
            b'*' if n == b'*' => two(self, ET::Exp),
            b'*' if n == b'=' => ET::BadOp,
            b'*' => ET::Times,
            b'/' if n == b'=' => ET::BadOp,
            b'/' => ET::Div,
            b'%' if n == b'=' => ET::BadOp,
            b'%' => ET::Mod,
            b'=' if n == b'=' => two(self, ET::Eq),
            b'=' => ET::Assign,
            b'!' if n == b'=' => two(self, ET::Ne),
            b'!' => ET::LNot,
            b'>' | b'<' => {
                let gt = c == b'>';
                if n == b'=' {
                    two(self, if gt { ET::Ge } else { ET::Le })
                } else if n == c {
                    self.i += 1;
                    if self.at(0) == b'=' {
                        ET::BadOp
                    } else if gt {
                        ET::Shr
                    } else {
                        ET::Shl
                    }
                } else if gt {
                    ET::Gt
                } else {
                    ET::Lt
                }
            }
            b'^' if n == b'=' => ET::BadOp,
            b'^' => ET::Xor,
            b'~' => ET::Not,
            b'&' if n == b'&' => two(self, ET::LAnd),
            b'&' if n == b'=' => ET::BadOp,
            b'&' => ET::And,
            b'|' if n == b'|' => two(self, ET::LOr),
            b'|' if n == b'=' => ET::BadOp,
            b'|' => ET::Or,
            b'(' => ET::LP,
            b')' => ET::RP,
            _ => ET::Error,
        }
    }

    fn number(&mut self) -> ET {
        let mut base: u32 = 10;
        if self.at(0) == b'0' {
            self.i += 1;
            match self.at(0) {
                b'x' | b'X' => {
                    base = 16;
                    self.i += 1;
                }
                b'b' | b'B' => {
                    base = 2;
                    self.i += 1;
                }
                b'r' | b'R' => {
                    self.i += 1;
                    base = 0;
                    while self.at(0).is_ascii_digit() && base <= 36 {
                        base = base * 10 + (self.at(0) - b'0') as u32;
                        self.i += 1;
                    }
                    if base == 0 || base > 36 || self.at(0) != b':' {
                        return ET::Error;
                    }
                    self.i += 1;
                }
                _ => base = 8,
            }
        }
        let mut v: i32 = 0;
        while self.i < self.s.len() {
            let c = self.s[self.i];
            let d = match c {
                b'0'..=b'9' => (c - b'0') as u32,
                b'a'..=b'z' => (c - b'a') as u32 + 10,
                b'A'..=b'Z' => (c - b'A') as u32 + 10,
                _ => break,
            };
            if base == 1 {
                if d == 1 {
                    v = v.wrapping_add(1);
                } else if !(d == 0 && v == 0) {
                    break;
                }
            } else if d >= base {
                break;
            } else {
                v = v.wrapping_mul(base as i32).wrapping_add(d as i32);
            }
            self.i += 1;
        }
        ET::Num(v)
    }

    fn evaluate(&mut self) -> ER {
        let et = self.lex();
        let v = self.lor(et)?;
        if self.i < self.s.len() {
            return Err(if self.lex() == ET::BadOp { EvalErr::InvalidOp } else { EvalErr::Excess });
        }
        Ok(v)
    }

    /// The operand after an operator (bad input if it can't be lexed).
    fn operand(&mut self) -> Result<ET, EvalErr> {
        let et = self.lex();
        if et == ET::Error { Err(EvalErr::Unknown) } else { Ok(et) }
    }

    /// End of a binary-operator loop: put the token back.
    fn finish(&mut self, et: ET, v: i32) -> ER {
        if et == ET::Error {
            return Err(EvalErr::Unknown);
        }
        self.i = self.last;
        Ok(v)
    }

    fn lor(&mut self, et: ET) -> ER {
        let mut v1 = self.land(et)?;
        loop {
            let op = self.lex();
            if op != ET::LOr {
                return self.finish(op, v1);
            }
            let et = self.operand()?;
            match self.land(et) {
                Ok(v2) => v1 = (v1 != 0 || v2 != 0) as i32,
                Err(EvalErr::DivZero | EvalErr::ModZero | EvalErr::NegExp) if v1 != 0 => v1 = 1,
                Err(e) => return Err(e),
            }
        }
    }

    fn land(&mut self, et: ET) -> ER {
        let mut v1 = self.bor(et)?;
        loop {
            let op = self.lex();
            if op != ET::LAnd {
                return self.finish(op, v1);
            }
            let et = self.operand()?;
            match self.bor(et) {
                Ok(v2) => v1 = (v1 != 0 && v2 != 0) as i32,
                Err(EvalErr::DivZero | EvalErr::ModZero | EvalErr::NegExp) if v1 == 0 => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn binary(&mut self, et: ET, ops: &[ET], next: fn(&mut Self, ET) -> ER, apply: fn(ET, i32, i32) -> ER) -> ER {
        let mut v1 = next(self, et)?;
        loop {
            let op = self.lex();
            if !ops.contains(&op) {
                return self.finish(op, v1);
            }
            if op == ET::Assign {
                self.assigns += 1;
            }
            let et = self.operand()?;
            let v2 = next(self, et)?;
            v1 = apply(op, v1, v2)?;
        }
    }

    fn bor(&mut self, et: ET) -> ER {
        self.binary(et, &[ET::Or], Self::bxor, |_, a, b| Ok(a | b))
    }

    fn bxor(&mut self, et: ET) -> ER {
        self.binary(et, &[ET::Xor], Self::band, |_, a, b| Ok(a ^ b))
    }

    fn band(&mut self, et: ET) -> ER {
        self.binary(et, &[ET::And], Self::equality, |_, a, b| Ok(a & b))
    }

    fn equality(&mut self, et: ET) -> ER {
        self.binary(et, &[ET::Eq, ET::Ne, ET::Assign], Self::cmp, |op, a, b| Ok(if op == ET::Ne { (a != b) as i32 } else { (a == b) as i32 }))
    }

    fn cmp(&mut self, et: ET) -> ER {
        self.binary(et, &[ET::Gt, ET::Ge, ET::Lt, ET::Le], Self::shift, |op, a, b| {
            Ok(match op {
                ET::Gt => a > b,
                ET::Ge => a >= b,
                ET::Lt => a < b,
                _ => a <= b,
            } as i32)
        })
    }

    fn shift(&mut self, et: ET) -> ER {
        self.binary(et, &[ET::Shl, ET::Shr], Self::add, |op, a, b| {
            let n = (b & 31) as u32;
            Ok(if op == ET::Shl { ((a as u32) << n) as i32 } else { a >> n })
        })
    }

    fn add(&mut self, et: ET) -> ER {
        self.binary(et, &[ET::Plus, ET::Minus], Self::mul, |op, a, b| Ok(if op == ET::Plus { a.wrapping_add(b) } else { a.wrapping_sub(b) }))
    }

    fn mul(&mut self, et: ET) -> ER {
        self.binary(et, &[ET::Times, ET::Div, ET::Mod], Self::exp, |op, a, b| match op {
            ET::Times => Ok(a.wrapping_mul(b)),
            ET::Div if b == 0 => Err(EvalErr::DivZero),
            ET::Div => Ok(a.wrapping_div(b)),
            _ if b == 0 => Err(EvalErr::ModZero),
            _ => Ok(a.wrapping_rem(b)),
        })
    }

    /// `**` is right-associative and binds looser than unary operators.
    fn exp(&mut self, et: ET) -> ER {
        let mut v1 = self.unary(et)?;
        loop {
            let op = self.lex();
            if op != ET::Exp {
                return self.finish(op, v1);
            }
            let et = self.operand()?;
            let v2 = self.exp(et)?;
            if v2 < 0 {
                return Err(EvalErr::NegExp);
            }
            if v1 == 0 && v2 == 0 {
                return Err(EvalErr::DivZero);
            }
            v1 = v1.wrapping_pow(v2 as u32);
        }
    }

    fn unary(&mut self, et: ET) -> ER {
        match et {
            ET::Plus | ET::Minus | ET::Not | ET::LNot => {
                let et2 = self.operand()?;
                let v = self.unary(et2)?;
                Ok(match et {
                    ET::Minus => v.wrapping_neg(),
                    ET::Not => !v,
                    ET::LNot => (v == 0) as i32,
                    _ => v,
                })
            }
            _ => self.simple(et),
        }
    }

    fn simple(&mut self, et: ET) -> ER {
        match et {
            ET::LP => {
                let et = self.operand()?;
                let v = self.lor(et)?;
                match self.lex() {
                    ET::Error => Err(EvalErr::Unknown),
                    ET::RP => Ok(v),
                    _ => Err(EvalErr::MissingRight),
                }
            }
            ET::Num(v) => Ok(v),
            ET::BadOp => Err(EvalErr::InvalidOp),
            _ => Err(EvalErr::Syntax),
        }
    }
}

// ------------------------------------------------------------ main

const HELP: &str = "Usage: m4 [OPTION]... [FILE]...
Process macros in FILEs.  If no FILE or if FILE is `-', standard input
is read.

Mandatory or optional arguments to long options are mandatory or optional
for short options too.

Operation modes:
      --help                   display this help and exit
      --version                output version information and exit
  -E, --fatal-warnings         once: warnings become errors, twice: stop
                                 execution at first error
  -i, --interactive            unbuffer output, ignore interrupts
  -P, --prefix-builtins        force a `m4_' prefix to all builtins
  -Q, --quiet, --silent        suppress some warnings for builtins
      --warn-macro-sequence[=REGEXP]
                               warn if macro definition matches REGEXP,
                                 default \\$\\({[^}]*}\\|[0-9][0-9]+\\)

Preprocessor features:
  -D, --define=NAME[=VALUE]    define NAME as having VALUE, or empty
  -I, --include=DIRECTORY      append DIRECTORY to include path
  -s, --synclines              generate `#line NUM \"FILE\"' lines
  -U, --undefine=NAME          undefine NAME

Limits control:
  -g, --gnu                    override -G to re-enable GNU extensions
  -G, --traditional            suppress all GNU extensions
  -H, --hashsize=PRIME         set symbol lookup hash table size [509]
  -L, --nesting-limit=NUMBER   change nesting limit, 0 for unlimited [1024]

Frozen state files:
  -F, --freeze-state=FILE      produce a frozen state on FILE at end
  -R, --reload-state=FILE      reload a frozen state from FILE at start

Debugging:
  -d, --debug[=FLAGS]          set debug level (no FLAGS implies `aeq')
      --debugfile[=FILE]       redirect debug and trace output to FILE
                                 (default stderr, discard if empty string)
  -l, --arglength=NUM          restrict macro tracing size
  -t, --trace=NAME             trace NAME when it is defined

FLAGS is any of:
  a   show actual arguments
  c   show before collect, after collect and after call
  e   show expansion
  f   say current input file name
  i   show changes in input files
  l   say current input line number
  p   show results of path searches
  q   quote values as necessary, with a or e flag
  t   trace for all macro calls, not only traceon'ed
  x   add a unique macro call id, useful with c flag
  V   shorthand for all of the above flags

If defined, the environment variable `M4PATH' is a colon-separated list
of directories included after any specified by `-I'.

Exit status is 0 for success, 1 for failure, 63 for frozen file version
mismatch, or whatever value was passed to the m4exit macro.
";

/// Command-line actions, run in order once the symbol table exists.
enum Action {
    Define(String),
    Undefine(String),
    Trace(String),
    File(String),
}

pub fn m4(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut actions: Vec<Action> = Vec::new();
    let mut include_dirs: Vec<String> = Vec::new();
    let (mut prefix, mut gnu, mut quiet, mut fatal, mut synclines) = (false, true, false, 0u8, false);
    let mut debug: Option<u32> = None;
    let mut debugfile: Option<Option<String>> = None;
    let mut freeze: Option<String> = None;
    let mut reload: Option<String> = None;
    let mut nesting = 1024usize;
    let mut arglength = usize::MAX;
    let usage = |ctx: &mut Ctx, m: String| {
        let _ = writeln!(ctx.stderr, "m4: {m}");
        let _ = writeln!(ctx.stderr, "Try 'm4 --help' for more information.");
        1
    };
    let mut i = 1;
    let mut only_files = false;
    while i < args.len() {
        let a = args[i].clone();
        i += 1;
        if only_files || a == "-" || !a.starts_with('-') {
            actions.push(Action::File(a));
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
            const LONG: &[&str] = &[
                "arglength", "debug", "debugfile", "define", "diversions", "error-output", "fatal-warnings", "freeze-state", "gnu", "hashsize", "help", "include", "interactive", "nesting-limit", "prefix-builtins", "quiet", "reload-state", "safer", "silent", "synclines", "trace", "traditional", "undefine", "version", "warn-macro-sequence", "word-regexp",
            ];
            // Unambiguous prefixes are accepted, as getopt_long does.
            let full = match LONG.iter().find(|l| **l == name) {
                Some(l) => l.to_string(),
                None => {
                    let m: Vec<&&str> = LONG.iter().filter(|l| l.starts_with(name.as_str())).collect();
                    match m.len() {
                        1 => m[0].to_string(),
                        0 => return usage(ctx, format!("unrecognized option '--{name}'")),
                        _ => return usage(ctx, format!("option '--{name}' is ambiguous")),
                    }
                }
            };
            let takes = matches!(full.as_str(), "define" | "undefine" | "include" | "trace" | "arglength" | "nesting-limit" | "freeze-state" | "reload-state" | "word-regexp" | "hashsize" | "diversions" | "error-output");
            let val = if takes && val.is_none() {
                if i < args.len() {
                    i += 1;
                    Some(args[i - 1].clone())
                } else {
                    return usage(ctx, format!("option '--{full}' requires an argument"));
                }
            } else {
                val
            };
            let v = val.clone().unwrap_or_default();
            match full.as_str() {
                "define" => actions.push(Action::Define(v)),
                "undefine" => actions.push(Action::Undefine(v)),
                "include" => include_dirs.push(v),
                "trace" => actions.push(Action::Trace(v)),
                "prefix-builtins" => prefix = true,
                "traditional" => gnu = false,
                "gnu" => gnu = true,
                "quiet" | "silent" => quiet = true,
                "fatal-warnings" => fatal = fatal.saturating_add(1),
                "synclines" => synclines = true,
                "interactive" | "warn-macro-sequence" | "safer" | "hashsize" | "diversions" => {}
                "debug" => match parse_debug(&v) {
                    Some(f) => debug = Some(f),
                    None => return usage(ctx, format!("bad debug flags: `{v}'")),
                },
                "debugfile" => debugfile = Some(val),
                "error-output" => debugfile = Some(Some(v)),
                "arglength" => arglength = v.parse().unwrap_or(usize::MAX),
                "nesting-limit" => nesting = v.parse().unwrap_or(1024),
                "freeze-state" => freeze = Some(v),
                "reload-state" => reload = Some(v),
                "word-regexp" => return usage(ctx, "--word-regexp (changeword) is not supported".into()),
                "help" => {
                    let _ = ctx.stdout.write_all(HELP.as_bytes());
                    return 0;
                }
                _ => {
                    let _ = writeln!(ctx.stdout, "m4 (GNU M4) 1.4.19 (qpsh)\nAn implementation of GNU M4 1.4.19 for qpsh.\nLicense EUPL-1.2.");
                    return 0;
                }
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
                'D' | 'U' | 'I' | 't' | 'F' | 'R' | 'o' | 'l' | 'L' | 'B' | 'S' | 'T' | 'H' => {
                    let v = match arg(ctx) {
                        Ok(v) => v,
                        Err(e) => return e,
                    };
                    match c {
                        'D' => actions.push(Action::Define(v)),
                        'U' => actions.push(Action::Undefine(v)),
                        'I' => include_dirs.push(v),
                        't' => actions.push(Action::Trace(v)),
                        'F' => freeze = Some(v),
                        'R' => reload = Some(v),
                        'o' => debugfile = Some(Some(v)),
                        'l' => arglength = v.parse().unwrap_or(usize::MAX),
                        'L' => nesting = v.parse().unwrap_or(1024),
                        _ => {}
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
                'E' => fatal = fatal.saturating_add(1),
                's' => synclines = true,
                'i' | 'e' => {}
                _ => return usage(ctx, format!("invalid option -- '{c}'")),
            }
        }
    }
    let mut m = M4::new(ctx);
    m.prefix = prefix;
    m.gnu = gnu;
    m.quiet = quiet;
    m.fatal_level = fatal;
    m.synclines = synclines;
    m.nesting_limit = if nesting == 0 { usize::MAX } else { nesting };
    m.arglength = arglength;
    m.include_dirs = include_dirs;
    m.debug = debug.unwrap_or(0);
    if let Some(f) = &debugfile {
        if let Err(e) = m.set_debugfile(f.as_deref()) {
            let _ = writeln!(m.ctx.stderr, "m4: {e}");
            return 1;
        }
    }
    match &reload {
        Some(r) => {
            if let Err((e, code)) = m.reload(r) {
                let _ = writeln!(m.ctx.stderr, "{e}");
                return code;
            }
        }
        None => m.define_builtins(),
    }
    m.update_spec();
    let r = (|| -> Res<()> {
        let mut read_any = false;
        for act in std::mem::take(&mut actions) {
            match act {
                Action::Define(s) => {
                    let (n, v) = s.split_once('=').unwrap_or((&s, ""));
                    m.define(n.as_bytes(), Def::text(v.as_bytes()), false);
                }
                Action::Undefine(s) => m.undefine(s.as_bytes()),
                Action::Trace(s) => m.set_trace(s.as_bytes(), true),
                Action::File(f) => {
                    read_any = true;
                    m.process_file(&f)?;
                }
            }
        }
        if !read_any {
            m.process_file("-")?;
        }
        // Wrapped text runs at the end, also when freezing (its output goes
        // into the diversions that are frozen).
        m.run_wrapped()?;
        if freeze.is_none() {
            m.undivert_all();
        }
        Ok(())
    })();
    let code = match r {
        Ok(()) => m.retcode,
        Err(Stop::Exit(c)) => {
            m.divs.clear();
            if c == 0 { m.retcode } else { c }
        }
    };
    if let Some(f) = &freeze {
        if let Err(e) = m.freeze(f) {
            m.flush_out();
            let _ = writeln!(m.ctx.stderr, "m4: cannot open `{f}': {}", qcore::strerror(&e));
            return 1;
        }
    }
    m.flush_out();
    code
}
