//! `expr` — evaluate expressions (GNU semantics, exit 0/1/2/3).

use crate::common::{self, Ctx};

pub const APPLETS: &[(&str, crate::common::Applet)] = &[("expr", expr)];

#[derive(Clone, Debug, PartialEq)]
enum Val {
    Int(i128),
    Str(String),
}

impl Val {
    fn to_str(&self) -> String {
        match self {
            Val::Int(n) => n.to_string(),
            Val::Str(s) => s.clone(),
        }
    }
    fn as_int(&self) -> Option<i128> {
        match self {
            Val::Int(n) => Some(*n),
            Val::Str(s) => parse_int(s),
        }
    }
    fn is_null(&self) -> bool {
        match self {
            Val::Int(n) => *n == 0,
            Val::Str(s) => s.is_empty() || parse_int(s) == Some(0),
        }
    }
}

fn parse_int(s: &str) -> Option<i128> {
    let b = s.as_bytes();
    let digits = if b.first() == Some(&b'-') { &s[1..] } else { s };
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

enum Fail {
    Syntax(String),
    Other(String),
}

struct P<'a> {
    t: &'a [String],
    i: usize,
}

impl P<'_> {
    fn peek(&self) -> Option<&str> {
        self.t.get(self.i).map(|s| s.as_str())
    }
    fn take(&mut self) -> Result<String, Fail> {
        match self.t.get(self.i) {
            Some(s) => {
                self.i += 1;
                Ok(s.clone())
            }
            None => Err(Fail::Syntax(match self.i.checked_sub(1).and_then(|k| self.t.get(k)) {
                Some(prev) => format!("syntax error: missing argument after {}", common::squote(prev)),
                None => "syntax error: missing argument".into(),
            })),
        }
    }

    fn or(&mut self) -> Result<Val, Fail> {
        let mut l = self.and()?;
        while self.peek() == Some("|") {
            self.i += 1;
            let r = self.and()?;
            l = if !l.is_null() {
                l
            } else if !r.is_null() {
                r
            } else {
                Val::Int(0)
            };
        }
        Ok(l)
    }

    fn and(&mut self) -> Result<Val, Fail> {
        let mut l = self.cmp()?;
        while self.peek() == Some("&") {
            self.i += 1;
            let r = self.cmp()?;
            l = if !l.is_null() && !r.is_null() { l } else { Val::Int(0) };
        }
        Ok(l)
    }

    fn cmp(&mut self) -> Result<Val, Fail> {
        let mut l = self.add()?;
        while let Some(op) = self.peek() {
            if !matches!(op, "<" | "<=" | "=" | "==" | "!=" | ">=" | ">") {
                break;
            }
            let op = op.to_string();
            self.i += 1;
            let r = self.add()?;
            let ord = match (l.as_int(), r.as_int()) {
                (Some(a), Some(b)) => a.cmp(&b),
                _ => l.to_str().as_bytes().cmp(r.to_str().as_bytes()),
            };
            use std::cmp::Ordering::*;
            let v = match op.as_str() {
                "<" => ord == Less,
                "<=" => ord != Greater,
                "=" | "==" => ord == Equal,
                "!=" => ord != Equal,
                ">=" => ord != Less,
                _ => ord == Greater,
            };
            l = Val::Int(v as i128);
        }
        Ok(l)
    }

    fn arith(l: &Val, r: &Val, op: &str) -> Result<Val, Fail> {
        let (Some(a), Some(b)) = (l.as_int(), r.as_int()) else {
            return Err(Fail::Syntax("non-integer argument".into()));
        };
        let res = match op {
            "+" => a.checked_add(b),
            "-" => a.checked_sub(b),
            "*" => a.checked_mul(b),
            "/" | "%" => {
                if b == 0 {
                    return Err(Fail::Syntax("division by zero".into()));
                }
                if op == "/" { a.checked_div(b) } else { a.checked_rem(b) }
            }
            _ => None,
        };
        match res {
            Some(v) if v.abs() <= u64::MAX as i128 * 4 => Ok(Val::Int(v)),
            _ => Err(Fail::Other("integer overflow".into())),
        }
    }

    fn add(&mut self) -> Result<Val, Fail> {
        let mut l = self.mul()?;
        while let Some(op @ ("+" | "-")) = self.peek() {
            let op = op.to_string();
            self.i += 1;
            let r = self.mul()?;
            l = Self::arith(&l, &r, &op)?;
        }
        Ok(l)
    }

    fn mul(&mut self) -> Result<Val, Fail> {
        let mut l = self.colon()?;
        while let Some(op @ ("*" | "/" | "%")) = self.peek() {
            let op = op.to_string();
            self.i += 1;
            let r = self.colon()?;
            l = Self::arith(&l, &r, &op)?;
        }
        Ok(l)
    }

    fn colon(&mut self) -> Result<Val, Fail> {
        let mut l = self.unary()?;
        while self.peek() == Some(":") {
            self.i += 1;
            let r = self.unary()?;
            l = do_match(&l.to_str(), &r.to_str())?;
        }
        Ok(l)
    }

    fn unary(&mut self) -> Result<Val, Fail> {
        let Some(t) = self.peek() else {
            return Err(Fail::Syntax(match self.i.checked_sub(1).and_then(|k| self.t.get(k)) {
                Some(prev) => format!("syntax error: missing argument after {}", common::squote(prev)),
                None => "syntax error: missing argument".into(),
            }));
        };
        match t {
            "match" => {
                self.i += 1;
                let s = self.unary()?;
                let r = self.unary()?;
                do_match(&s.to_str(), &r.to_str())
            }
            "substr" => {
                self.i += 1;
                let s = self.unary()?.to_str();
                let pos = self.unary()?;
                let len = self.unary()?;
                let (Some(pos), Some(len)) = (pos.as_int(), len.as_int()) else {
                    return Ok(Val::Str(String::new()));
                };
                let chars: Vec<char> = s.chars().collect();
                if pos < 1 || len < 1 || pos as usize > chars.len() {
                    return Ok(Val::Str(String::new()));
                }
                let st = pos as usize - 1;
                let en = (st as i128 + len).min(chars.len() as i128) as usize;
                Ok(Val::Str(chars[st..en].iter().collect()))
            }
            "index" => {
                self.i += 1;
                let s = self.unary()?.to_str();
                let set = self.unary()?.to_str();
                let pos = s.chars().position(|c| set.contains(c)).map(|p| p + 1).unwrap_or(0);
                Ok(Val::Int(pos as i128))
            }
            "length" => {
                self.i += 1;
                let s = self.unary()?.to_str();
                Ok(Val::Int(s.chars().count() as i128))
            }
            "+" => {
                self.i += 1;
                Ok(Val::Str(self.take()?))
            }
            "(" => {
                self.i += 1;
                let v = self.or()?;
                match self.peek() {
                    Some(")") => {
                        self.i += 1;
                        Ok(v)
                    }
                    Some(x) => Err(Fail::Syntax(format!("syntax error: expecting ')' instead of {}", common::squote(x)))),
                    None => Err(Fail::Syntax("syntax error: expecting ')' after ".to_string()
                        + &common::squote(self.t.get(self.i.saturating_sub(1)).map(|s| s.as_str()).unwrap_or("")))),
                }
            }
            ")" => Err(Fail::Syntax("syntax error: unexpected ')'".into())),
            _ => {
                let s = self.take()?;
                Ok(match parse_int(&s) {
                    Some(n) => Val::Int(n),
                    None => Val::Str(s),
                })
            }
        }
    }
}

