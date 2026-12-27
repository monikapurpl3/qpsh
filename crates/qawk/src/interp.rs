//! Tree-walking interpreter: expressions, statements, records, I/O.

use crate::array::Array;
use crate::ast::*;
use crate::io::{FsMode, OutStream, Reader, Record, RsMode, Sink, Src};
use crate::regex::Re;
use crate::util::{FxMap, StackGuard};
use crate::value::{Str, Value, num_to_bytes, push_i64, str_to_num};
use qcore::Ctx;
use std::cell::RefCell;
use std::rc::Rc;

pub enum Stop {
    Next,
    NextFile,
    Exit,
    Error,
    Pipe,
    Interrupt,
}

pub type R<T> = Result<T, Stop>;

#[derive(PartialEq, Eq)]
pub enum Flow {
    Normal,
    Break,
    Continue,
    Return,
}

pub enum MainCur {
    None,
    Stdin,
    File(Reader),
}

pub enum InRef {
    Stdin,
    Idx(usize),
}

pub enum Place {
    G(u32),
    L(u32),
    Nf,
    Field(usize),
    Elem(VarRef, Vec<u8>),
}

pub type ArrRc = Rc<RefCell<Array>>;

const OUT_BUF: usize = 64 * 1024;

pub struct Interp<'p, 'c, 'a> {
    pub prog: &'p Program,
    pub ctx: &'c mut Ctx<'a>,
    pub g: Vec<Value>,
    pub ga: Vec<ArrRc>,
    pub ls: Vec<Value>,
    pub la: Vec<Option<ArrRc>>,
    pub fp: usize,
    pub rec: Record,
    pub fs: FsMode,
    pub rs: RsMode,
    pub para: bool,
    pub ofs: Vec<u8>,
    pub ors: Vec<u8>,
    pub subsep: Vec<u8>,
    pub convfmt: Vec<u8>,
    pub ofmt: Vec<u8>,
    pub icase: bool,
    pub out: Vec<u8>,
    out_max: usize,
    pub streams: Vec<OutStream>,
    pub inputs: Vec<(Vec<u8>, Reader)>,
    pub stdin_rd: Reader,
    /// `-v BINMODE=3` or so, which the program needn't mention.
    binmode: bool,
    pub main_cur: MainCur,
    pub argi: usize,
    pub used_file: bool,
    pub re_cache: FxMap<Vec<u8>, Rc<Re>>,
    pub re_cache_ic: FxMap<Vec<u8>, Rc<Re>>,
    pub icase_static: Vec<Option<Rc<Re>>>,
    pub range_on: Vec<bool>,
    pub rng: u64,
    pub seed: f64,
    pub ret: Value,
    pub exit_code: i32,
    pub status: i32,
    pub err: String,
    pub line: u32,
    pub guard: StackGuard,
    pub pbuf: Vec<u8>,
    pub kbuf: Vec<u8>,
    pub cbuf: Vec<u8>,
    pub gbuf: Vec<u8>,
    pub rt: Vec<u8>,
    pub dummy: RefCell<Array>,
    pub name_slots: Option<std::collections::HashMap<String, u32>>,
    pub empty: Str,
}

#[inline]
fn num(b: bool) -> f64 {
    if b { 1.0 } else { 0.0 }
}

pub fn arith(op: Op, x: f64, y: f64) -> Result<f64, &'static str> {
    Ok(match op {
        Op::Add => x + y,
        Op::Sub => x - y,
        Op::Mul => x * y,
        Op::Div => {
            if y == 0.0 {
                return Err("division by zero attempted");
            }
            x / y
        }
        Op::Mod => {
            if y == 0.0 {
                return Err("division by zero attempted in `%'");
            }
            let r = x % y;
            // What is not a number is negative, as from the processor (gawk
            // shows the sign); for the operands' own NaN it stays.
            if r.is_nan() && !x.is_nan() && !y.is_nan() { -f64::NAN } else { r }
        }
        Op::Pow => pow(x, y),
    })
}

fn pow(x: f64, y: f64) -> f64 {
    if y == y.trunc() && y.abs() <= 1024.0 {
        let mut n = y.abs() as u32;
        let mut b = x;
        let mut r = 1.0;
        while n > 0 {
            if n & 1 == 1 {
                r *= b;
            }
            b *= b;
            n >>= 1;
        }
        if y < 0.0 { 1.0 / r } else { r }
    } else {
        x.powf(y)
    }
}

fn cmp_num(op: CmpOp, x: f64, y: f64) -> bool {
    match op {
        CmpOp::Lt => x < y,
        CmpOp::Le => x <= y,
        CmpOp::Gt => x > y,
        CmpOp::Ge => x >= y,
        CmpOp::Eq => x == y,
        CmpOp::Ne => x != y,
    }
}

fn cmp_str(op: CmpOp, a: &[u8], b: &[u8]) -> bool {
    match op {
        CmpOp::Lt => a < b,
        CmpOp::Le => a <= b,
        CmpOp::Gt => a > b,
        CmpOp::Ge => a >= b,
        CmpOp::Eq => a == b,
        CmpOp::Ne => a != b,
    }
}

/// Statically numeric expressions (value is always a number).
fn is_num_expr(e: &Expr) -> bool {
    matches!(
        e,
        Expr::Num(_)
            | Expr::NF
            | Expr::Bin(..)
            | Expr::Neg(_)
            | Expr::UPlus(_)
            | Expr::IncDec(..)
            | Expr::AugAssign(..)
            | Expr::Not(_)
            | Expr::Cmp(..)
            | Expr::And(..)
            | Expr::Or(..)
            | Expr::In(..)
            | Expr::Match(..)
            | Expr::Regex(_)
    )
}

