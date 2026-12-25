//! Built-in functions.

use crate::array::Array;
use crate::ast::*;
use crate::interp::{Interp, R};
use crate::io::{FsMode, split_ranges};
use crate::regex::Re;
use crate::util::{Enc, byte_to_char, char_count, char_len_at, char_to_byte, enc, memmem};
use crate::value::{Str, Value, push_i64, str_to_num};
use std::rc::Rc;

/// sub/gsub replacement expansion: `&` = match, `\&` = literal &, `\\` = \.
fn expand_sub(out: &mut Vec<u8>, repl: &[u8], m: &[u8]) {
    let mut i = 0;
    while i < repl.len() {
        let c = repl[i];
        if c == b'\\' && i + 1 < repl.len() && (repl[i + 1] == b'&' || repl[i + 1] == b'\\') {
            out.push(repl[i + 1]);
            i += 2;
        } else if c == b'&' {
            out.extend_from_slice(m);
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
}

/// gensub replacement: `\0`/`&` = match, `\N` = group N.
fn expand_gensub(out: &mut Vec<u8>, repl: &[u8], s: &[u8], caps: &[Option<(usize, usize)>]) {
    let grp = |out: &mut Vec<u8>, n: usize| {
        if let Some(Some((a, b))) = caps.get(n) {
            out.extend_from_slice(&s[*a..*b]);
        }
    };
    let mut i = 0;
    while i < repl.len() {
        let c = repl[i];
        if c == b'\\' && i + 1 < repl.len() {
            let d = repl[i + 1];
            if d.is_ascii_digit() {
                grp(out, (d - b'0') as usize);
            } else if d == b'&' || d == b'\\' {
                out.push(d);
            } else {
                out.push(c);
                out.push(d);
            }
            i += 2;
        } else if c == b'&' {
            grp(out, 0);
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
}

/// Core of sub/gsub/gensub. `which`: 0 = all, n = only the n-th match.
fn substitute(re: &Re, s: &[u8], which: usize, mut f: impl FnMut(&mut Vec<u8>, (usize, usize), usize) -> ()) -> (Vec<u8>, usize) {
    let mut out = Vec::with_capacity(s.len() + 16);
    let mut pos = 0;
    let mut copied = 0;
    let mut prev_end = usize::MAX;
    let mut count = 0;
    let mut nmatch = 0;
    while pos <= s.len() {
        let Some((ms, me)) = re.find_at(s, pos) else { break };
        if ms == me && ms == prev_end {
            if ms >= s.len() {
                break;
            }
            pos = ms + char_len_at(s, ms);
            continue;
        }
        nmatch += 1;
        if which == 0 || which == nmatch {
            out.extend_from_slice(&s[copied..ms]);
            f(&mut out, (ms, me), pos);
            copied = me;
            count += 1;
        }
        if ms == me {
            if me >= s.len() {
                break;
            }
            pos = me + char_len_at(s, me);
        } else {
            pos = me;
        }
        prev_end = me;
        if which != 0 && nmatch >= which {
            break;
        }
    }
    if count == 0 {
        return (Vec::new(), 0);
    }
    out.extend_from_slice(&s[copied..]);
    (out, count)
}

fn key_int(k: &mut Vec<u8>, i: usize) -> &[u8] {
    k.clear();
    push_i64(k, i as i64);
    k
}

impl Interp<'_, '_, '_> {
    fn str_arg(&mut self, args: &[Expr], i: usize) -> R<Str> {
        self.eval_str(&args[i])
    }

    fn rec_str(&mut self) -> Str {
        self.ensure_text();
        Rc::from(&self.rec.text[..])
    }

    pub fn builtin(&mut self, b: Bi, args: &[Expr]) -> R<Value> {
        use Bi::*;
        let n = |x: f64| Ok(Value::Num(x));
        match b {
            Length => {
                if args.is_empty() {
                    self.ensure_text();
                    return n(char_count(&self.rec.text) as f64);
                }
                if let Expr::ArgName(v) = &args[0] {
                    if self.is_array_ref(*v) {
                        let a = self.array_ref(&args[0])?;
                        let l = a.borrow().len();
                        return n(l as f64);
                    }
                }
                if let Expr::Field(ie) = &args[0] {
                    let i = self.field_index(ie)?;
                    if i == 0 {
                        self.ensure_text();
                        return n(char_count(&self.rec.text) as f64);
                    }
                    self.ensure_split();
                    if let Some(s) = self.rec.field_slice(i) {
                        return n(char_count(s) as f64);
                    }
                }
                let s = self.str_arg(args, 0)?;
                n(char_count(&s) as f64)
            }
            Substr => {
                let s = self.str_arg(args, 0)?;
                let m = self.eval_num(&args[1])?;
                let e = enc(&s);
                let len = if e == Enc::Utf8 { char_count(&s) } else { s.len() };
                // gawk/onetrue semantics: truncate, clamp start to 1
                let start = if m.is_nan() { 1.0 } else { m.trunc().max(1.0) };
                let end = if args.len() > 2 {
                    let l = self.eval_num(&args[2])?;
                    if !(l >= 1.0) {
                        return Ok(Value::str(b""));
                    }
                    start + l.trunc()
                } else {
                    f64::INFINITY
                };
                let s1 = start;
                let e1 = end.min(len as f64 + 1.0);
                if e1 <= s1 {
                    return Ok(Value::str(b""));
                }
                let (a, z) = ((s1 as usize) - 1, (e1 as usize) - 1);
                let (ba, bz) = (char_to_byte(&s, e, a), char_to_byte(&s, e, z));
                if ba == 0 && bz == s.len() {
                    return Ok(Value::Str(s));
                }
                Ok(Value::str(&s[ba..bz]))
            }
            Index => {
                let s = self.str_arg(args, 0)?;
                let t = self.str_arg(args, 1)?;
                if t.is_empty() {
                    return n(1.0);
                }
                let found = if self.icase {
                    let (ls, lt) = (s.to_ascii_lowercase(), t.to_ascii_lowercase());
                    memmem(&ls, &lt)
                } else {
                    memmem(&s, &t)
                };
                match found {
                    Some(p) => n((byte_to_char(&s, enc(&s), p) + 1) as f64),
                    None => n(0.0),
                }
            }
            Split => self.bi_split(args),
            Sub | Gsub => self.bi_sub(args, b == Gsub),
            Match => self.bi_match(args),
            Gensub => self.bi_gensub(args),
            Sprintf => {
                let fmt = self.str_arg(args, 0)?;
                let mut vals = Vec::with_capacity(args.len());
                for a in &args[1..] {
                    vals.push(self.eval(a)?);
                }
                let mut out = Vec::new();
                crate::format::sprintf(&mut out, &fmt, &vals, &self.convfmt);
                Ok(Value::Str(Rc::from(out)))
            }
            Sin => n(self.eval_num(&args[0])?.sin()),
            Cos => n(self.eval_num(&args[0])?.cos()),
            Atan2 => {
                let y = self.eval_num(&args[0])?;
                let x = self.eval_num(&args[1])?;
                n(y.atan2(x))
            }
            Exp => n(self.eval_num(&args[0])?.exp()),
            Log => n(self.eval_num(&args[0])?.ln()),
            Sqrt => n(self.eval_num(&args[0])?.sqrt()),
            Int => n(self.eval_num(&args[0])?.trunc()),
            Rand => n(self.next_rand()),
            Srand => {
                let prev = self.seed;
                let s = if args.is_empty() {
                    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as f64).unwrap_or(0.0)
                } else {
                    self.eval_num(&args[0])?
                };
                self.reseed(s);
                n(prev)
            }
            Tolower | Toupper => {
                let s = self.str_arg(args, 0)?;
                let up = b == Toupper;
                let out: Vec<u8> = if s.is_ascii() || std::str::from_utf8(&s).is_err() {
                    if up { s.to_ascii_uppercase() } else { s.to_ascii_lowercase() }
                } else {
                    let st = std::str::from_utf8(&s).unwrap_or("");
                    if up { qcore::upper(st).into_bytes() } else { qcore::lower(st).into_bytes() }
                };
                Ok(Value::Str(Rc::from(out)))
            }
            System => {
                let cmd = self.str_arg(args, 0)?;
                self.flush_all()?;
                let st = self.ctx.host.system(&String::from_utf8_lossy(&cmd));
                n(st as f64)
            }
            Close => {
                let name = self.str_arg(args, 0)?;
                let r = self.close_name(&name)?;
                n(r as f64)
            }
            Fflush => {
                if args.is_empty() {
                    self.flush_all()?;
                    return n(0.0);
                }
                let name = self.str_arg(args, 0)?;
                if name.is_empty() {
                    self.flush_all()?;
                    return n(0.0);
                }
                match self.streams.iter().position(|s| s.name[..] == name[..]) {
                    Some(i) => {
                        if matches!(self.streams[i].sink, crate::io::Sink::Stdout) {
                            self.flush_out()?;
                        }
                        let _ = self.streams[i].flush();
                        n(0.0)
                    }
                    None if &name[..] == b"/dev/stdout" || &name[..] == b"-" => {
                        self.flush_out()?;
                        n(0.0)
                    }
                    None => n(-1.0),
                }
            }
            Systime => n(crate::time::now() as f64),
            Strftime => {
                let fmt: Str = if !args.is_empty() { self.str_arg(args, 0)? } else { Rc::from(&b"%a %b %e %H:%M:%S %Z %Y"[..]) };
                let t = if args.len() > 1 { self.eval_num(&args[1])? } else { crate::time::now() as f64 };
                let utc = if args.len() > 2 { self.eval(&args[2])?.to_bool() } else { false };
                let tz = self.ctx.var("TZ").map(|s| s.to_string());
                Ok(Value::Str(Rc::from(crate::time::strftime(&fmt, t as i64, utc, tz.as_deref()))))
            }
            Mktime => {
                let spec = self.str_arg(args, 0)?;
                let utc = if args.len() > 1 { self.eval(&args[1])?.to_bool() } else { false };
                let tz = self.ctx.var("TZ").map(|s| s.to_string());
                n(crate::time::mktime(&spec, utc, tz.as_deref()) as f64)
            }
            Asort | Asorti => self.bi_asort(args, b == Asorti),
            Strtonum => {
                let v = self.eval(&args[0])?;
                if let Value::Num(x) = v {
                    return n(x);
                }
                let s = v.to_str(&self.convfmt);
                let t: &[u8] = {
                    let mut i = 0;
                    while i < s.len() && crate::value::is_space(s[i]) {
                        i += 1;
                    }
                    &s[i..]
                };
                let (neg, t) = match t.first() {
                    Some(b'-') => (true, &t[1..]),
                    Some(b'+') => (false, &t[1..]),
                    _ => (false, t),
                };
                let r = if t.len() > 1 && t[0] == b'0' && (t[1] == b'x' || t[1] == b'X') {
                    let mut v = 0f64;
                    for &c in &t[2..] {
                        match (c as char).to_digit(16) {
                            Some(d) => v = v * 16.0 + d as f64,
                            None => break,
                        }
                    }
                    v
                } else if t.len() > 1 && t[0] == b'0' && t[1].is_ascii_digit() {
                    let mut v = 0f64;
                    for &c in &t[1..] {
                        match c {
                            b'0'..=b'7' => v = v * 8.0 + (c - b'0') as f64,
                            _ => break,
                        }
                    }
                    v
                } else {
                    str_to_num(t)
                };
                n(if neg { -r } else { r })
            }
            And | Or | Xor => {
                let mut acc = self.eval_num(&args[0])?.trunc().max(0.0) as u64;
                for a in &args[1..] {
                    let v = self.eval_num(a)?.trunc().max(0.0) as u64;
                    acc = match b {
                        And => acc & v,
                        Or => acc | v,
                        _ => acc ^ v,
                    };
                }
                n(acc as f64)
            }
            Lshift | Rshift => {
                let v = self.eval_num(&args[0])?.trunc().max(0.0) as u64;
                let s = (self.eval_num(&args[1])?.trunc().max(0.0) as u32).min(63);
                n(if b == Lshift { v.wrapping_shl(s) } else { v >> s } as f64)
            }
            Compl => {
                let v = self.eval_num(&args[0])?.trunc().max(0.0) as u64;
                n((!v & ((1u64 << 53) - 1)) as f64)
            }
            Isarray => {
                let r = matches!(&args[0], Expr::ArgName(v) if self.is_array_ref(*v));
                n(if r { 1.0 } else { 0.0 })
            }
        }
    }

    fn bi_split(&mut self, args: &[Expr]) -> R<Value> {
        let s = self.str_arg(args, 0)?;
        let arr = self.array_ref(&args[1])?;
        let mode = if args.len() > 2 {
            match &args[2] {
                Expr::Regex(_) => FsMode::Regex(self.regex_of(&args[2])?),
                e => {
                    let f = self.eval_bytes(e)?;
                    self.fs_mode(&f, false)?
                }
            }
        } else {
            let f = self.g[FS as usize].to_str(&self.convfmt);
            self.fs_mode(&f, false)?
        };
        let mut ranges = Vec::new();
        split_ranges(&s, &mode, &mut ranges);
        let seps = if args.len() > 3 { Some(self.array_ref(&args[3])?) } else { None };
        let mut k = Vec::new();
        {
            let mut a = arr.borrow_mut();
            a.clear();
            for (i, &(x, y)) in ranges.iter().enumerate() {
                a.set(key_int(&mut k, i + 1), Value::strnum(&s[x..y]));
            }
        }
        if let Some(sp) = seps {
            let mut sp = sp.borrow_mut();
            sp.clear();
            if matches!(mode, FsMode::Space) && !ranges.is_empty() {
                if ranges[0].0 > 0 {
                    sp.set(b"0", Value::str(&s[..ranges[0].0]));
                }
                let last = ranges[ranges.len() - 1].1;
                if last < s.len() {
                    sp.set(key_int(&mut k, ranges.len()), Value::str(&s[last..]));
                }
            }
            for i in 1..ranges.len() {
                sp.set(key_int(&mut k, i), Value::str(&s[ranges[i - 1].1..ranges[i].0]));
            }
        }
        Ok(Value::Num(ranges.len() as f64))
    }

    fn bi_sub(&mut self, args: &[Expr], global: bool) -> R<Value> {
        let re = self.regex_of(&args[0])?;
        let repl = self.str_arg(args, 1)?;
        let place = match args.get(2) {
            Some(e) => self.place_of(e)?,
            None => crate::interp::Place::Field(0),
        };
        if let crate::interp::Place::Field(i) = place {
            // The field exists from here on, also when nothing gets replaced.
            // (Asking for NF splits the line: not for $0.)
            if i > 0 && i > self.nf() {
                self.grow_nf(i);
            }
        }
        let target = self.place_get(&place).to_str(&self.convfmt);
        let (out, count) = substitute(&re, &target, if global { 0 } else { 1 }, |out, (a, b), _| expand_sub(out, &repl, &target[a..b]));
        if count > 0 {
            self.place_set(place, Value::Str(Rc::from(out)))?;
        }
        Ok(Value::Num(count as f64))
    }

    fn bi_gensub(&mut self, args: &[Expr]) -> R<Value> {
        let re = self.regex_of(&args[0])?;
        let repl = self.str_arg(args, 1)?;
        let how = self.eval(&args[2])?;
        let which = match &how {
            Value::Str(s) | Value::StrNum(s) if matches!(s.first(), Some(b'g') | Some(b'G')) => 0,
            v => {
                let x = v.to_num();
                if x >= 1.0 { x as usize } else { 1 }
            }
        };
        let target = if args.len() > 3 { self.str_arg(args, 3)? } else { self.rec_str() };
        let need_caps = repl.contains(&b'\\') && re.groups() > 0;
        let (out, count) = substitute(&re, &target, which, |out, (a, b), _| {
            if need_caps {
                let caps = re.captures_at(&target, a).filter(|c| c.first() == Some(&Some((a, b))));
                match caps {
                    Some(c) => expand_gensub(out, &repl, &target, &c),
                    None => expand_gensub(out, &repl, &target, &[Some((a, b))]),
                }
            } else {
                expand_gensub(out, &repl, &target, &[Some((a, b))]);
            }
        });
        if count == 0 {
            return Ok(Value::Str(target));
        }
        Ok(Value::Str(Rc::from(out)))
    }

    fn bi_match(&mut self, args: &[Expr]) -> R<Value> {
        let s = self.str_arg(args, 0)?;
        let re = self.regex_of(&args[1])?;
        let arr = if args.len() > 2 { Some(self.array_ref(&args[2])?) } else { None };
        let caps = if arr.is_some() { re.captures_at(&s, 0) } else { re.find_at(&s, 0).map(|m| vec![Some(m)]) };
        let e = enc(&s);
        let (rstart, rlength) = match &caps {
            Some(c) => match c.first() {
                Some(Some((a, b))) => {
                    let st = byte_to_char(&s, e, *a);
                    (st as f64 + 1.0, (byte_to_char(&s, e, *b) - st) as f64)
                }
                _ => (0.0, -1.0),
            },
            None => (0.0, -1.0),
        };
        if let Some(arr) = arr {
            let mut a = arr.borrow_mut();
            a.clear();
            if let Some(c) = &caps {
                let mut k = Vec::new();
                for (i, g) in c.iter().enumerate() {
                    if let Some((x, y)) = g {
                        a.set(key_int(&mut k, i), Value::strnum(&s[*x..*y]));
                        let st = byte_to_char(&s, e, *x);
                        let len = byte_to_char(&s, e, *y) - st;
                        let mut kk = Vec::new();
                        push_i64(&mut kk, i as i64);
                        kk.extend_from_slice(&self.subsep);
                        let base = kk.len();
                        kk.extend_from_slice(b"start");
                        a.set(&kk, Value::Num(st as f64 + 1.0));
                        kk.truncate(base);
                        kk.extend_from_slice(b"length");
                        a.set(&kk, Value::Num(len as f64));
                    }
                }
            }
        }
        self.g[RSTART as usize] = Value::Num(rstart);
        self.g[RLENGTH as usize] = Value::Num(rlength);
        Ok(Value::Num(rstart))
    }

    fn bi_asort(&mut self, args: &[Expr], by_index: bool) -> R<Value> {
        let src = self.array_ref(&args[0])?;
        let dest = if args.len() > 1 { self.array_ref(&args[1])? } else { src.clone() };
        let mut items: Vec<Value> = {
            let a = src.borrow();
            a.entries().into_iter().map(|(k, v)| if by_index { Value::Str(k) } else { v }).collect()
        };
        let rank = |v: &Value| match v {
            Value::Uninit => 0,
            Value::Num(_) => 1,
            Value::StrNum(s) if crate::value::looks_numeric(s).is_some() => 1,
            _ => 2,
        };
        let conv = self.convfmt.clone();
        items.sort_by(|x, y| {
            let (rx, ry) = (rank(x), rank(y));
            if by_index {
                return x.to_str(&conv).cmp(&y.to_str(&conv));
            }
            rx.cmp(&ry).then_with(|| {
                if rx == 1 { x.to_num().total_cmp(&y.to_num()) } else { x.to_str(&conv).cmp(&y.to_str(&conv)) }
            })
        });
        let n = items.len();
        let mut d = dest.borrow_mut();
        *d = Array::new();
        let mut k = Vec::new();
        for (i, v) in items.into_iter().enumerate() {
            d.set(key_int(&mut k, i + 1), v);
        }
        Ok(Value::Num(n as f64))
    }
}
