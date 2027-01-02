//! Shell arithmetic: C-like 64-bit integer expressions with assignment.

use std::cell::RefCell;
use std::rc::Rc;

/// Variable access needed by the evaluator.
pub trait ArithEnv {
    fn get_var(&mut self, name: &str, index: Option<&Index>) -> Option<String>;
    fn set_var(&mut self, name: &str, index: Option<&Index>, value: i64) -> Result<(), String>;
    /// The value when it is a plain number, else `get_var` has it.
    fn get_number(&mut self, _name: &str) -> Option<i64> {
        None
    }
    /// Give a plain variable a number. False: `set_var` has to.
    fn set_number(&mut self, _name: &str, _value: i64) -> bool {
        false
    }
    fn depth(&mut self) -> &mut u32;
    /// `name[...]` has a string for a key, not a number.
    fn is_assoc(&self, name: &str) -> bool;
    /// Expand the `$name` that is still in a subscript (`let 'n[$k]++'`).
    fn expand_index(&mut self, text: &str) -> Result<String, String>;
    /// `shopt -s assoc_expand_once`: a key is as it stands.
    fn expand_once(&self) -> bool {
        false
    }
    /// set -u: an unset variable is an error.
    fn nounset(&self) -> bool {
        false
    }
}

/// Where a variable's element is.
#[derive(Debug, Clone, PartialEq)]
pub enum Index {
    Num(i64),
    Key(String),
}

/// Around the key of an associative array that the expansion of the
/// expression already found: whatever it holds (quotes, `]`, `$`) is the key.
pub const KEY: char = '\u{2}';
pub const KEY_END: char = '\u{3}';

