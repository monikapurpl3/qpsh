//! Tokenizer.

use crate::ast::Bi;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Newline,
    Eof,
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Semi,
    Comma,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Pow,
    Not,
    Gt,
    Lt,
    Ge,
    Le,
    Eq,
    Ne,
    Pipe,
    PipeAmp,
    Question,
    Colon,
    Match,
    NoMatch,
    Dollar,
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    ModAssign,
    PowAssign,
    And,
    Or,
    Incr,
    Decr,
    Append,
    Number(f64),
    Str(Vec<u8>),
    Regex(Vec<u8>),
    Name(String),
    FuncName(String),
    Builtin(Bi),
    Begin,
    End,
    BeginFile,
    EndFile,
    Function,
    If,
    Else,
    While,
    For,
    Do,
    Break,
    Continue,
    Next,
    NextFile,
    Exit,
    Return,
    Delete,
    In,
    Getline,
    Print,
    Printf,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub line: u32,
}

pub type LexErr = (u32, String);

/// Process escapes in a string literal / -v value.
pub fn unescape(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if c != b'\\' || i + 1 >= s.len() {
            out.push(c);
            i += 1;
            continue;
        }
        let e = s[i + 1];
        i += 2;
        match e {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'\\' => out.push(b'\\'),
            b'"' => out.push(b'"'),
            b'/' => out.push(b'/'),
            b'a' => out.push(7),
            b'b' => out.push(8),
            b'f' => out.push(12),
            b'v' => out.push(11),
            b'\n' => {}
            b'0'..=b'7' => {
                let mut v: u32 = (e - b'0') as u32;
                let mut k = 0;
                while k < 2 && i < s.len() && (b'0'..=b'7').contains(&s[i]) {
                    v = v * 8 + (s[i] - b'0') as u32;
                    i += 1;
                    k += 1;
                }
                out.push(v as u8);
            }
            b'x' if i < s.len() && s[i].is_ascii_hexdigit() => {
                let mut v: u32 = 0;
                let mut k = 0;
                while k < 2 && i < s.len() && s[i].is_ascii_hexdigit() {
                    v = v * 16 + (s[i] as char).to_digit(16).unwrap_or(0);
                    i += 1;
                    k += 1;
                }
                out.push(v as u8);
            }
            _ => {
                // unknown escape: keep the backslash (useful in dynamic regexes)
                out.push(b'\\');
                out.push(e);
            }
        }
    }
    out
}

fn keyword(s: &str) -> Option<Tok> {
    Some(match s {
        "BEGIN" => Tok::Begin,
        "END" => Tok::End,
        "BEGINFILE" => Tok::BeginFile,
        "ENDFILE" => Tok::EndFile,
        "function" | "func" => Tok::Function,
        "if" => Tok::If,
        "else" => Tok::Else,
        "while" => Tok::While,
        "for" => Tok::For,
        "do" => Tok::Do,
        "break" => Tok::Break,
        "continue" => Tok::Continue,
        "next" => Tok::Next,
        "nextfile" => Tok::NextFile,
        "exit" => Tok::Exit,
        "return" => Tok::Return,
        "delete" => Tok::Delete,
        "in" => Tok::In,
        "getline" => Tok::Getline,
        "print" => Tok::Print,
        "printf" => Tok::Printf,
        _ => return None,
    })
}

