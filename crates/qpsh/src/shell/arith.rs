//! Shell arithmetic: C-like 64-bit integer expressions with assignment.

/// Variable access needed by the evaluator.
pub trait ArithEnv {
    fn get_var(&mut self, name: &str, index: Option<i64>) -> Option<String>;
    fn set_var(&mut self, name: &str, index: Option<i64>, value: i64) -> Result<(), String>;
    fn depth(&mut self) -> &mut u32;
    /// set -u: an unset variable is an error.
    fn nounset(&self) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(i64),
    Ident(String),
    Op(&'static str),
    LParen,
    RParen,
    LBrack,
    RBrack,
    Question,
    Colon,
    Comma,
}

const OPS: &[&str] = &[
    "<<=", ">>=", "**=", "**", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "+=", "-=", "*=", "/=", "%=", "&=", "^=",
    "|=", "++", "--", "+", "-", "*", "/", "%", "<", ">", "&", "|", "^", "!", "~", "=",
];

fn parse_number(s: &str) -> Result<i64, String> {
    let bad = || format!("{s}: value too great for base (error token is \"{s}\")");
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u64::from_str_radix(h, 16).map(|v| v as i64).map_err(|_| bad());
    }
    if let Some(i) = s.find('#') {
        let base: u32 = s[..i].parse().map_err(|_| bad())?;
        if !(2..=64).contains(&base) {
            return Err(format!("{s}: invalid arithmetic base"));
        }
        let mut v: i64 = 0;
        for c in s[i + 1..].chars() {
            let d = match c {
                '0'..='9' => c as u32 - '0' as u32,
                'a'..='z' => c as u32 - 'a' as u32 + 10,
                'A'..='Z' => {
                    if base <= 36 {
                        c as u32 - 'A' as u32 + 10
                    } else {
                        c as u32 - 'A' as u32 + 36
                    }
                }
                '@' => 62,
                '_' => 63,
                _ => return Err(bad()),
            };
            if d >= base {
                return Err(bad());
            }
            v = v.wrapping_mul(base as i64).wrapping_add(d as i64);
        }
        return Ok(v);
    }
    if s.len() > 1 && s.starts_with('0') {
        return i64::from_str_radix(&s[1..], 8).map_err(|_| bad());
    }
    s.parse::<i64>().or_else(|_| s.parse::<u64>().map(|v| v as i64)).map_err(|_| bad())
}

/// Tokens, and the byte offset where each starts. Works on the bytes: an
/// expression is evaluated for every `(( ))` and `$(( ))`, so no copies.
fn lex(s: &str) -> Result<(Vec<Tok>, Vec<usize>), String> {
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
            out.push(Tok::Num(parse_number(&s[st..i])?));
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(Tok::Ident(s[st..i].to_string()));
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
        match OPS.iter().find(|op| b[i..].starts_with(op.as_bytes())) {
            Some(op) => {
                out.push(Tok::Op(op));
                i += op.len();
            }
            None => {
                // i is at an ASCII byte or a character's first byte.
                let tail = &s[i..];
                return Err(format!("syntax error: invalid arithmetic operator (error token is \"{tail}\")"));
            }
        }
    }
    Ok((out, starts))
}

struct P<'a, E: ArithEnv> {
    toks: Vec<Tok>,
    starts: Vec<usize>,
    pos: usize,
    env: &'a mut E,
    src: &'a str,
}

/// An lvalue or rvalue.
#[derive(Clone)]
enum V {
    Var(String, Option<i64>),
}