/// An expression in a message, without those marks.
fn shown(s: &str) -> String {
    s.replace([KEY, KEY_END], "")
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    /// `[...]` after the name of an associative array: its key.
    Key(String),
    /// `[...]` that has a `$` in it still.
    Raw(String),
    Num(i64),
    Ident(String),
    Op(Op),
    LParen,
    RParen,
    LBrack,
    RBrack,
    Question,
    Colon,
    Comma,
    /// Something that is no token: the message for whoever gets here.
    Bad(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Set,
    /// `+=` and its like.
    SetTo(Bin),
    Bin(Bin),
    And,
    Or,
    Inc,
    Dec,
    Not,
    Inv,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bin {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Pow,
    Shl,
    Shr,
    Lt,
    Gt,
    Le,
    Ge,
    Eq,
    Ne,
    And,
    Or,
    Xor,
}

/// The operator at the start of `b`, the longest there is, and its length.
fn operator(b: &[u8]) -> Option<(Op, usize)> {
    use Bin::*;
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    let set = |op: Bin, n: usize| if at(n) == b'=' { (Op::SetTo(op), n + 1) } else { (Op::Bin(op), n) };
    Some(match (at(0), at(1)) {
        (b'<', b'<') => set(Shl, 2),
        (b'>', b'>') => set(Shr, 2),
        (b'*', b'*') => set(Pow, 2),
        (b'<', b'=') => (Op::Bin(Le), 2),
        (b'>', b'=') => (Op::Bin(Ge), 2),
        (b'=', b'=') => (Op::Bin(Eq), 2),
        (b'!', b'=') => (Op::Bin(Ne), 2),
        (b'&', b'&') => (Op::And, 2),
        (b'|', b'|') => (Op::Or, 2),
        (b'+', b'+') => (Op::Inc, 2),
        (b'-', b'-') => (Op::Dec, 2),
        (b'<', _) => (Op::Bin(Lt), 1),
        (b'>', _) => (Op::Bin(Gt), 1),
        (b'+', _) => set(Add, 1),
        (b'-', _) => set(Sub, 1),
        (b'*', _) => set(Mul, 1),
        (b'/', _) => set(Div, 1),
        (b'%', _) => set(Rem, 1),
        (b'&', _) => set(And, 1),
        (b'^', _) => set(Xor, 1),
        (b'|', _) => set(Or, 1),
        (b'!', _) => (Op::Not, 1),
        (b'~', _) => (Op::Inv, 1),
        (b'=', _) => (Op::Set, 1),
        _ => return None,
    })
}

/// A plain decimal number, as most values and subscripts are: no parsing
/// needed. Not 010 (that is 8), and not 08 (an error).
pub fn decimal(s: &str) -> Option<i64> {
    let digits = s.strip_prefix('-').unwrap_or(s);
    if digits.len() > 1 && digits.starts_with('0') || !digits.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// 12, 0x1f, 017, 2#101. Too large a number wraps, as in bash.
fn parse_number(s: &str) -> Result<i64, &'static str> {
    let (mut base, digits, mut given) = match s.as_bytes() {
        [b'0', b'x' | b'X', ..] => (16, &s[2..], true),
        [b'0', _, ..] => (8, &s[1..], true),
        _ => (10, s, false),
    };
    let mut v: i64 = 0;
    for (i, c) in digits.bytes().enumerate() {
        let d = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'z' => c - b'a' + 10,
            b'A'..=b'Z' if base <= 36 => c - b'A' + 10,
            b'A'..=b'Z' => c - b'A' + 36,
            b'@' => 62,
            b'_' => 63,
            _ => {
                if given {
                    return Err("invalid number");
                }
                if !(2..=64).contains(&v) {
                    return Err("invalid arithmetic base");
                }
                if i + 1 == digits.len() {
                    return Err("invalid integer constant");
                }
                (base, v, given) = (v, 0, true);
                continue;
            }
        };
        if i64::from(d) >= base {
            return Err("value too great for base");
        }
        v = v.wrapping_mul(base).wrapping_add(i64::from(d));
    }
    Ok(v)
}

/// Tokens, and the byte offset where each starts. Works on the bytes: an
/// expression is evaluated for every `(( ))` and `$(( ))`, so no copies.
/// It stops at the first thing that is no token: that is only an error for
/// what comes after everything before it was evaluated.
fn lex<E: ArithEnv>(env: &E, s: &str) -> (Vec<Tok>, Vec<usize>) {
    let b = s.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    let mut starts = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        starts.push(i);
        if c.is_ascii_digit() {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'#' || b[i] == b'_' || b[i] == b'@') {
                i += 1;
            }
            match parse_number(&s[st..i]) {
                Ok(n) => out.push(Tok::Num(n)),
                Err(e) => {
                    out.push(Tok::Bad(format!("{}: {e} (error token is \"{}\")", shown(s[..i].trim_start()), &s[st..i])));
                    break;
                }
            }
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(Tok::Ident(s[st..i].to_string()));
            if i < b.len() && b[i] == b'[' {
                let name = &s[st..i];
                if let Some(rest) = s[i + 1..].strip_prefix(KEY) {
                    if let Some(end) = rest.find(KEY_END).filter(|&e| rest.as_bytes().get(e + 1) == Some(&b']')) {
                        starts.push(i);
                        out.push(Tok::Key(rest[..end].to_string()));
                        i += 1 + KEY.len_utf8() + end + KEY_END.len_utf8() + 1;
                        continue;
                    }
                }
                let Some(end) = closing(b, i) else {
                    starts.pop();
                    out.pop();
                    starts.push(st);
                    out.push(Tok::Bad(format!("{}: bad array subscript (error token is \"{}\")", shown(s.trim_start()), shown(&s[st..]))));
                    break;
                };
                if end == i + 1 {
                    starts.push(i);
                    out.push(Tok::Key(String::new()));
                    i = end + 1;
                } else {
                    let text = &s[i + 1..end];
                    let assoc = env.is_assoc(name);
                    let raw = text.contains(['$', '\'', '"', '\\']) && !(assoc && env.expand_once());
                    if raw || assoc {
                        starts.push(i);
                        out.push(if raw { Tok::Raw(text.to_string()) } else { Tok::Key(text.to_string()) });
                        i = end + 1;
                    }
                }
            }
            continue;
        }
        let single = match c {
            b'(' => Some(Tok::LParen),
            b')' => Some(Tok::RParen),
            b'[' => Some(Tok::LBrack),
            b']' => Some(Tok::RBrack),
            b'?' => Some(Tok::Question),
            b':' => Some(Tok::Colon),
            b',' => Some(Tok::Comma),
            _ => None,
        };
        if let Some(t) = single {
            out.push(t);
            i += 1;
            continue;
        }
        match operator(&b[i..]) {
            // Without a variable on either side: two signs.
            Some((op @ (Op::Inc | Op::Dec), _))
                if !matches!(out.last(), Some(Tok::Ident(_) | Tok::Key(_) | Tok::Raw(_) | Tok::RBrack))
                    && !b[i + 2..].iter().find(|c| !c.is_ascii_whitespace()).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_') =>
            {
                out.push(Tok::Op(Op::Bin(if op == Op::Inc { Bin::Add } else { Bin::Sub })));
                i += 1;
            }
            Some((op, n)) => {
                out.push(Tok::Op(op));
                i += n;
            }
            None => {
                // i is at an ASCII byte or a character's first byte.
                let what = match out.last() {
                    Some(Tok::Num(_) | Tok::Ident(_) | Tok::Key(_) | Tok::Raw(_)) => "invalid arithmetic operator",
                    _ => "operand expected",
                };
                out.push(Tok::Bad(format!("{}: syntax error: {what} (error token is \"{}\")", shown(s.trim_start()), shown(&s[i..]))));
                break;
            }
        }
    }
    (out, starts)
}