impl<'p, 'c, 'a> Interp<'p, 'c, 'a> {
    pub fn new(prog: &'p Program, ctx: &'c mut Ctx<'a>) -> Interp<'p, 'c, 'a> {
        let out_max = ctx.out_buffer(OUT_BUF);
        let n = prog.global_names.len();
        let dummy: ArrRc = Rc::new(RefCell::new(Array::new()));
        let ga = (0..n).map(|i| if prog.global_array[i] { Rc::new(RefCell::new(Array::new())) } else { dummy.clone() }).collect();
        let mut it = Interp {
            prog,
            ctx,
            g: vec![Value::Uninit; n],
            ga,
            ls: Vec::new(),
            la: Vec::new(),
            fp: 0,
            rec: Record::new(),
            fs: FsMode::Space,
            rs: RsMode::Byte(b'\n'),
            para: false,
            ofs: b" ".to_vec(),
            ors: b"\n".to_vec(),
            subsep: b"\x1c".to_vec(),
            convfmt: b"%.6g".to_vec(),
            ofmt: b"%.6g".to_vec(),
            icase: false,
            out: Vec::with_capacity(OUT_BUF + 4096),
            out_max,
            streams: Vec::new(),
            inputs: Vec::new(),
            stdin_rd: Reader::new(Src::Stdin, true),
            binmode: false,
            main_cur: MainCur::None,
            argi: 1,
            used_file: false,
            re_cache: FxMap::default(),
            re_cache_ic: FxMap::default(),
            icase_static: Vec::new(),
            range_on: vec![false; prog.nranges],
            rng: 0,
            seed: 0.0,
            ret: Value::Uninit,
            exit_code: 0,
            status: 0,
            err: String::new(),
            line: 0,
            guard: StackGuard::new(),
            pbuf: Vec::new(),
            kbuf: Vec::new(),
            cbuf: Vec::new(),
            gbuf: Vec::new(),
            rt: Vec::new(),
            dummy: RefCell::new(Array::new()),
            name_slots: None,
            empty: Rc::from(&b""[..]),
        };
        it.reseed(0.0);
        let s = |b: &[u8]| Value::str(b);
        it.g[FS as usize] = s(b" ");
        it.g[OFS as usize] = s(b" ");
        it.g[ORS as usize] = s(b"\n");
        it.g[RS as usize] = s(b"\n");
        it.g[SUBSEP as usize] = s(b"\x1c");
        it.g[CONVFMT as usize] = s(b"%.6g");
        it.g[OFMT as usize] = s(b"%.6g");
        it.g[NR as usize] = Value::Num(0.0);
        it.g[FNR as usize] = Value::Num(0.0);
        it.g[RSTART as usize] = Value::Num(0.0);
        it.g[RLENGTH as usize] = Value::Num(-1.0);
        it.g[IGNORECASE as usize] = Value::Num(0.0);
        it.g[FILENAME as usize] = Value::Str(Rc::from(&b""[..]));
        {
            let mut env = it.ga[ENVIRON as usize].borrow_mut();
            for (k, v) in it.ctx.env.iter() {
                env.set(k.as_bytes(), Value::strnum(v.as_bytes()));
            }
        }
        if prog.uses_procinfo {
            let mut p = it.ga[PROCINFO as usize].borrow_mut();
            p.set(b"version", Value::str(crate::VERSION.as_bytes()));
            p.set(b"platform", Value::str(b"posix"));
            p.set(b"pid", Value::Num(std::process::id() as f64));
            p.set(b"FS", Value::str(b"FS"));
        }
        it
    }

    pub fn fatal<T>(&mut self, msg: impl Into<String>) -> R<T> {
        self.err = msg.into();
        Err(Stop::Error)
    }

    pub fn reseed(&mut self, seed: f64) {
        self.seed = seed;
        let mut z = seed.to_bits().wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        self.rng = if z == 0 { 0x1234_5678_9abc_def1 } else { z };
    }

    pub fn next_rand(&mut self) -> f64 {
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        (x.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 11) as f64 / (1u64 << 53) as f64
    }

    // ------------------------------------------------------------ output

    pub fn flush_out(&mut self) -> R<()> {
        self.write_out()?;
        self.stdout_result(|a| a.ctx.stdout.flush())
    }

    /// Hand over what was printed (a terminal shows it after a moment).
    fn write_out(&mut self) -> R<()> {
        if self.out.is_empty() {
            return Ok(());
        }
        let r = self.stdout_result(|a| a.ctx.stdout.write_all(&a.out));
        self.out.clear();
        r
    }

    fn stdout_result(&mut self, f: impl FnOnce(&mut Self) -> std::io::Result<()>) -> R<()> {
        match f(self) {
            Ok(()) => Ok(()),
            Err(e) if qcore::is_broken_pipe(&e) => Err(Stop::Pipe),
            Err(e) => self.fatal(format!("write error: {}", qcore::strerror(&e))),
        }
    }

    /// Flush stdout and every redirected output.
    pub fn flush_all(&mut self) -> R<()> {
        self.flush_out()?;
        for s in &mut self.streams {
            let _ = s.flush();
        }
        Ok(())
    }

    fn stream_index(&mut self, name: &[u8], kind: RedirKind) -> R<usize> {
        if let Some(i) = self.streams.iter().position(|s| s.name == name) {
            return Ok(i);
        }
        let n = String::from_utf8_lossy(name).into_owned();
        let sink = match kind {
            RedirKind::Pipe => {
                self.flush_all()?;
                match self.ctx.host.popen_write(&n) {
                    Ok(w) => Sink::Pipe(w),
                    Err(e) => return self.fatal(format!("can't open pipe `{n}' for output: {}", qcore::strerror(&e))),
                }
            }
            _ => match (n.as_str(), qcore::special_dev(&n)) {
                ("-", _) | (_, Some(qcore::Dev::Stdout)) | (_, Some(qcore::Dev::Fd(1))) => Sink::Stdout,
                (_, Some(qcore::Dev::Stderr)) | (_, Some(qcore::Dev::Fd(2))) => Sink::Stderr,
                (_, Some(qcore::Dev::Clipboard)) => match qcore::clipboard::Writer::new(kind == RedirKind::Append) {
                    Ok(w) => Sink::Clipboard(w),
                    Err(e) => return self.fatal(format!("can't redirect to `{n}' ({})", qcore::strerror(&e))),
                },
                _ => {
                    let path = self.ctx.path(&n);
                    let r = qcore::create_file(&path, kind == RedirKind::Append);
                    match r {
                        Ok(f) => Sink::File(f),
                        Err(e) => return self.fatal(format!("can't redirect to `{n}' ({})", qcore::strerror(&e))),
                    }
                }
            },
        };
        self.streams.push(OutStream { name: name.to_vec(), sink, buf: Vec::new() });
        Ok(self.streams.len() - 1)
    }

    /// Write `data` to stdout or a redirection target.
    pub fn write_to(&mut self, redir: &Option<(RedirKind, Expr)>, data: &[u8]) -> R<()> {
        match redir {
            None => {
                self.out.extend_from_slice(data);
                if self.out.len() >= self.out_max {
                    self.write_out()?;
                }
            }
            Some((kind, target)) => {
                let name = self.eval_bytes(target)?;
                let i = self.stream_index(&name, *kind)?;
                match self.streams[i].sink {
                    Sink::Stdout => {
                        self.out.extend_from_slice(data);
                        if self.out.len() >= self.out_max {
                            self.write_out()?;
                        }
                    }
                    Sink::Stderr => {
                        if self.ctx.stdout_tty {
                            self.flush_out()?;
                        }
                        let _ = self.ctx.stderr.write_all(data);
                        let _ = self.ctx.stderr.flush();
                    }
                    _ => {
                        let s = &mut self.streams[i];
                        s.buf.extend_from_slice(data);
                        if s.buf.len() >= OUT_BUF {
                            if let Err(e) = s.flush() {
                                if !qcore::is_broken_pipe(&e) {
                                    let n = String::from_utf8_lossy(&name).into_owned();
                                    return self.fatal(format!("write error on `{n}': {}", qcore::strerror(&e)));
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// close(name): returns status or -1.
    pub fn close_name(&mut self, name: &[u8]) -> R<i32> {
        let mut res = -1;
        if let Some(i) = self.streams.iter().position(|s| s.name == name) {
            let mut s = self.streams.remove(i);
            let _ = s.flush();
            res = match s.sink {
                Sink::Pipe(p) => {
                    self.flush_out()?;
                    p.wait()
                }
                Sink::Stdout => {
                    self.flush_out()?;
                    0
                }
                _ => 0,
            };
        }
        if let Some(i) = self.inputs.iter().position(|(n, _)| n == name) {
            let (_, mut r) = self.inputs.remove(i);
            res = r.close();
        }
        Ok(res)
    }

    pub fn close_all(&mut self) {
        let streams = std::mem::take(&mut self.streams);
        for mut s in streams {
            let _ = s.flush();
            if let Sink::Pipe(p) = s.sink {
                let _ = p.wait();
            }
        }
        for (_, mut r) in std::mem::take(&mut self.inputs) {
            r.close();
        }
        if let MainCur::File(mut r) = std::mem::replace(&mut self.main_cur, MainCur::None) {
            r.close();
        }
    }

    // ------------------------------------------------------------ record

    #[inline]
    pub fn ensure_text(&mut self) {
        if !self.rec.text_ok {
            self.rec.rebuild(&self.ofs, &self.convfmt);
        }
    }
    #[inline]
    pub fn ensure_split(&mut self) {
        if !self.rec.split {
            self.rec.ensure_split(&self.fs);
        }
    }
    #[inline]
    pub fn nf(&mut self) -> usize {
        self.ensure_split();
        self.rec.nf
    }

    pub fn field_index(&mut self, e: &Expr) -> R<usize> {
        let n = match e {
            Expr::Num(n) => *n,
            _ => self.eval_num(e)?,
        };
        if (0.0..1e7).contains(&n) {
            Ok(n as usize)
        } else if n < 0.0 {
            self.fatal(format!("attempt to access field {}", n as i64))
        } else {
            self.fatal("field index too large")
        }
    }

    pub fn get_field(&mut self, i: usize) -> Value {
        if i == 0 {
            self.ensure_text();
            return Value::strnum(&self.rec.text);
        }
        self.ensure_split();
        if i > self.rec.nf {
            // like gawk: a nonexistent field is the null string
            return Value::Str(self.empty.clone());
        }
        if self.rec.mat {
            self.rec.fields[i - 1].clone()
        } else {
            let (s, e) = self.rec.ranges[i - 1];
            Value::strnum(&self.rec.text[s..e])
        }
    }

    #[inline]
    pub fn field_num(&mut self, i: usize) -> f64 {
        if i == 0 {
            self.ensure_text();
            return str_to_num(&self.rec.text);
        }
        self.ensure_split();
        if i > self.rec.nf {
            0.0
        } else if self.rec.mat {
            self.rec.fields[i - 1].to_num()
        } else {
            let (s, e) = self.rec.ranges[i - 1];
            str_to_num(&self.rec.text[s..e])
        }
    }

    #[inline]
    fn push_field(&mut self, i: usize, buf: &mut Vec<u8>, out: bool) {
        if i == 0 {
            self.ensure_text();
            buf.extend_from_slice(&self.rec.text);
            return;
        }
        self.ensure_split();
        if i > self.rec.nf {
            return;
        }
        if self.rec.mat {
            let fmt = if out { &self.ofmt } else { &self.convfmt };
            self.rec.fields[i - 1].push_to(buf, fmt);
        } else {
            let (s, e) = self.rec.ranges[i - 1];
            buf.extend_from_slice(&self.rec.text[s..e]);
        }
    }

    pub fn set_field(&mut self, i: usize, v: Value) -> R<()> {
        if i == 0 {
            let mut t = std::mem::take(&mut self.rec.text);
            t.clear();
            v.push_to(&mut t, &self.convfmt);
            self.rec.text = t;
            self.rec.reset();
            return Ok(());
        }
        self.ensure_split();
        self.rec.materialize();
        if i > self.rec.nf {
            self.rec.fields.resize(i, Value::Uninit);
            self.rec.nf = i;
        }
        self.rec.fields[i - 1] = v;
        self.rec.text_ok = false;
        Ok(())
    }

    /// More fields, with the text of the record left as it is.
    pub fn grow_nf(&mut self, n: usize) {
        self.rec.materialize();
        self.rec.fields.resize(n, Value::Uninit);
        self.rec.nf = n;
    }

    pub fn set_nf(&mut self, n: usize) {
        self.ensure_split();
        self.rec.materialize();
        self.rec.fields.resize(n, Value::Uninit);
        self.rec.nf = n;
        self.rec.text_ok = false;
    }

    /// Replace $0 with `buf` (swapped in; `buf` receives the old text).
    pub fn set_record(&mut self, buf: &mut Vec<u8>) {
        std::mem::swap(&mut self.rec.text, buf);
        self.rec.reset();
    }

    fn inc_slot(&mut self, s: u32) {
        match &mut self.g[s as usize] {
            Value::Num(n) => *n += 1.0,
            v => *v = Value::Num(v.to_num() + 1.0),
        }
    }

    fn set_rt(&mut self) {
        if self.prog.uses_rt {
            self.g[RT as usize] = Value::str(&self.rt);
        }
    }

    // ------------------------------------------------------------ specials

    fn bytes_of(&self, s: u32) -> Vec<u8> {
        let mut b = Vec::new();
        self.g[s as usize].push_to(&mut b, &self.convfmt);
        b
    }

    pub fn fs_mode(&mut self, fs: &[u8], para: bool) -> R<FsMode> {
        Ok(if fs == b" " {
            FsMode::Space
        } else if fs.is_empty() {
            FsMode::Chars
        } else if fs.len() == 1 && !(self.icase && fs[0].is_ascii_alphabetic()) {
            if para { FsMode::ByteNl(fs[0]) } else { FsMode::Byte(fs[0]) }
        } else if para {
            let mut src = b"(".to_vec();
            src.extend_from_slice(fs);
            src.extend_from_slice(b")|\n");
            FsMode::Regex(self.regex_from_bytes(&src)?)
        } else if fs == b"\\t" {
            FsMode::Byte(b'\t')
        } else {
            FsMode::Regex(self.regex_from_bytes(fs)?)
        })
    }

    fn update_fs(&mut self) -> R<()> {
        let fs = self.bytes_of(FS);
        self.fs = self.fs_mode(&fs, self.para)?;
        Ok(())
    }

    fn update_rs(&mut self) -> R<()> {
        let rs = self.bytes_of(RS);
        self.para = rs.is_empty();
        self.rs = if rs.is_empty() {
            RsMode::Para
        } else if rs.len() == 1 && !(self.icase && rs[0].is_ascii_alphabetic()) {
            RsMode::Byte(rs[0])
        } else {
            RsMode::Regex(self.regex_from_bytes(&rs)?)
        };
        self.update_fs()
    }

    pub fn special_set(&mut self, s: u32) -> R<()> {
        match s {
            NF => {
                let n = self.g[NF as usize].to_num();
                if !(0.0..1e7).contains(&n) {
                    return self.fatal("NF set to an invalid value");
                }
                self.set_nf(n as usize);
            }
            FS => {
                if !self.rec.text.is_empty() {
                    self.ensure_split();
                }
                self.update_fs()?;
            }
            RS => self.update_rs()?,
            OFS => {
                self.ensure_text();
                self.ofs = self.bytes_of(OFS);
            }
            ORS => self.ors = self.bytes_of(ORS),
            SUBSEP => self.subsep = self.bytes_of(SUBSEP),
            CONVFMT => self.convfmt = self.bytes_of(CONVFMT),
            OFMT => self.ofmt = self.bytes_of(OFMT),
            IGNORECASE => {
                self.icase = self.g[IGNORECASE as usize].to_bool();
                self.update_rs()?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Assign `name=value` from the command line / -v.
    /// Whether input that is opened now has CR LF for a line end: not if the program
    /// looks for a CR itself, or gawk's BINMODE is set.
    fn text_input(&self) -> bool {
        let binmode = || {
            let v = self.prog.global_names.iter().position(|n| n == "BINMODE").map(|i| &self.g[i]);
            v.is_some_and(|v| v.to_num() as i64 & 1 == 1 || v.to_str(&self.convfmt).contains(&b'r'))
        };
        !(self.prog.wants_cr || self.binmode || self.g[RS as usize].to_str(&self.convfmt).contains(&b'\r') || binmode() || qcore::crlf::keep_cr(|k| self.ctx.var(k).map(|v| v.to_string())))
    }

    pub fn cmdline_assign(&mut self, name: &str, val: &[u8]) -> R<()> {
        if name == "BINMODE" {
            self.binmode = matches!(val, b"1" | b"3" | b"r" | b"rw" | b"wr");
        }
        if self.name_slots.is_none() {
            let m = self.prog.global_names.iter().enumerate().map(|(i, n)| (n.clone(), i as u32)).collect();
            self.name_slots = Some(m);
        }
        let slot = self.name_slots.as_ref().and_then(|m| m.get(name).copied());
        if let Some(s) = slot {
            if self.prog.global_array[s as usize] {
                return self.fatal(format!("cannot assign to array `{name}'"));
            }
            let v = crate::lexer::unescape(val);
            self.g[s as usize] = Value::strnum(&v);
            if s < NSPECIAL {
                self.special_set(s)?;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------ regex

    pub fn regex_from_bytes(&mut self, b: &[u8]) -> R<Rc<Re>> {
        let icase = self.icase;
        let cache = if icase { &mut self.re_cache_ic } else { &mut self.re_cache };
        if let Some(r) = cache.get(b) {
            return Ok(r.clone());
        }
        match Re::new(b, icase) {
            Ok(re) => {
                let rc = Rc::new(re);
                let cache = if icase { &mut self.re_cache_ic } else { &mut self.re_cache };
                if cache.len() >= 500 {
                    cache.clear();
                }
                cache.insert(b.to_vec(), rc.clone());
                Ok(rc)
            }
            Err(e) => self.fatal(format!("regular expression `{}': {e}", String::from_utf8_lossy(b))),
        }
    }

    fn static_icase(&mut self, i: u32) -> R<Rc<Re>> {
        let i = i as usize;
        if self.icase_static.len() <= i {
            self.icase_static.resize(i + 1, None);
        }
        if let Some(r) = &self.icase_static[i] {
            return Ok(r.clone());
        }
        let prog = self.prog;
        let r = match Re::new(&prog.regexes[i].0, true) {
            Ok(r) => Rc::new(r),
            Err(e) => return self.fatal(e),
        };
        self.icase_static[i] = Some(r.clone());
        Ok(r)
    }

    /// Regex operand: static literal or dynamic string.
    pub fn regex_of(&mut self, e: &Expr) -> R<Rc<Re>> {
        match e {
            Expr::Regex(i) => {
                if self.icase {
                    self.static_icase(*i)
                } else {
                    Ok(self.prog.regexes[*i as usize].1.clone())
                }
            }
            _ => {
                let v = self.eval(e)?;
                match &v {
                    Value::Str(s) | Value::StrNum(s) => self.regex_from_bytes(s),
                    _ => {
                        let mut b = Vec::new();
                        v.push_to(&mut b, &self.convfmt);
                        self.regex_from_bytes(&b)
                    }
                }
            }
        }
    }

    #[inline]
    fn match_static_rec(&mut self, i: u32) -> R<bool> {
        self.ensure_text();
        if self.icase {
            let r = self.static_icase(i)?;
            return Ok(r.is_match(&self.rec.text));
        }
        let prog = self.prog;
        Ok(prog.regexes[i as usize].1.is_match(&self.rec.text))
    }

    fn match_subject(&mut self, a: &Expr, re: &Re) -> R<bool> {
        if let Expr::Field(ie) = a {
            let i = self.field_index(ie)?;
            if i == 0 {
                self.ensure_text();
                return Ok(re.is_match(&self.rec.text));
            }
            self.ensure_split();
            if let Some(s) = self.rec.field_slice(i) {
                return Ok(re.is_match(s));
            }
        }
        let v = self.eval(a)?;
        Ok(match &v {
            Value::Str(s) | Value::StrNum(s) => re.is_match(s),
            _ => {
                let mut b = Vec::new();
                v.push_to(&mut b, &self.convfmt);
                re.is_match(&b)
            }
        })
    }

    fn eval_match(&mut self, a: &Expr, r: &Expr) -> R<bool> {
        if let (Expr::Regex(i), false) = (r, self.icase) {
            let prog = self.prog;
            return self.match_subject(a, &prog.regexes[*i as usize].1);
        }
        let re = self.regex_of(r)?;
        self.match_subject(a, &re)
    }

    // ------------------------------------------------------------ arrays

    #[inline]
    pub fn arr(&self, a: VarRef) -> &RefCell<Array> {
        match a {
            VarRef::Global(s) => &self.ga[s as usize],
            VarRef::Local(i) => self.la.get(self.fp + i as usize).and_then(|o| o.as_deref()).unwrap_or(&self.dummy),
        }
    }

    pub fn key(&mut self, subs: &[Expr]) -> R<Vec<u8>> {
        let mut k = std::mem::take(&mut self.kbuf);
        k.clear();
        for (i, s) in subs.iter().enumerate() {
            if i > 0 {
                k.extend_from_slice(&self.subsep);
            }
            self.push_expr(s, &mut k, false)?;
        }
        Ok(k)
    }

    pub fn is_array_ref(&self, v: VarRef) -> bool {
        match v {
            VarRef::Global(s) => self.prog.global_array[s as usize],
            VarRef::Local(i) => self.la.get(self.fp + i as usize).is_some_and(|o| o.is_some()),
        }
    }

    pub fn array_ref(&mut self, e: &Expr) -> R<ArrRc> {
        if let Expr::ArgName(v) = e {
            match *v {
                VarRef::Global(s) if self.prog.global_array[s as usize] => return Ok(self.ga[s as usize].clone()),
                VarRef::Local(i) => {
                    if let Some(Some(a)) = self.la.get(self.fp + i as usize) {
                        return Ok(a.clone());
                    }
                }
                _ => {}
            }
        }
        self.fatal("attempt to use a scalar value as an array")
    }

    fn read_ref(&mut self, v: VarRef) -> R<Value> {
        if self.is_array_ref(v) {
            return self.fatal("attempt to use an array in a scalar context");
        }
        Ok(match v {
            VarRef::Global(NF) => Value::Num(self.nf() as f64),
            VarRef::Global(s) => self.g[s as usize].clone(),
            VarRef::Local(i) => self.ls[self.fp + i as usize].clone(),
        })
    }

    // ------------------------------------------------------------ evaluation

    /// Evaluate to an owned byte string (CONVFMT for numbers).
    pub fn eval_bytes(&mut self, e: &Expr) -> R<Vec<u8>> {
        let mut b = Vec::new();
        self.push_expr(e, &mut b, false)?;
        Ok(b)
    }

    /// Evaluate to a shared string.
    pub fn eval_str(&mut self, e: &Expr) -> R<Str> {
        let v = self.eval(e)?;
        Ok(v.to_str(&self.convfmt))
    }

    /// Append the string value of `e` (OFMT for numbers if `out`).
    pub fn push_expr(&mut self, e: &Expr, buf: &mut Vec<u8>, out: bool) -> R<()> {
        match e {
            Expr::Str(s) => buf.extend_from_slice(s),
            Expr::Field(ie) => {
                let i = self.field_index(ie)?;
                self.push_field(i, buf, out);
            }
            Expr::Var(s) => {
                let fmt = if out { &self.ofmt } else { &self.convfmt };
                self.g[*s as usize].push_to(buf, fmt);
            }
            Expr::Local(s) => {
                let fmt = if out { &self.ofmt } else { &self.convfmt };
                self.ls[self.fp + *s as usize].push_to(buf, fmt);
            }
            Expr::Num(n) => num_to_bytes(buf, *n, if out { &self.ofmt } else { &self.convfmt }),
            Expr::NF => {
                let n = self.nf();
                push_i64(buf, n as i64);
            }
            Expr::Concat(parts) => {
                for p in parts {
                    self.push_expr(p, buf, false)?;
                }
            }
            Expr::Index(a, subs) => {
                let k = self.key(subs)?;
                let fmt = if out { &self.ofmt } else { &self.convfmt };
                let cell = match *a {
                    VarRef::Global(s) => &self.ga[s as usize],
                    VarRef::Local(i) => self.la.get(self.fp + i as usize).and_then(|o| o.as_deref()).unwrap_or(&self.dummy),
                };
                cell.borrow_mut().get_mut(&k).push_to(buf, fmt);
                self.kbuf = k;
            }
            _ => {
                let v = self.eval(e)?;
                v.push_to(buf, if out { &self.ofmt } else { &self.convfmt });
            }
        }
        Ok(())
    }

    pub fn eval(&mut self, e: &Expr) -> R<Value> {
        if !self.guard.ok() {
            return self.fatal("expression nesting too deep");
        }
        Ok(match e {
            Expr::Num(n) => Value::Num(*n),
            Expr::Str(s) => Value::Str(s.clone()),
            Expr::Var(s) => self.g[*s as usize].clone(),
            Expr::Local(s) => self.ls[self.fp + *s as usize].clone(),
            Expr::NF => Value::Num(self.nf() as f64),
            Expr::Field(ie) => {
                let i = self.field_index(ie)?;
                self.get_field(i)
            }
            Expr::Index(a, subs) => {
                let k = self.key(subs)?;
                let v = self.arr(*a).borrow_mut().get_mut(&k).clone();
                self.kbuf = k;
                v
            }
            Expr::Regex(_) | Expr::In(..) | Expr::Cmp(..) | Expr::And(..) | Expr::Or(..) | Expr::Not(_) | Expr::Match(..) => {
                Value::Num(num(self.eval_bool(e)?))
            }
            Expr::Assign(lv, rhs) => {
                let v = self.eval(rhs)?;
                self.store(lv, v.clone())?;
                v
            }
            Expr::AugAssign(op, lv, rhs) => Value::Num(self.aug_assign(*op, lv, rhs)?),
            Expr::IncDec(lv, d, post) => Value::Num(self.incdec(lv, *d, *post)?),
            Expr::Cond(c, a, b) => {
                if self.eval_bool(c)? {
                    self.eval(a)?
                } else {
                    self.eval(b)?
                }
            }
            Expr::Neg(_) | Expr::UPlus(_) | Expr::Bin(..) => Value::Num(self.eval_num(e)?),
            Expr::Concat(parts) => {
                let mut buf = std::mem::take(&mut self.cbuf);
                buf.clear();
                for p in parts {
                    self.push_expr(p, &mut buf, false)?;
                }
                let v = Value::Str(Rc::from(&buf[..]));
                self.cbuf = buf;
                v
            }
            Expr::Call(f, args) => self.call(*f, args)?,
            Expr::Builtin(b, args) => self.builtin(*b, args)?,
            Expr::Getline(k, lv, src) => Value::Num(self.getline(*k, lv.as_deref(), src.as_deref())?),
            Expr::ArgName(v) => self.read_ref(*v)?,
        })
    }

    pub fn eval_num(&mut self, e: &Expr) -> R<f64> {
        match e {
            Expr::Num(n) => Ok(*n),
            Expr::Var(s) => Ok(self.g[*s as usize].to_num()),
            Expr::Local(s) => Ok(self.ls[self.fp + *s as usize].to_num()),
            Expr::NF => Ok(self.nf() as f64),
            Expr::Field(ie) => {
                let i = self.field_index(ie)?;
                Ok(self.field_num(i))
            }
            Expr::Index(a, subs) => {
                let k = self.key(subs)?;
                let n = self.arr(*a).borrow_mut().get_mut(&k).to_num();
                self.kbuf = k;
                Ok(n)
            }
            Expr::Bin(op, a, b) => {
                let x = self.eval_num(a)?;
                let y = self.eval_num(b)?;
                match arith(*op, x, y) {
                    Ok(v) => Ok(v),
                    Err(m) => self.fatal(m),
                }
            }
            Expr::Neg(a) => Ok(-self.eval_num(a)?),
            Expr::UPlus(a) => self.eval_num(a),
            Expr::AugAssign(op, lv, rhs) => self.aug_assign(*op, lv, rhs),
            Expr::IncDec(lv, d, post) => self.incdec(lv, *d, *post),
            Expr::Regex(_) | Expr::In(..) | Expr::Cmp(..) | Expr::And(..) | Expr::Or(..) | Expr::Not(_) | Expr::Match(..) => {
                Ok(num(self.eval_bool(e)?))
            }
            Expr::Cond(c, a, b) => {
                if self.eval_bool(c)? {
                    self.eval_num(a)
                } else {
                    self.eval_num(b)
                }
            }
            Expr::Getline(k, lv, src) => self.getline(*k, lv.as_deref(), src.as_deref()),
            _ => Ok(self.eval(e)?.to_num()),
        }
    }

    pub fn eval_bool(&mut self, e: &Expr) -> R<bool> {
        match e {
            Expr::Num(n) => Ok(*n != 0.0),
            Expr::Regex(i) => self.match_static_rec(*i),
            Expr::Not(a) => Ok(!self.eval_bool(a)?),
            Expr::And(a, b) => Ok(self.eval_bool(a)? && self.eval_bool(b)?),
            Expr::Or(a, b) => Ok(self.eval_bool(a)? || self.eval_bool(b)?),
            Expr::Cmp(op, a, b) => self.compare(*op, a, b),
            Expr::Match(neg, a, r) => Ok(self.eval_match(a, r)? != *neg),
            Expr::In(subs, a) => {
                let k = self.key(subs)?;
                let r = self.arr(*a).borrow().contains(&k);
                self.kbuf = k;
                Ok(r)
            }
            Expr::Bin(..) | Expr::Neg(_) | Expr::UPlus(_) | Expr::NF | Expr::IncDec(..) | Expr::AugAssign(..) | Expr::Getline(..) => {
                Ok(self.eval_num(e)? != 0.0)
            }
            Expr::Cond(c, a, b) => {
                if self.eval_bool(c)? {
                    self.eval_bool(a)
                } else {
                    self.eval_bool(b)
                }
            }
            _ => Ok(self.eval(e)?.to_bool()),
        }
    }

    /// Compare a field with a number without allocating.
    fn cmp_field_num(&mut self, op: CmpOp, i: usize, y: f64, field_left: bool) -> Option<bool> {
        if i == 0 {
            self.ensure_text();
        } else {
            self.ensure_split();
        }
        let s: &[u8] = if i == 0 { &self.rec.text } else { self.rec.field_slice(i)? };
        let r = match crate::value::looks_numeric(s) {
            Some(x) => {
                if field_left {
                    cmp_num(op, x, y)
                } else {
                    cmp_num(op, y, x)
                }
            }
            None => {
                let mut b = Vec::new();
                num_to_bytes(&mut b, y, &self.convfmt);
                if field_left { cmp_str(op, s, &b) } else { cmp_str(op, &b, s) }
            }
        };
        Some(r)
    }

    fn compare(&mut self, op: CmpOp, a: &Expr, b: &Expr) -> R<bool> {
        let an = is_num_expr(a);
        let bn = is_num_expr(b);
        if an && bn {
            let x = self.eval_num(a)?;
            let y = self.eval_num(b)?;
            return Ok(cmp_num(op, x, y));
        }
        if let (Expr::Field(ie), true) = (a, bn) {
            let i = self.field_index(ie)?;
            let y = self.eval_num(b)?;
            if let Some(r) = self.cmp_field_num(op, i, y, true) {
                return Ok(r);
            }
        } else if let (true, Expr::Field(ie)) = (an, b) {
            let x = self.eval_num(a)?;
            let i = self.field_index(ie)?;
            if let Some(r) = self.cmp_field_num(op, i, x, false) {
                return Ok(r);
            }
        } else if let (Expr::Field(ie), Expr::Str(s)) = (a, b) {
            let i = self.field_index(ie)?;
            if i == 0 {
                self.ensure_text();
                return Ok(cmp_str(op, &self.rec.text, s));
            }
            self.ensure_split();
            if let Some(f) = self.rec.field_slice(i) {
                return Ok(cmp_str(op, f, s));
            }
        }
        let va = self.eval(a)?;
        if let (Value::Num(x), true) = (&va, bn) {
            let y = self.eval_num(b)?;
            return Ok(cmp_num(op, *x, y));
        }
        let vb = self.eval(b)?;
        Ok(self.cmp_values(op, &va, &vb))
    }

    pub fn cmp_values(&self, op: CmpOp, a: &Value, b: &Value) -> bool {
        if let (Some(x), Some(y)) = (a.cmp_num(), b.cmp_num()) {
            return cmp_num(op, x, y);
        }
        let sa = a.to_str(&self.convfmt);
        let sb = b.to_str(&self.convfmt);
        cmp_str(op, &sa, &sb)
    }

    // ------------------------------------------------------------ assignment

    pub fn store(&mut self, lv: &LVal, v: Value) -> R<()> {
        match lv {
            LVal::Var(s) => self.g[*s as usize] = v,
            LVal::Local(s) => {
                let i = self.fp + *s as usize;
                self.ls[i] = v;
            }
            LVal::Special(s) => {
                self.g[*s as usize] = v;
                self.special_set(*s)?;
            }
            LVal::Field(ie) => {
                let i = self.field_index(ie)?;
                self.set_field(i, v)?;
            }
            LVal::Index(a, subs) => {
                let k = self.key(subs)?;
                self.arr(*a).borrow_mut().set(&k, v);
                self.kbuf = k;
            }
        }
        Ok(())
    }

    fn aug_assign(&mut self, op: Op, lv: &LVal, rhs: &Expr) -> R<f64> {
        let r = self.eval_num(rhs)?;
        self.modify(lv, |cur| arith(op, cur, r)).map(|(_, n)| n)
    }

    fn incdec(&mut self, lv: &LVal, d: f64, post: bool) -> R<f64> {
        let (old, new) = self.modify(lv, |cur| Ok(cur + d))?;
        Ok(if post { old } else { new })
    }

    /// Read-modify-write a numeric lvalue; returns (old, new).
    fn modify(&mut self, lv: &LVal, f: impl Fn(f64) -> Result<f64, &'static str>) -> R<(f64, f64)> {
        let res = match lv {
            LVal::Var(s) => {
                let slot = &mut self.g[*s as usize];
                let cur = slot.to_num();
                f(cur).map(|n| {
                    *slot = Value::Num(n);
                    (cur, n)
                })
            }
            LVal::Local(s) => {
                let slot = &mut self.ls[self.fp + *s as usize];
                let cur = slot.to_num();
                f(cur).map(|n| {
                    *slot = Value::Num(n);
                    (cur, n)
                })
            }
            LVal::Special(s) => {
                let cur = if *s == NF { self.nf() as f64 } else { self.g[*s as usize].to_num() };
                match f(cur) {
                    Ok(n) => {
                        self.g[*s as usize] = Value::Num(n);
                        self.special_set(*s)?;
                        Ok((cur, n))
                    }
                    Err(m) => Err(m),
                }
            }
            LVal::Field(ie) => {
                let i = self.field_index(ie)?;
                let cur = self.field_num(i);
                match f(cur) {
                    Ok(n) => {
                        self.set_field(i, Value::Num(n))?;
                        Ok((cur, n))
                    }
                    Err(m) => Err(m),
                }
            }
            LVal::Index(a, subs) => {
                let k = self.key(subs)?;
                let r = {
                    let mut arr = self.arr(*a).borrow_mut();
                    let slot = arr.get_mut(&k);
                    let cur = slot.to_num();
                    f(cur).map(|n| {
                        *slot = Value::Num(n);
                        (cur, n)
                    })
                };
                self.kbuf = k;
                r
            }
        };
        match res {
            Ok(r) => Ok(r),
            Err(m) => self.fatal(m),
        }
    }

    pub fn place_of(&mut self, e: &Expr) -> R<Place> {
        Ok(match e {
            Expr::Var(s) => Place::G(*s),
            Expr::Local(s) => Place::L(*s),
            Expr::NF => Place::Nf,
            Expr::Field(ie) => Place::Field(self.field_index(ie)?),
            Expr::Index(a, subs) => {
                let k = self.key(subs)?;
                Place::Elem(*a, k)
            }
            _ => return self.fatal("assignment to a non-lvalue"),
        })
    }

    pub fn place_get(&mut self, p: &Place) -> Value {
        match p {
            Place::G(s) => self.g[*s as usize].clone(),
            Place::L(s) => self.ls[self.fp + *s as usize].clone(),
            Place::Nf => Value::Num(self.nf() as f64),
            Place::Field(i) => self.get_field(*i),
            Place::Elem(a, k) => self.arr(*a).borrow_mut().get_mut(k).clone(),
        }
    }

    pub fn place_set(&mut self, p: Place, v: Value) -> R<()> {
        match p {
            Place::G(s) => {
                self.g[s as usize] = v;
                if s < NSPECIAL {
                    self.special_set(s)?;
                }
            }
            Place::L(s) => {
                let i = self.fp + s as usize;
                self.ls[i] = v;
            }
            Place::Nf => {
                self.g[NF as usize] = v;
                self.special_set(NF)?;
            }
            Place::Field(i) => self.set_field(i, v)?,
            Place::Elem(a, k) => self.arr(a).borrow_mut().set(&k, v),
        }
        Ok(())
    }

    // ------------------------------------------------------------ calls

    fn call(&mut self, fi: u32, args: &[Expr]) -> R<Value> {
        let prog = self.prog;
        let f = &prog.funcs[fi as usize];
        if !self.guard.ok() {
            return self.fatal(format!("function `{}': call nesting too deep", f.name));
        }
        let base = self.ls.len();
        for (i, a) in args.iter().enumerate() {
            if f.is_array.get(i).copied().unwrap_or(false) {
                let r = self.array_ref(a);
                let r = match r {
                    Ok(r) => r,
                    Err(e) => {
                        self.ls.truncate(base);
                        self.la.truncate(base);
                        self.err = format!("function `{}': parameter {} must be an array", f.name, i + 1);
                        return Err(e);
                    }
                };
                self.ls.push(Value::Uninit);
                self.la.push(Some(r));
            } else {
                let v = match a {
                    Expr::ArgName(v) => self.read_ref(*v),
                    _ => self.eval(a),
                };
                match v {
                    Ok(v) => {
                        self.ls.push(v);
                        self.la.push(None);
                    }
                    Err(e) => {
                        self.ls.truncate(base);
                        self.la.truncate(base);
                        return Err(e);
                    }
                }
            }
        }
        for i in args.len()..f.nparams {
            self.ls.push(Value::Uninit);
            self.la.push(if f.is_array[i] { Some(Rc::new(RefCell::new(Array::new()))) } else { None });
        }
        let saved = self.fp;
        self.fp = base;
        let r = self.exec_block(&f.body);
        self.fp = saved;
        self.ls.truncate(base);
        self.la.truncate(base);
        match r? {
            Flow::Return => Ok(std::mem::take(&mut self.ret)),
            _ => Ok(Value::Uninit),
        }
    }

    // ------------------------------------------------------------ input

    fn open_next_main(&mut self) -> R<bool> {
        loop {
            let argc = self.g[ARGC as usize].to_num();
            let argc = if argc > 0.0 { argc as usize } else { 0 };
            if self.argi >= argc {
                if !self.used_file {
                    self.used_file = true;
                    self.stdin_rd.set_text(self.text_input());
                    self.main_cur = MainCur::Stdin;
                    self.g[FNR as usize] = Value::Num(0.0);
                    return Ok(true);
                }
                return Ok(false);
            }
            let i = self.argi;
            self.argi += 1;
            let mut kb = Vec::new();
            push_i64(&mut kb, i as i64);
            let arg = match self.ga[ARGV as usize].borrow().get(&kb) {
                Some(v) => v.to_str(&self.convfmt),
                None => continue,
            };
            if arg.is_empty() {
                continue;
            }
            if let Some((name, val)) = crate::split_assignment(&arg) {
                self.cmdline_assign(&name, val)?;
                continue;
            }
            self.used_file = true;
            self.g[FILENAME as usize] = Value::StrNum(arg.clone());
            self.g[FNR as usize] = Value::Num(0.0);
            let name = String::from_utf8_lossy(&arg).into_owned();
            if name == "-" || name == "/dev/stdin" {
                self.stdin_rd.set_text(self.text_input());
                self.main_cur = MainCur::Stdin;
                return Ok(true);
            }
            match self.open_file(&name) {
                Ok(f) => {
                    self.main_cur = MainCur::File(Reader::new(Src::File(f), self.text_input()));
                    return Ok(true);
                }
                Err(e) => {
                    self.flush_out()?;
                    let _ = writeln!(self.ctx.stderr, "awk: cannot open \"{name}\" ({})", qcore::strerror(&e));
                    self.status = 2;
                }
            }
        }
    }

    /// Read the next main-input record into `buf`; updates NR/FNR.
    pub fn read_main(&mut self, buf: &mut Vec<u8>) -> R<bool> {
        loop {
            let r = match &mut self.main_cur {
                MainCur::None => {
                    if !self.open_next_main()? {
                        return Ok(false);
                    }
                    if !self.prog.beginfile.is_empty() {
                        let prog = self.prog;
                        for b in &prog.beginfile {
                            match self.exec_block(b) {
                                Ok(_) => {}
                                Err(Stop::NextFile) => {
                                    self.end_main_file();
                                    break;
                                }
                                Err(e) => return Err(e),
                            }
                        }
                    }
                    continue;
                }
                MainCur::Stdin => {
                    if self.ctx.stdin_tty && !self.out.is_empty() {
                        self.flush_out()?;
                    }
                    self.stdin_rd.read_record(&self.rs, &mut *self.ctx.stdin, buf, &mut self.rt)
                }
                MainCur::File(r) => r.read_record(&self.rs, &mut *self.ctx.stdin, buf, &mut self.rt),
            };
            match r {
                Ok(true) => {
                    self.inc_slot(NR);
                    self.inc_slot(FNR);
                    self.set_rt();
                    return Ok(true);
                }
                Ok(false) => {
                    if !self.prog.endfile.is_empty() && !matches!(self.main_cur, MainCur::None) {
                        let prog = self.prog;
                        for b in &prog.endfile {
                            self.exec_block(b)?;
                        }
                    }
                    self.end_main_file()
                }
                Err(e) => {
                    let f = String::from_utf8_lossy(&self.bytes_of(FILENAME)).into_owned();
                    return self.fatal(format!("error reading input file `{f}': {}", qcore::strerror(&e)));
                }
            }
        }
    }

    pub fn end_main_file(&mut self) {
        if let MainCur::File(mut r) = std::mem::replace(&mut self.main_cur, MainCur::None) {
            r.close();
        }
    }

    fn open_file(&self, name: &str) -> std::io::Result<std::fs::File> {
        match qcore::special_dev(name) {
            Some(qcore::Dev::Clipboard) => qcore::clipboard::reader(),
            _ => std::fs::File::open(self.ctx.path(name)),
        }
    }

    fn input_ref(&mut self, name: &[u8], cmd: bool) -> R<Option<InRef>> {
        if !cmd && (name == b"-" || name == b"/dev/stdin") {
            self.stdin_rd.set_text(self.text_input());
            return Ok(Some(InRef::Stdin));
        }
        if let Some(i) = self.inputs.iter().position(|(n, _)| n == name) {
            return Ok(Some(InRef::Idx(i)));
        }
        let n = String::from_utf8_lossy(name).into_owned();
        let src = if cmd {
            self.flush_all()?;
            match self.ctx.host.popen_read(&n) {
                Ok(r) => Src::Pipe(r),
                Err(_) => return Ok(None),
            }
        } else {
            match self.open_file(&n) {
                Ok(f) => {
                    if f.metadata().map(|m| m.is_dir()).unwrap_or(false) {
                        return Ok(None);
                    }
                    Src::File(f)
                }
                Err(_) => return Ok(None),
            }
        };
        self.inputs.push((name.to_vec(), Reader::new(src, self.text_input())));
        Ok(Some(InRef::Idx(self.inputs.len() - 1)))
    }

    fn getline(&mut self, kind: GetKind, lv: Option<&LVal>, src: Option<&Expr>) -> R<f64> {
        let mut buf = std::mem::take(&mut self.gbuf);
        let got = match kind {
            GetKind::Simple => self.read_main(&mut buf)?,
            _ => {
                let name = match src {
                    Some(e) => self.eval_bytes(e)?,
                    None => Vec::new(),
                };
                let r = match self.input_ref(&name, kind == GetKind::Cmd)? {
                    Some(r) => r,
                    None => {
                        self.gbuf = buf;
                        return Ok(-1.0);
                    }
                };
                let res = match r {
                    InRef::Stdin => self.stdin_rd.read_record(&self.rs, &mut *self.ctx.stdin, &mut buf, &mut self.rt),
                    InRef::Idx(i) => self.inputs[i].1.read_record(&self.rs, &mut *self.ctx.stdin, &mut buf, &mut self.rt),
                };
                match res {
                    Ok(true) => {
                        if kind == GetKind::Cmd {
                            self.inc_slot(NR);
                        }
                        self.set_rt();
                        true
                    }
                    Ok(false) => false,
                    Err(_) => {
                        self.gbuf = buf;
                        return Ok(-1.0);
                    }
                }
            }
        };
        if got {
            match lv {
                None => self.set_record(&mut buf),
                Some(lv) => {
                    let v = Value::strnum(&buf);
                    self.store(lv, v)?;
                }
            }
        }
        self.gbuf = buf;
        Ok(num(got))
    }

    // ------------------------------------------------------------ statements

    pub fn exec_block(&mut self, b: &[Stmt]) -> R<Flow> {
        for s in b {
            let f = self.exec(s)?;
            if f != Flow::Normal {
                return Ok(f);
            }
        }
        Ok(Flow::Normal)
    }

    fn exec_expr(&mut self, e: &Expr) -> R<()> {
        match e {
            Expr::Assign(lv, rhs) => {
                let v = self.eval(rhs)?;
                self.store(lv, v)
            }
            Expr::IncDec(..) | Expr::AugAssign(..) => self.eval_num(e).map(|_| ()),
            _ => self.eval(e).map(|_| ()),
        }
    }

    fn exec_print(&mut self, args: &[Expr], redir: &Option<(RedirKind, Expr)>) -> R<()> {
        let mut buf = std::mem::take(&mut self.pbuf);
        buf.clear();
        if args.is_empty() {
            self.ensure_text();
            buf.extend_from_slice(&self.rec.text);
        } else {
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    buf.extend_from_slice(&self.ofs);
                }
                self.push_expr(a, &mut buf, true)?;
            }
        }
        buf.extend_from_slice(&self.ors);
        let r = self.write_to(redir, &buf);
        self.pbuf = buf;
        r
    }

    fn exec_printf(&mut self, args: &[Expr], redir: &Option<(RedirKind, Expr)>) -> R<()> {
        let fmt = self.eval_str(&args[0])?;
        let mut vals = Vec::with_capacity(args.len() - 1);
        for a in &args[1..] {
            vals.push(self.eval(a)?);
        }
        let mut buf = std::mem::take(&mut self.pbuf);
        buf.clear();
        crate::format::sprintf(&mut buf, &fmt, &vals, &self.convfmt);
        let r = self.write_to(redir, &buf);
        self.pbuf = buf;
        r
    }

    fn loop_body(&mut self, b: &Stmt) -> R<Option<Flow>> {
        if qcore::interrupted() {
            return Err(Stop::Interrupt);
        }
        Ok(match self.exec(b)? {
            Flow::Break => Some(Flow::Normal),
            Flow::Return => Some(Flow::Return),
            _ => None,
        })
    }

    pub fn exec(&mut self, s: &Stmt) -> R<Flow> {
        match s {
            Stmt::Expr(e, line) => {
                self.line = *line;
                self.exec_expr(e)?;
            }
            Stmt::Print(args, redir, line) => {
                self.line = *line;
                self.exec_print(args, redir)?;
            }
            Stmt::Printf(args, redir, line) => {
                self.line = *line;
                self.exec_printf(args, redir)?;
            }
            Stmt::If(c, t, e) => {
                if self.eval_bool(c)? {
                    return self.exec(t);
                } else if let Some(e) = e {
                    return self.exec(e);
                }
            }
            Stmt::While(c, b) => {
                while self.eval_bool(c)? {
                    if let Some(f) = self.loop_body(b)? {
                        return Ok(f);
                    }
                }
            }
            Stmt::Do(b, c) => loop {
                if let Some(f) = self.loop_body(b)? {
                    return Ok(f);
                }
                if !self.eval_bool(c)? {
                    break;
                }
            },
            Stmt::For(init, cond, incr, b) => {
                if let Some(i) = init {
                    self.exec(i)?;
                }
                loop {
                    if let Some(c) = cond {
                        if !self.eval_bool(c)? {
                            break;
                        }
                    }
                    if let Some(f) = self.loop_body(b)? {
                        return Ok(f);
                    }
                    if let Some(i) = incr {
                        self.exec(i)?;
                    }
                }
            }
            Stmt::ForIn(lv, a, b) => {
                let mut keys = self.arr(*a).borrow().keys();
                if self.prog.uses_procinfo {
                    self.sort_for_in(&mut keys, *a);
                }
                for k in keys {
                    self.store(lv, Value::StrNum(k))?;
                    if let Some(f) = self.loop_body(b)? {
                        return Ok(f);
                    }
                }
            }
            Stmt::Block(b) => return self.exec_block(b),
            Stmt::Next => return Err(Stop::Next),
            Stmt::NextFile => return Err(Stop::NextFile),
            Stmt::Exit(e, line) => {
                self.line = *line;
                if let Some(e) = e {
                    let n = self.eval_num(e)?;
                    self.exit_code = (n as i64 & 0xff) as i32;
                }
                return Err(Stop::Exit);
            }
            Stmt::Return(e) => {
                self.ret = match e {
                    Some(e) => self.eval(e)?,
                    None => Value::Uninit,
                };
                return Ok(Flow::Return);
            }
            Stmt::Break => return Ok(Flow::Break),
            Stmt::Continue => return Ok(Flow::Continue),
            Stmt::Delete(a, subs) => match subs {
                Some(subs) => {
                    let k = self.key(subs)?;
                    self.arr(*a).borrow_mut().remove(&k);
                    self.kbuf = k;
                }
                None => self.arr(*a).borrow_mut().clear(),
            },
            Stmt::Nop => {}
        }
        Ok(Flow::Normal)
    }

    fn sort_for_in(&mut self, keys: &mut [Str], a: VarRef) {
        let how = match self.ga[PROCINFO as usize].borrow().get(b"sorted_in") {
            Some(v) => v.to_str(&self.convfmt),
            None => return,
        };
        let arr = self.arr(a).borrow();
        let val = |k: &Str| arr.get(k).cloned().unwrap_or_default();
        let numk = |k: &Str| str_to_num(k);
        match &how[..] {
            b"@ind_str_asc" => keys.sort(),
            b"@ind_str_desc" => keys.sort_by(|x, y| y.cmp(x)),
            b"@ind_num_asc" => keys.sort_by(|x, y| numk(x).total_cmp(&numk(y)).then(x.cmp(y))),
            b"@ind_num_desc" => keys.sort_by(|x, y| numk(y).total_cmp(&numk(x)).then(y.cmp(x))),
            b"@val_num_asc" => keys.sort_by(|x, y| val(x).to_num().total_cmp(&val(y).to_num()).then(x.cmp(y))),
            b"@val_num_desc" => keys.sort_by(|x, y| val(y).to_num().total_cmp(&val(x).to_num()).then(y.cmp(x))),
            b"@val_str_asc" | b"@val_type_asc" => {
                keys.sort_by(|x, y| val(x).to_str(b"%.6g").cmp(&val(y).to_str(b"%.6g")).then(x.cmp(y)))
            }
            b"@val_str_desc" | b"@val_type_desc" => {
                keys.sort_by(|x, y| val(y).to_str(b"%.6g").cmp(&val(x).to_str(b"%.6g")).then(y.cmp(x)))
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ main loop

    fn pattern_match(&mut self, p: &Pattern) -> R<bool> {
        match p {
            Pattern::All => Ok(true),
            Pattern::Expr(e) => self.eval_bool(e),
            Pattern::Range(a, b, i) => {
                if !self.range_on[*i] {
                    if self.eval_bool(a)? {
                        if !self.eval_bool(b)? {
                            self.range_on[*i] = true;
                        }
                        Ok(true)
                    } else {
                        Ok(false)
                    }
                } else {
                    if self.eval_bool(b)? {
                        self.range_on[*i] = false;
                    }
                    Ok(true)
                }
            }
        }
    }

    fn main_loop(&mut self) -> R<()> {
        let prog = self.prog;
        let mut buf = Vec::new();
        loop {
            if qcore::interrupted() {
                return Err(Stop::Interrupt);
            }
            if !self.read_main(&mut buf)? {
                return Ok(());
            }
            self.set_record(&mut buf);
            for rule in &prog.rules {
                if !self.pattern_match(&rule.pattern)? {
                    continue;
                }
                let r = match &rule.action {
                    None => self.exec_print(&[], &None),
                    Some(b) => self.exec_block(b).map(|_| ()),
                };
                match r {
                    Ok(()) => {}
                    Err(Stop::Next) => break,
                    Err(Stop::NextFile) => {
                        self.end_main_file();
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    }

    fn run_all(&mut self) -> R<()> {
        let prog = self.prog;
        let mut exiting = false;
        for b in &prog.begin {
            match self.exec_block(b) {
                Ok(_) => {}
                Err(Stop::Exit) => {
                    exiting = true;
                    break;
                }
                Err(Stop::Next) | Err(Stop::NextFile) => return self.fatal("`next' used in BEGIN action"),
                Err(e) => return Err(e),
            }
        }
        if !exiting && (!prog.rules.is_empty() || !prog.end.is_empty() || !prog.beginfile.is_empty() || !prog.endfile.is_empty()) {
            match self.main_loop() {
                Ok(()) | Err(Stop::Exit) => {}
                Err(e) => return Err(e),
            }
        }
        for b in &prog.end {
            match self.exec_block(b) {
                Ok(_) => {}
                Err(Stop::Exit) => break,
                Err(Stop::Next) | Err(Stop::NextFile) => return self.fatal("`next' used in END action"),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Run the program; returns the exit status.
    pub fn run(&mut self) -> i32 {
        let r = self.run_all();
        let mut code = if self.exit_code != 0 { self.exit_code } else { self.status };
        match r {
            Ok(()) => {}
            Err(Stop::Error) => {
                let _ = self.flush_out();
                let mut msg = format!("awk: line {}: {}", self.line, self.err);
                let nr = self.g[NR as usize].to_num();
                if nr > 0.0 {
                    let f = String::from_utf8_lossy(&self.bytes_of(FILENAME)).into_owned();
                    let fnr = self.g[FNR as usize].to_num();
                    msg.push_str(&format!(" (FILENAME={f} FNR={fnr})"));
                }
                let _ = writeln!(self.ctx.stderr, "{msg}");
                code = 2;
            }
            Err(Stop::Pipe) => {
                self.out.clear();
                self.close_all();
                return 141;
            }
            Err(Stop::Interrupt) => code = 130,
            Err(_) => {}
        }
        match self.flush_out() {
            Ok(()) => {}
            Err(Stop::Pipe) => {
                self.close_all();
                return 141;
            }
            Err(_) => {
                let _ = writeln!(self.ctx.stderr, "awk: {}", self.err);
                code = 2;
            }
        }
        self.close_all();
        code
    }
}