impl<'a, E: ArithEnv> P<'a, E> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }
    fn err<T>(&self, msg: &str) -> Result<T, String> {
        Err(format!("{}: {msg}", self.src.trim()))
    }
    /// The expression from token `i` on: bash's "error token".
    fn rest(&self, i: usize) -> String {
        match self.starts.get(i) {
            Some(&st) => self.src[st..].to_string(),
            None => String::new(),
        }
    }
    fn val(&mut self, v: &V, live: bool) -> Result<i64, String> {
        match v {
            V::Var(name, idx) => {
                if !live {
                    return Ok(0);
                }
                let Some(s) = self.env.get_var(name, *idx) else {
                    if self.env.nounset() {
                        return Err(format!("{name}: unbound variable"));
                    }
                    return Ok(0);
                };
                let t = s.trim();
                if t.is_empty() {
                    return Ok(0);
                }
                if let Ok(n) = t.parse::<i64>() {
                    return Ok(n);
                }
                let d = self.env.depth();
                if *d > 64 {
                    return Err(format!("{name}: expression recursion level exceeded"));
                }
                *d += 1;
                let r = eval(self.env, t);
                *self.env.depth() -= 1;
                r
            }
        }
    }
    fn assign(&mut self, v: &V, n: i64, live: bool) -> Result<i64, String> {
        match v {
            V::Var(name, idx) => {
                if live {
                    self.env.set_var(name, *idx, n)?;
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
        let start = self.pos;
        // Try lvalue followed by assignment op.
        if let Some(Tok::Ident(_)) = self.peek() {
            let lv = self.primary_lvalue(live)?;
            if let Some(Tok::Op(op)) = self.peek().cloned() {
                if matches!(op, "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "<<=" | ">>=" | "&=" | "^=" | "|=" | "**=") {
                    self.pos += 1;
                    let rhs = self.assign_expr(live)?;
                    let n = if op == "=" {
                        rhs
                    } else {
                        let cur = self.val(&lv, live)?;
                        binop(&op[..op.len() - 1], cur, rhs).map_err(|e| format!("{}: {e}", self.src.trim()))?
                    };
                    return self.assign(&lv, n, live);
                }
            }
            self.pos = start;
        }
        self.ternary(live)
    }

    fn ternary(&mut self, live: bool) -> Result<i64, String> {
        let c = self.binary(0, live)?;
        if matches!(self.peek(), Some(Tok::Question)) {
            self.pos += 1;
            let a = self.assign_expr(live && c != 0)?;
            if !matches!(self.peek(), Some(Tok::Colon)) {
                return self.err("syntax error: `:' expected for conditional expression");
            }
            self.pos += 1;
            let b = self.assign_expr(live && c == 0)?;
            return Ok(if c != 0 { a } else { b });
        }
        Ok(c)
    }

    fn binary(&mut self, min_prec: u8, live: bool) -> Result<i64, String> {
        let mut lhs = self.unary(live)?;
        loop {
            let op = match self.peek() {
                Some(Tok::Op(o)) => *o,
                _ => break,
            };
            let prec = match prec(op) {
                Some(p) => p,
                None => break,
            };
            if prec < min_prec {
                break;
            }
            self.pos += 1;
            if op == "&&" {
                let rhs = self.binary(prec + 1, live && lhs != 0)?;
                lhs = (lhs != 0 && rhs != 0) as i64;
                continue;
            }
            if op == "||" {
                let rhs = self.binary(prec + 1, live && lhs == 0)?;
                lhs = (lhs != 0 || rhs != 0) as i64;
                continue;
            }
            let next = if op == "**" { prec } else { prec + 1 };
            let rhs = self.binary(next, live)?;
            lhs = if live { binop(op, lhs, rhs).map_err(|e| format!("{}: {e}", self.src.trim()))? } else { 0 };
        }
        Ok(lhs)
    }

    fn unary(&mut self, live: bool) -> Result<i64, String> {
        match self.peek().cloned() {
            Some(Tok::Op("!")) => {
                self.pos += 1;
                Ok((self.unary(live)? == 0) as i64)
            }
            Some(Tok::Op("~")) => {
                self.pos += 1;
                Ok(!self.unary(live)?)
            }
            Some(Tok::Op("-")) => {
                self.pos += 1;
                Ok(self.unary(live)?.wrapping_neg())
            }
            Some(Tok::Op("+")) => {
                self.pos += 1;
                self.unary(live)
            }
            Some(Tok::Op(op @ ("++" | "--"))) => {
                self.pos += 1;
                let lv = self.primary_lvalue(live)?;
                let cur = self.val(&lv, live)?;
                let n = if op == "++" { cur.wrapping_add(1) } else { cur.wrapping_sub(1) };
                self.assign(&lv, n, live)
            }
            _ => self.postfix(live),
        }
    }

    fn postfix(&mut self, live: bool) -> Result<i64, String> {
        if let Some(Tok::Ident(_)) = self.peek() {
            let lv = self.primary_lvalue(live)?;
            if let Some(Tok::Op(op @ ("++" | "--"))) = self.peek().cloned() {
                self.pos += 1;
                let cur = self.val(&lv, live)?;
                let n = if op == "++" { cur.wrapping_add(1) } else { cur.wrapping_sub(1) };
                self.assign(&lv, n, live)?;
                return Ok(cur);
            }
            return self.val(&lv, live);
        }
        self.primary(live)
    }

    fn primary_lvalue(&mut self, live: bool) -> Result<V, String> {
        match self.peek().cloned() {
            Some(Tok::Ident(name)) => {
                self.pos += 1;
                if matches!(self.peek(), Some(Tok::LBrack)) {
                    self.pos += 1;
                    let idx = self.comma(live)?;
                    if !matches!(self.peek(), Some(Tok::RBrack)) {
                        return self.err("syntax error: `]' expected");
                    }
                    self.pos += 1;
                    return Ok(V::Var(name, Some(idx)));
                }
                Ok(V::Var(name, None))
            }
            _ => self.err("syntax error: operand expected"),
        }
    }

    fn primary(&mut self, live: bool) -> Result<i64, String> {
        match self.peek().cloned() {
            Some(Tok::Num(n)) => {
                self.pos += 1;
                Ok(n)
            }
            Some(Tok::LParen) => {
                self.pos += 1;
                let v = self.comma(live)?;
                if !matches!(self.peek(), Some(Tok::RParen)) {
                    return self.err("syntax error: `)' expected");
                }
                self.pos += 1;
                Ok(v)
            }
            Some(Tok::Ident(_)) => {
                let lv = self.primary_lvalue(live)?;
                self.val(&lv, live)
            }
            None => self.err("syntax error: operand expected (error token is \"\")"),
            Some(_) => self.err(&format!("syntax error: operand expected (error token is \"{}\")", self.rest(self.pos))),
        }
    }
}

fn prec(op: &str) -> Option<u8> {
    Some(match op {
        "||" => 1,
        "&&" => 2,
        "|" => 3,
        "^" => 4,
        "&" => 5,
        "==" | "!=" => 6,
        "<" | ">" | "<=" | ">=" => 7,
        "<<" | ">>" => 8,
        "+" | "-" => 9,
        "*" | "/" | "%" => 10,
        "**" => 11,
        _ => return None,
    })
}

fn binop(op: &str, a: i64, b: i64) -> Result<i64, String> {
    Ok(match op {
        "+" => a.wrapping_add(b),
        "-" => a.wrapping_sub(b),
        "*" => a.wrapping_mul(b),
        "/" => {
            if b == 0 {
                return Err("division by 0 (error token is \"0\")".into());
            }
            a.wrapping_div(b)
        }
        "%" => {
            if b == 0 {
                return Err("division by 0 (error token is \"0\")".into());
            }
            a.wrapping_rem(b)
        }
        "**" => {
            if b < 0 {
                return Err("exponent less than 0".into());
            }
            a.wrapping_pow(b.min(u32::MAX as i64) as u32)
        }
        "<<" => a.wrapping_shl(b as u32),
        ">>" => a.wrapping_shr(b as u32),
        "<" => (a < b) as i64,
        ">" => (a > b) as i64,
        "<=" => (a <= b) as i64,
        ">=" => (a >= b) as i64,
        "==" => (a == b) as i64,
        "!=" => (a != b) as i64,
        "&" => a & b,
        "|" => a | b,
        "^" => a ^ b,
        _ => return Err(format!("unknown operator {op}")),
    })
}

/// Evaluate an (already parameter-expanded) arithmetic expression.
pub fn eval<E: ArithEnv>(env: &mut E, src: &str) -> Result<i64, String> {
    let (toks, starts) = lex(src)?;
    if toks.is_empty() {
        return Ok(0);
    }
    let mut p = P { toks, starts, pos: 0, env, src };
    let v = p.comma(true)?;
    if p.pos < p.toks.len() {
        let t = p.rest(p.pos);
        return p.err(&format!("syntax error in expression (error token is \"{t}\")"));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct E(HashMap<String, String>, u32);
    impl ArithEnv for E {
        fn get_var(&mut self, n: &str, _i: Option<i64>) -> Option<String> {
            self.0.get(n).cloned()
        }
        fn set_var(&mut self, n: &str, _i: Option<i64>, v: i64) -> Result<(), String> {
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