/// The `]` for the `[` at `at`.
fn closing(b: &[u8], at: usize) -> Option<usize> {
    let mut depth = 0;
    for (i, c) in b.iter().enumerate().skip(at) {
        match c {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// An expression taken apart.
struct Lexed {
    src: String,
    toks: Vec<Tok>,
    starts: Vec<usize>,
}

/// [`lex`], once for an expression that a loop evaluates again and again.
/// Not with a subscript, which depends on the kind of array, and not without
/// a name: `$i < 5` is another text each time.
fn lexed<E: ArithEnv>(env: &E, src: &str) -> Rc<Lexed> {
    const SLOTS: usize = 64;
    thread_local!(static SEEN: RefCell<[Option<Rc<Lexed>>; SLOTS]> = const { RefCell::new([const { None }; SLOTS]) });
    let new = || {
        let (toks, starts) = lex(env, src);
        Rc::new(Lexed { src: src.to_string(), toks, starts })
    };
    let b = src.as_bytes();
    if b.len() > 200 || b.contains(&b'[') || !b.iter().any(|c| c.is_ascii_alphabetic()) {
        return new();
    }
    let h = b.iter().fold(b.len() as u32, |h, &c| h.wrapping_mul(16777619) ^ u32::from(c));
    let slot = (h ^ h >> 15) as usize % SLOTS;
    SEEN.with(|s| {
        if let Some(l) = s.borrow()[slot].as_ref().filter(|l| l.src == src) {
            return l.clone();
        }
        let l = new();
        s.borrow_mut()[slot] = Some(l.clone());
        l
    })
}

struct P<'a, E: ArithEnv> {
    toks: &'a [Tok],
    starts: &'a [usize],
    pos: usize,
    env: &'a mut E,
    src: &'a str,
}

/// An lvalue or rvalue.
enum V<'a> {
    Var(&'a str, Option<Index>),
}

impl<'a, E: ArithEnv> P<'a, E> {
    #[inline]
    fn peek(&self) -> Option<&'a Tok> {
        self.toks.get(self.pos)
    }
    fn err<T>(&self, msg: &str) -> Result<T, String> {
        if let Some(Tok::Bad(m)) = self.peek() {
            return Err(m.clone());
        }
        Err(format!("{}: {msg}", shown(self.src.trim_start())))
    }
    /// The error token: the next one, or the last (a name with its subscript
    /// is one).
    fn current(&self) -> usize {
        let mut at = self.pos.min(self.toks.len().saturating_sub(1));
        if at < self.pos {
            let mut depth = 0;
            while at > 0 {
                match self.toks[at] {
                    Tok::RBrack => depth += 1,
                    Tok::LBrack => depth -= 1,
                    Tok::Key(_) | Tok::Raw(_) if depth == 0 => {
                        at -= 1;
                        break;
                    }
                    _ => {}
                }
                if depth == 0 {
                    break;
                }
                at -= 1;
            }
            if at > 0 && matches!(self.toks[at], Tok::LBrack) {
                at -= 1;
            }
        }
        at
    }
    fn token<T>(&self, msg: &str) -> Result<T, String> {
        self.err(&format!("{msg} (error token is \"{}\")", self.rest(self.current())))
    }
    /// A token where none fits. It has been read, and a variable's value
    /// (which may be the first error) with it.
    fn stray<T>(&mut self, msg: &str) -> Result<T, String> {
        let at = self.pos;
        if matches!(self.peek(), Some(Tok::Ident(_))) {
            let v = self.primary_lvalue(true)?;
            if !matches!(self.peek(), Some(Tok::Op(Op::Set))) {
                self.val(&v, true)?;
            }
            self.pos = at;
        }
        self.token(msg)
    }
    fn failed(&self, e: &str, rhs: usize) -> String {
        let at = if e.starts_with("division") { rhs } else { self.current() };
        format!("{}: {e} (error token is \"{}\")", shown(self.src.trim_start()), self.rest(at))
    }
    /// The expression from token `i` on: bash's "error token".
    fn rest(&self, i: usize) -> String {
        match self.starts.get(i) {
            Some(&st) => shown(&self.src[st..]),
            None => String::new(),
        }
    }
    fn val(&mut self, v: &V<'a>, live: bool) -> Result<i64, String> {
        match v {
            V::Var(..) => {
                if !live {
                    return Ok(0);
                }
                // (The next token was read already; what is assigned to
                // isn't looked at.)
                if matches!(self.peek(), Some(Tok::Op(Op::Set))) {
                    return Ok(0);
                }
                self.value(v)
            }
        }
    }
    fn value(&mut self, v: &V<'a>) -> Result<i64, String> {
        match v {
            V::Var(name, idx) => {
                if let Some(Tok::Bad(m)) = self.peek() {
                    return Err(m.clone());
                }
                if idx.is_none() {
                    if let Some(n) = self.env.get_number(name) {
                        return Ok(n);
                    }
                }
                let Some(s) = self.env.get_var(name, idx.as_ref()) else {
                    if self.env.nounset() {
                        return Err(format!("{name}: unbound variable"));
                    }
                    return Ok(0);
                };
                let t = s.trim();
                if t.is_empty() {
                    return Ok(0);
                }
                let whole = s.trim_start();
                if let Some(n) = decimal(t) {
                    return Ok(n);
                }
                let d = self.env.depth();
                if *d >= 1023 || qcore::stack_low() {
                    return Err(format!("{whole}: expression recursion level exceeded (error token is \"{whole}\")"));
                }
                *d += 1;
                let r = eval(self.env, whole);
                *self.env.depth() -= 1;
                r
            }
        }
    }
    fn assign(&mut self, v: &V<'a>, n: i64, live: bool) -> Result<i64, String> {
        match v {
            V::Var(name, idx) => {
                if live && !(idx.is_none() && self.env.set_number(name, n)) {
                    self.env.set_var(name, idx.as_ref(), n)?;
                }
                Ok(n)
            }
        }
    }

    fn comma(&mut self, live: bool) -> Result<i64, String> {
        let mut v = self.assign_expr(live)?;
        while matches!(self.peek(), Some(Tok::Comma)) {
            self.pos += 1;
            v = self.assign_expr(live)?;
        }
        Ok(v)
    }

    fn assign_expr(&mut self, live: bool) -> Result<i64, String> {
        // Try lvalue followed by assignment op.
        if let Some(Tok::Ident(_)) = self.peek() {
            let start = self.pos;
            // (Its subscript must count only once: a[i++].)
            let plain = !matches!(self.toks.get(start + 1), Some(Tok::LBrack | Tok::Raw(_)));
            let mut lv = self.primary_lvalue(live && plain)?;
            if let Some(Tok::Op(op @ (Op::Set | Op::SetTo(_)))) = self.peek() {
                {
                    // a[n] = ++n: the subscript comes last (bash).
                    if live && !plain && *op == Op::Set {
                        self.pos += 1;
                        let rhs = self.assign_expr(live)?;
                        let end = std::mem::replace(&mut self.pos, start);
                        lv = self.primary_lvalue(live)?;
                        self.pos = end;
                        return self.assign(&lv, rhs, live);
                    }
                    if live && !plain {
                        self.pos = start;
                        lv = self.primary_lvalue(live)?;
                    }
                    self.pos += 1;
                    // (i -= i-- has the i from before.)
                    let cur = if *op == Op::Set { 0 } else { self.val(&lv, live)? };
                    let rhs = self.assign_expr(live)?;
                    let n = match op {
                        Op::SetTo(op) if live => binop(*op, cur, rhs).map_err(|e| self.failed(e, self.current()))?,
                        Op::SetTo(_) => 0,
                        _ => rhs,
                    };
                    return self.assign(&lv, n, live);
                }
            }
            self.pos = start;
        }
        let v = self.ternary(live)?;
        if matches!(self.peek(), Some(Tok::Op(Op::Set | Op::SetTo(_)))) {
            return self.token("attempted assignment to non-variable");
        }
        Ok(v)
    }

    fn ternary(&mut self, live: bool) -> Result<i64, String> {
        let c = self.binary(0, live)?;
        if matches!(self.peek(), Some(Tok::Question)) {
            self.pos += 1;
            if matches!(self.peek(), None | Some(Tok::Colon)) {
                return self.token("expression expected");
            }
            let a = self.comma(live && c != 0)?;
            if !matches!(self.peek(), Some(Tok::Colon)) {
                return self.stray("`:' expected for conditional expression");
            }
            self.pos += 1;
            if self.peek().is_none() {
                return self.token("expression expected");
            }
            let b = self.ternary(live && c == 0)?;
            return Ok(if c != 0 { a } else { b });
        }
        Ok(c)
    }

    fn binary(&mut self, min_prec: u8, live: bool) -> Result<i64, String> {
        let mut lhs = self.unary(live)?;
        loop {
            let Some(&Tok::Op(op)) = self.peek() else { break };
            let prec = match op {
                Op::Or => 1,
                Op::And => 2,
                Op::Bin(b) => prec(b),
                _ => break,
            };
            if prec < min_prec {
                break;
            }
            self.pos += 1;
            let op = match op {
                Op::Bin(b) => b,
                Op::And => {
                    let rhs = self.binary(prec + 1, live && lhs != 0)?;
                    lhs = (lhs != 0 && rhs != 0) as i64;
                    continue;
                }
                _ => {
                    let rhs = self.binary(prec + 1, live && lhs == 0)?;
                    lhs = (lhs != 0 || rhs != 0) as i64;
                    continue;
                }
            };
            let next = if op == Bin::Pow { prec } else { prec + 1 };
            let at = self.pos;
            let rhs = self.binary(next, live)?;
            lhs = if live { binop(op, lhs, rhs).map_err(|e| self.failed(e, at))? } else { 0 };
        }
        Ok(lhs)
    }

    fn unary(&mut self, live: bool) -> Result<i64, String> {
        match self.peek() {
            Some(Tok::Op(Op::Not)) => {
                self.pos += 1;
                Ok((self.unary(live)? == 0) as i64)
            }
            Some(Tok::Op(Op::Inv)) => {
                self.pos += 1;
                Ok(!self.unary(live)?)
            }
            Some(Tok::Op(Op::Bin(Bin::Sub))) => {
                self.pos += 1;
                Ok(self.unary(live)?.wrapping_neg())
            }
            Some(Tok::Op(Op::Bin(Bin::Add))) => {
                self.pos += 1;
                self.unary(live)
            }
            Some(Tok::Op(op @ (Op::Inc | Op::Dec))) => {
                self.pos += 1;
                let lv = self.primary_lvalue(live)?;
                let cur = if live { self.value(&lv)? } else { 0 };
                let n = if *op == Op::Inc { cur.wrapping_add(1) } else { cur.wrapping_sub(1) };
                self.assign(&lv, n, live)
            }
            _ => self.postfix(live),
        }
    }

    fn postfix(&mut self, live: bool) -> Result<i64, String> {
        if let Some(Tok::Ident(_)) = self.peek() {
            let lv = self.primary_lvalue(live)?;
            if let Some(Tok::Op(op @ (Op::Inc | Op::Dec))) = self.peek() {
                self.pos += 1;
                let cur = if live { self.value(&lv)? } else { 0 };
                let n = if *op == Op::Inc { cur.wrapping_add(1) } else { cur.wrapping_sub(1) };
                self.assign(&lv, n, live)?;
                return Ok(cur);
            }
            return self.val(&lv, live);
        }
        self.primary(live)
    }

    fn primary_lvalue(&mut self, live: bool) -> Result<V<'a>, String> {
        match self.peek() {
            Some(Tok::Ident(name)) => {
                self.pos += 1;
                if matches!(self.peek(), Some(Tok::LBrack)) {
                    self.pos += 1;
                    // (Nothing but blanks is 0.)
                    let idx = if matches!(self.peek(), Some(Tok::RBrack)) { 0 } else { self.comma(live)? };
                    if !matches!(self.peek(), Some(Tok::RBrack)) {
                        return self.err("syntax error: `]' expected");
                    }
                    self.pos += 1;
                    return Ok(V::Var(name, Some(Index::Num(idx))));
                }
                let index = match self.peek() {
                    Some(Tok::Key(k)) if k.is_empty() || self.env.is_assoc(name) => Index::Key(k.clone()),
                    Some(Tok::Key(_)) if !live => Index::Num(0),
                    Some(Tok::Key(k)) => Index::Num(eval(self.env, k)?),
                    Some(Tok::Raw(_)) if !live => Index::Num(0),
                    Some(Tok::Raw(t)) => {
                        let text = self.env.expand_index(t)?;
                        if self.env.is_assoc(name) { Index::Key(text) } else { Index::Num(eval(self.env, &text)?) }
                    }
                    _ => return Ok(V::Var(name, None)),
                };
                self.pos += 1;
                Ok(V::Var(name, Some(index)))
            }
            _ => self.err("syntax error: operand expected"),
        }
    }

    fn primary(&mut self, live: bool) -> Result<i64, String> {
        match self.peek() {
            Some(Tok::Num(n)) => {
                self.pos += 1;
                Ok(*n)
            }
            Some(Tok::LParen) => {
                self.pos += 1;
                let v = self.comma(live)?;
                if !matches!(self.peek(), Some(Tok::RParen)) {
                    return self.stray("missing `)'");
                }
                self.pos += 1;
                Ok(v)
            }
            Some(Tok::Ident(_)) => {
                let lv = self.primary_lvalue(live)?;
                self.val(&lv, live)
            }
            _ => self.token("syntax error: operand expected"),
        }
    }
}