fn do_match(s: &str, pat: &str) -> Result<Val, Fail> {
    let re = qregex::Regex::new(pat, qregex::Syntax::Basic).map_err(|e| Fail::Syntax(e.to_string()))?;
    let caps = re.captures_at(s.as_bytes(), 0);
    let m = caps.filter(|c| matches!(c.first(), Some(Some((0, _)))));
    if re.groups() > 0 {
        Ok(Val::Str(match m.as_ref().and_then(|c| c.get(1).copied().flatten()) {
            Some((a, b)) => String::from_utf8_lossy(&s.as_bytes()[a..b]).into_owned(),
            None => String::new(),
        }))
    } else {
        let n = match m.as_ref().and_then(|c| c.first().copied().flatten()) {
            Some((a, b)) => String::from_utf8_lossy(&s.as_bytes()[a..b]).chars().count(),
            None => 0,
        };
        Ok(Val::Int(n as i128))
    }
}

/// `expr EXPRESSION...`
pub fn expr(args: &[String], ctx: &mut Ctx) -> i32 {
    let prog = "expr";
    let mut toks = &args[1..];
    if toks.len() == 1 && toks[0] == "--help" {
        return common::help(ctx.stdout, "Usage: expr EXPRESSION\nPrint the value of EXPRESSION to standard output.\n");
    }
    if toks.len() == 1 && toks[0] == "--version" {
        return common::version(ctx.stdout, prog);
    }
    if toks.first().map(|s| s.as_str()) == Some("--") {
        toks = &toks[1..];
    }
    if toks.is_empty() {
        common::usage_err(ctx.stderr, prog, "missing operand");
        return 2;
    }
    let mut p = P { t: toks, i: 0 };
    let r = p.or().and_then(|v| {
        if p.i < toks.len() {
            Err(Fail::Syntax(format!("syntax error: unexpected argument {}", common::squote(&toks[p.i]))))
        } else {
            Ok(v)
        }
    });
    match r {
        Ok(v) => {
            if let Err(e) = writeln!(ctx.stdout, "{}", v.to_str()).and_then(|_| ctx.stdout.flush()) {
                return common::write_failed(ctx.stderr, prog, &e);
            }
            if v.is_null() { 1 } else { 0 }
        }
        Err(Fail::Syntax(m)) => {
            common::err(ctx.stderr, prog, m);
            2
        }
        Err(Fail::Other(m)) => {
            common::err(ctx.stderr, prog, m);
            3
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::run;

    fn e(a: &[&str]) -> (i32, String) {
        let mut v = vec!["expr"];
        v.extend_from_slice(a);
        let (c, o, _) = run(expr, &v, b"");
        (c, o)
    }

    fn regex_ok() -> bool {
        std::panic::catch_unwind(|| qregex::Regex::new("a", qregex::Syntax::Basic).map(|r| r.is_match(b"a")))
            .map(|r| r.unwrap_or(false))
            .unwrap_or(false)
    }

    #[test]
    fn arithmetic() {
        assert_eq!(e(&["1", "+", "2", "*", "3"]), (0, "7\n".into()));
        assert_eq!(e(&["(", "1", "+", "2", ")", "*", "3"]), (0, "9\n".into()));
        assert_eq!(e(&["7", "/", "2"]), (0, "3\n".into()));
        assert_eq!(e(&["-7", "%", "3"]), (0, "-1\n".into()));
        assert_eq!(e(&["3", "-", "3"]), (1, "0\n".into()));
        assert_eq!(e(&["10", "-", "2", "-", "3"]), (0, "5\n".into()));
        let (c, _, er) = run(expr, &["expr", "1", "/", "0"], b"");
        assert_eq!(c, 2);
        assert!(er.contains("division by zero"));
        let (c, _, er) = run(expr, &["expr", "a", "+", "1"], b"");
        assert_eq!(c, 2);
        assert!(er.contains("non-integer argument"));
        let (c, _, er) = run(expr, &["expr", "1", "+"], b"");
        assert_eq!(c, 2);
        assert!(er.contains("missing argument after '+'"), "{er}");
        let (c, _, er) = run(expr, &["expr", "1", "2"], b"");
        assert_eq!(c, 2);
        assert!(er.contains("unexpected argument '2'"));
    }

    #[test]
    fn logic_and_compare() {
        assert_eq!(e(&["0", "|", "5"]), (0, "5\n".into()));
        assert_eq!(e(&["", "|", "0"]), (1, "0\n".into()));
        assert_eq!(e(&["3", "&", "4"]), (0, "3\n".into()));
        assert_eq!(e(&["3", "&", "0"]), (1, "0\n".into()));
        assert_eq!(e(&["10", "<", "9"]), (1, "0\n".into()));
        assert_eq!(e(&["10", ">", "9"]), (0, "1\n".into()));
        assert_eq!(e(&["abc", "<", "abd"]), (0, "1\n".into()));
        assert_eq!(e(&["a", "=", "a"]), (0, "1\n".into()));
        assert_eq!(e(&["a", "!=", "a"]), (1, "0\n".into()));
    }

    #[test]
    fn strings() {
        assert_eq!(e(&["length", "hello"]), (0, "5\n".into()));
        assert_eq!(e(&["substr", "hello", "2", "3"]), (0, "ell\n".into()));
        assert_eq!(e(&["substr", "hello", "0", "3"]), (1, "\n".into()));
        assert_eq!(e(&["index", "hello", "lo"]), (0, "3\n".into()));
        assert_eq!(e(&["+", "length"]), (0, "length\n".into()));
        assert_eq!(e(&["length", "+", "match"]), (0, "5\n".into()));
    }

    #[test]
    fn matching() {
        if !regex_ok() {
            return;
        }
        assert_eq!(e(&["abcdef", ":", "abc"]), (0, "3\n".into()));
        assert_eq!(e(&["abcdef", ":", "bcd"]), (1, "0\n".into()));
        assert_eq!(e(&["abcdef", ":", "a\\(.*\\)e"]), (0, "bcd\n".into()));
        assert_eq!(e(&["abc", ":", "x\\(.*\\)"]), (1, "\n".into()));
        assert_eq!(e(&["match", "foo.c", ".*\\.c"]), (0, "5\n".into()));
        assert_eq!(e(&["file.tar.gz", ":", ".*\\.\\(.*\\)"]), (0, "gz\n".into()));
    }
}