pub fn lex(src: &[u8]) -> Result<Vec<Token>, LexErr> {
    let mut toks: Vec<Token> = Vec::new();
    let mut i = 0;
    let n = src.len();
    let mut line: u32 = 1;
    while i < n {
        let c = src[i];
        // whitespace & comments & continuations
        if c == b' ' || c == b'\t' || c == b'\r' {
            i += 1;
            continue;
        }
        if c == b'\\' && i + 1 < n && (src[i + 1] == b'\n' || (src[i + 1] == b'\r' && src.get(i + 2) == Some(&b'\n'))) {
            i += if src[i + 1] == b'\n' { 2 } else { 3 };
            line += 1;
            continue;
        }
        if c == b'#' {
            while i < n && src[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let tline = line;
        let prev_operand = matches!(
            toks.last().map(|t| &t.tok),
            Some(
                Tok::Number(_)
                    | Tok::Str(_)
                    | Tok::Regex(_)
                    | Tok::Name(_)
                    | Tok::Builtin(_)
                    | Tok::RParen
                    | Tok::RBracket
                    | Tok::Incr
                    | Tok::Decr
                    | Tok::Dollar
            )
        );
        let two = |a: u8| i + 1 < n && src[i + 1] == a;
        let (tok, len) = match c {
            b'\n' => {
                line += 1;
                if matches!(toks.last().map(|t| &t.tok), Some(Tok::Newline)) {
                    i += 1;
                    continue;
                }
                (Tok::Newline, 1)
            }
            b'{' => (Tok::LBrace, 1),
            b'}' => (Tok::RBrace, 1),
            b'(' => (Tok::LParen, 1),
            b')' => (Tok::RParen, 1),
            b'[' => (Tok::LBracket, 1),
            b']' => (Tok::RBracket, 1),
            b';' => (Tok::Semi, 1),
            b',' => (Tok::Comma, 1),
            b'?' => (Tok::Question, 1),
            b':' => (Tok::Colon, 1),
            b'~' => (Tok::Match, 1),
            b'$' => (Tok::Dollar, 1),
            b'+' if two(b'+') => (Tok::Incr, 2),
            b'+' if two(b'=') => (Tok::AddAssign, 2),
            b'+' => (Tok::Plus, 1),
            b'-' if two(b'-') => (Tok::Decr, 2),
            b'-' if two(b'=') => (Tok::SubAssign, 2),
            b'-' => (Tok::Minus, 1),
            b'*' if two(b'*') => {
                if i + 2 < n && src[i + 2] == b'=' {
                    (Tok::PowAssign, 3)
                } else {
                    (Tok::Pow, 2)
                }
            }
            b'*' if two(b'=') => (Tok::MulAssign, 2),
            b'*' => (Tok::Star, 1),
            b'%' if two(b'=') => (Tok::ModAssign, 2),
            b'%' => (Tok::Percent, 1),
            b'^' if two(b'=') => (Tok::PowAssign, 2),
            b'^' => (Tok::Pow, 1),
            b'!' if two(b'=') => (Tok::Ne, 2),
            b'!' if two(b'~') => (Tok::NoMatch, 2),
            b'!' => (Tok::Not, 1),
            b'>' if two(b'=') => (Tok::Ge, 2),
            b'>' if two(b'>') => (Tok::Append, 2),
            b'>' => (Tok::Gt, 1),
            b'<' if two(b'=') => (Tok::Le, 2),
            b'<' => (Tok::Lt, 1),
            b'=' if two(b'=') => (Tok::Eq, 2),
            b'=' => (Tok::Assign, 1),
            b'&' if two(b'&') => (Tok::And, 2),
            b'|' if two(b'|') => (Tok::Or, 2),
            b'|' if two(b'&') => (Tok::PipeAmp, 2),
            b'|' => (Tok::Pipe, 1),
            b'/' if prev_operand => {
                if two(b'=') {
                    (Tok::DivAssign, 2)
                } else {
                    (Tok::Slash, 1)
                }
            }
            b'/' => {
                // regex literal
                let mut j = i + 1;
                let mut body = Vec::new();
                let mut in_br = false;
                let mut br_start = 0;
                loop {
                    if j >= n || src[j] == b'\n' {
                        return Err((tline, "non-terminated regular expression".into()));
                    }
                    let d = src[j];
                    if d == b'\\' && j + 1 < n {
                        if src[j + 1] == b'/' && !in_br {
                            body.push(b'/');
                        } else if src[j + 1] == b'\n' {
                            line += 1;
                        } else {
                            body.push(b'\\');
                            body.push(src[j + 1]);
                        }
                        j += 2;
                        continue;
                    }
                    if in_br {
                        if d == b']' && j > br_start {
                            in_br = false;
                        } else if d == b'[' && j + 1 < n && matches!(src[j + 1], b':' | b'.' | b'=') {
                            let kind = src[j + 1];
                            let mut k = j + 2;
                            while k + 1 < n && src[k] != b'\n' && !(src[k] == kind && src[k + 1] == b']') {
                                k += 1;
                            }
                            if k + 1 < n && src[k] == kind {
                                body.extend_from_slice(&src[j..k + 2]);
                                j = k + 2;
                                continue;
                            }
                        }
                    } else if d == b'/' {
                        break;
                    } else if d == b'[' {
                        in_br = true;
                        br_start = j + 1;
                        if j + 1 < n && src[j + 1] == b'^' {
                            br_start += 1;
                        }
                        // a ']' right after '[' or '[^' is literal
                        body.push(d);
                        j += 1;
                        if j < n && src[j] == b'^' {
                            body.push(b'^');
                            j += 1;
                        }
                        if j < n && src[j] == b']' {
                            body.push(b']');
                            j += 1;
                        }
                        continue;
                    }
                    body.push(d);
                    j += 1;
                }
                (Tok::Regex(body), j + 1 - i)
            }
            b'"' => {
                let mut j = i + 1;
                let mut raw = Vec::new();
                loop {
                    if j >= n {
                        return Err((tline, "non-terminated string".into()));
                    }
                    let d = src[j];
                    if d == b'"' {
                        break;
                    }
                    if d == b'\n' {
                        return Err((tline, "newline in string".into()));
                    }
                    if d == b'\\' && j + 1 < n {
                        if src[j + 1] == b'\n' {
                            line += 1;
                            j += 2;
                            continue;
                        }
                        raw.push(d);
                        raw.push(src[j + 1]);
                        j += 2;
                        continue;
                    }
                    raw.push(d);
                    j += 1;
                }
                (Tok::Str(unescape(&raw)), j + 1 - i)
            }
            b'0'..=b'9' | b'.' => {
                if c == b'.' && !(i + 1 < n && src[i + 1].is_ascii_digit()) {
                    return Err((tline, "syntax error: unexpected '.'".into()));
                }
                if c == b'0' && i + 2 < n && (src[i + 1] == b'x' || src[i + 1] == b'X') && src[i + 2].is_ascii_hexdigit() {
                    let mut j = i + 2;
                    let mut v: f64 = 0.0;
                    while j < n && src[j].is_ascii_hexdigit() {
                        v = v * 16.0 + (src[j] as char).to_digit(16).unwrap_or(0) as f64;
                        j += 1;
                    }
                    (Tok::Number(v), j - i)
                } else if c == b'0' && {
                    let mut j = i + 1;
                    while j < n && src[j].is_ascii_digit() {
                        j += 1;
                    }
                    j > i + 1 && src[i + 1..j].iter().all(|d| *d < b'8') && !(j < n && matches!(src[j], b'.' | b'e' | b'E'))
                } {
                    // gawk: octal constant in program source
                    let mut j = i + 1;
                    let mut v = 0.0;
                    while j < n && src[j].is_ascii_digit() {
                        v = v * 8.0 + (src[j] - b'0') as f64;
                        j += 1;
                    }
                    (Tok::Number(v), j - i)
                } else {
                    let (v, used) = crate::value::parse_prefix(&src[i..]);
                    (Tok::Number(v), used.max(1))
                }
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let mut j = i;
                while j < n && (src[j].is_ascii_alphanumeric() || src[j] == b'_') {
                    j += 1;
                }
                let w = std::str::from_utf8(&src[i..j]).unwrap_or("").to_string();
                let t = if let Some(k) = keyword(&w) {
                    k
                } else if let Some(b) = Bi::from_name(&w) {
                    Tok::Builtin(b)
                } else if j < n && src[j] == b'(' {
                    Tok::FuncName(w)
                } else {
                    Tok::Name(w)
                };
                (t, j - i)
            }
            _ => {
                let ch = String::from_utf8_lossy(&src[i..(i + crate::util::char_len_at(src, i)).min(n)]).into_owned();
                return Err((tline, format!("syntax error: invalid character '{ch}'")));
            }
        };
        toks.push(Token { tok, line: tline });
        i += len;
    }
    toks.push(Token { tok: Tok::Newline, line });
    toks.push(Token { tok: Tok::Eof, line });
    Ok(toks)
}