fn prec(op: Bin) -> u8 {
    match op {
        Bin::Or => 3,
        Bin::Xor => 4,
        Bin::And => 5,
        Bin::Eq | Bin::Ne => 6,
        Bin::Lt | Bin::Gt | Bin::Le | Bin::Ge => 7,
        Bin::Shl | Bin::Shr => 8,
        Bin::Add | Bin::Sub => 9,
        Bin::Mul | Bin::Div | Bin::Rem => 10,
        Bin::Pow => 11,
    }
}

fn binop(op: Bin, a: i64, b: i64) -> Result<i64, &'static str> {
    Ok(match op {
        Bin::Add => a.wrapping_add(b),
        Bin::Sub => a.wrapping_sub(b),
        Bin::Mul => a.wrapping_mul(b),
        Bin::Div | Bin::Rem if b == 0 => return Err("division by 0"),
        Bin::Div => a.wrapping_div(b),
        Bin::Rem => a.wrapping_rem(b),
        Bin::Pow if b < 0 => return Err("exponent less than 0"),
        Bin::Pow => a.wrapping_pow(b.min(u32::MAX as i64) as u32),
        Bin::Shl => a.wrapping_shl(b as u32),
        Bin::Shr => a.wrapping_shr(b as u32),
        Bin::Lt => (a < b) as i64,
        Bin::Gt => (a > b) as i64,
        Bin::Le => (a <= b) as i64,
        Bin::Ge => (a >= b) as i64,
        Bin::Eq => (a == b) as i64,
        Bin::Ne => (a != b) as i64,
        Bin::And => a & b,
        Bin::Or => a | b,
        Bin::Xor => a ^ b,
    })
}

/// Evaluate an (already parameter-expanded) arithmetic expression.
pub fn eval<E: ArithEnv>(env: &mut E, src: &str) -> Result<i64, String> {
    let l = lexed(env, src);
    if l.toks.is_empty() {
        return Ok(0);
    }
    let mut p = P { toks: &l.toks, starts: &l.starts, pos: 0, env, src };
    let v = p.comma(true)?;
    if p.pos < p.toks.len() {
        return p.stray("syntax error in expression");
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct E(HashMap<String, String>, u32);
    impl ArithEnv for E {
        fn get_var(&mut self, n: &str, _i: Option<&Index>) -> Option<String> {
            self.0.get(n).cloned()
        }
        fn is_assoc(&self, _n: &str) -> bool {
            false
        }
        fn expand_index(&mut self, t: &str) -> Result<String, String> {
            Ok(t.into())
        }
        fn set_var(&mut self, n: &str, _i: Option<&Index>, v: i64) -> Result<(), String> {
            self.0.insert(n.into(), v.to_string());
            Ok(())
        }
        fn depth(&mut self) -> &mut u32 {
            &mut self.1
        }
    }

    #[test]
    fn arith() {
        let mut e = E(HashMap::new(), 0);
        assert_eq!(eval(&mut e, "1 + 2 * 3").unwrap(), 7);
        assert_eq!(eval(&mut e, "(1 + 2) * 3").unwrap(), 9);
        assert_eq!(eval(&mut e, "2 ** 3 ** 2").unwrap(), 512);
        assert_eq!(eval(&mut e, "x = 5, x += 2, x").unwrap(), 7);
        assert_eq!(eval(&mut e, "x++").unwrap(), 7);
        assert_eq!(eval(&mut e, "x").unwrap(), 8);
        assert_eq!(eval(&mut e, "--x").unwrap(), 7);
        assert_eq!(eval(&mut e, "0x10 + 010 + 2#11").unwrap(), 27);
        assert_eq!(eval(&mut e, "1 ? 2 : 3").unwrap(), 2);
        assert_eq!(eval(&mut e, "0 && (y = 1)").unwrap(), 0);
        assert!(e.0.get("y").is_none());
        assert_eq!(eval(&mut e, "-3 / 2").unwrap(), -1);
        assert_eq!(eval(&mut e, "7 % 3 == 1 && !0").unwrap(), 1);
        assert!(eval(&mut e, "1 / 0").is_err());
        e.0.insert("z".into(), "x + 1".into());
        assert_eq!(eval(&mut e, "z * 2").unwrap(), 16);
        assert_eq!(eval(&mut e, "1 << 4 | 1").unwrap(), 17);
    }
}
