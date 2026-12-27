//! A small dynamic value with JSON (read/write) and msgpack (read).

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Bin(Vec<u8>),
    Arr(Vec<Value>),
    /// Keys in document order.
    Obj(Vec<(String, Value)>),
}

impl Value {
    pub fn get(&self, k: &str) -> Option<&Value> {
        match self {
            Value::Obj(v) => v.iter().find(|(n, _)| n == k).map(|(_, x)| x),
            _ => None,
        }
    }
    pub fn str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn int(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            Value::Float(f) => Some(*f as i64),
            _ => None,
        }
    }
    pub fn arr(&self) -> &[Value] {
        match self {
            Value::Arr(v) => v,
            _ => &[],
        }
    }
    pub fn obj(&self) -> &[(String, Value)] {
        match self {
            Value::Obj(v) => v,
            _ => &[],
        }
    }
    pub fn bin(&self) -> Option<&[u8]> {
        match self {
            Value::Bin(b) => Some(b),
            _ => None,
        }
    }
    pub fn strs(&self) -> Vec<String> {
        self.arr().iter().filter_map(|v| v.str().map(|s| s.to_string())).collect()
    }
    pub fn s(&self, k: &str) -> &str {
        self.get(k).and_then(|v| v.str()).unwrap_or("")
    }
    pub fn obj_mut(&mut self) -> Option<&mut Vec<(String, Value)>> {
        match self {
            Value::Obj(v) => Some(v),
            _ => None,
        }
    }
    /// Set a key on an object (replacing or appending).
    pub fn set(&mut self, k: &str, v: Value) {
        if let Some(o) = self.obj_mut() {
            match o.iter_mut().find(|(n, _)| n == k) {
                Some((_, x)) => *x = v,
                None => o.push((k.to_string(), v)),
            }
        }
    }
}

// ------------------------------------------------------------ JSON

/// Text that somebody else wrote, for the terminal: one line, without
/// characters that move the cursor, change colours, or turn the direction of
/// what follows.
pub fn plain_text(s: &str) -> String {
    let hidden = |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
    s.split_whitespace().map(|w| w.chars().filter(|c| !hidden(*c)).collect::<String>()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

pub fn parse_json(s: &str) -> Result<Value, String> {
    let mut p = Json { b: s.as_bytes(), i: 0 };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i != p.b.len() {
        return Err(p.err("trailing characters"));
    }
    Ok(v)
}

struct Json<'a> {
    b: &'a [u8],
    i: usize,
}

impl Json<'_> {
    fn err(&self, m: &str) -> String {
        format!("JSON: {m} at byte {}", self.i)
    }
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }
    fn value(&mut self, depth: u32) -> Result<Value, String> {
        if depth > 200 {
            return Err(self.err("nesting too deep"));
        }
        let Some(&c) = self.b.get(self.i) else { return Err(self.err("unexpected end")) };
        match c {
            b'{' => {
                self.i += 1;
                let mut o = Vec::new();
                self.ws();
                if self.b.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(Value::Obj(o));
                }
                loop {
                    self.ws();
                    let k = self.string()?;
                    self.ws();
                    if self.b.get(self.i) != Some(&b':') {
                        return Err(self.err("expected ':'"));
                    }
                    self.i += 1;
                    self.ws();
                    let v = self.value(depth + 1)?;
                    o.push((k, v));
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(Value::Obj(o));
                        }
                        _ => return Err(self.err("expected ',' or '}'")),
                    }
                }
            }
            b'[' => {
                self.i += 1;
                let mut a = Vec::new();
                self.ws();
                if self.b.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(Value::Arr(a));
                }
                loop {
                    self.ws();
                    a.push(self.value(depth + 1)?);
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(Value::Arr(a));
                        }
                        _ => return Err(self.err("expected ',' or ']'")),
                    }
                }
            }
            b'"' => Ok(Value::Str(self.string()?)),
            b't' if self.b[self.i..].starts_with(b"true") => {
                self.i += 4;
                Ok(Value::Bool(true))
            }
            b'f' if self.b[self.i..].starts_with(b"false") => {
                self.i += 5;
                Ok(Value::Bool(false))
            }
            b'n' if self.b[self.i..].starts_with(b"null") => {
                self.i += 4;
                Ok(Value::Null)
            }
            b'-' | b'0'..=b'9' => {
                let st = self.i;
                self.i += 1;
                while self.i < self.b.len() && matches!(self.b[self.i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') {
                    self.i += 1;
                }
                let t = std::str::from_utf8(&self.b[st..self.i]).unwrap_or("");
                if let Ok(i) = t.parse::<i64>() {
                    Ok(Value::Int(i))
                } else {
                    t.parse::<f64>().map(Value::Float).map_err(|_| self.err("bad number"))
                }
            }
            _ => Err(self.err("unexpected character")),
        }
    }
    fn string(&mut self) -> Result<String, String> {
        if self.b.get(self.i) != Some(&b'"') {
            return Err(self.err("expected string"));
        }
        self.i += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(&c) = self.b.get(self.i) else { return Err(self.err("unterminated string")) };
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let Some(&e) = self.b.get(self.i) else { return Err(self.err("bad escape")) };
                    self.i += 1;
                    match e {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let mut cp = self.hex4()?;
                            if (0xD800..0xDC00).contains(&cp) && self.b[self.i..].starts_with(b"\\u") {
                                self.i += 2;
                                let lo = self.hex4()?;
                                cp = 0x10000 + ((cp - 0xD800) << 10) + (lo.wrapping_sub(0xDC00) & 0x3FF);
                            }
                            let ch = char::from_u32(cp).unwrap_or('\u{FFFD}');
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return Err(self.err("bad escape")),
                    }
                }
                _ => out.push(c),
            }
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
    fn hex4(&mut self) -> Result<u32, String> {
        if self.i + 4 > self.b.len() {
            return Err(self.err("bad \\u escape"));
        }
        let t = std::str::from_utf8(&self.b[self.i..self.i + 4]).map_err(|_| self.err("bad \\u escape"))?;
        self.i += 4;
        u32::from_str_radix(t, 16).map_err(|_| self.err("bad \\u escape"))
    }
}

fn json_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Pretty JSON with 2-space indentation (vcpkg / conda style).
pub fn to_json(v: &Value) -> String {
    let mut s = String::new();
    write(v, 0, &mut s);
    s.push('\n');
    s
}

fn write(v: &Value, ind: usize, out: &mut String) {
    let pad = |n: usize, out: &mut String| out.extend(std::iter::repeat_n(' ', n));
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Int(i) => out.push_str(&i.to_string()),
        Value::Float(f) => out.push_str(&f.to_string()),
        Value::Str(s) => json_str(s, out),
        Value::Bin(b) => json_str(&crate::net::hex(b), out),
        Value::Arr(a) => {
            if a.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            for (i, x) in a.iter().enumerate() {
                pad(ind + 2, out);
                write(x, ind + 2, out);
                if i + 1 < a.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            pad(ind, out);
            out.push(']');
        }
        Value::Obj(o) => {
            if o.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            for (i, (k, x)) in o.iter().enumerate() {
                pad(ind + 2, out);
                json_str(k, out);
                out.push_str(": ");
                write(x, ind + 2, out);
                if i + 1 < o.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            pad(ind, out);
            out.push('}');
        }
    }
}

// ------------------------------------------------------------ msgpack

pub fn parse_msgpack(b: &[u8]) -> Result<Value, String> {
    let mut i = 0;
    mp(b, &mut i, 0)
}

fn take<'a>(b: &'a [u8], i: &mut usize, n: usize) -> Result<&'a [u8], String> {
    if *i + n > b.len() {
        return Err("msgpack: truncated".into());
    }
    let s = &b[*i..*i + n];
    *i += n;
    Ok(s)
}

fn be(s: &[u8]) -> u64 {
    s.iter().fold(0u64, |a, &x| (a << 8) | x as u64)
}

fn mp(b: &[u8], i: &mut usize, depth: u32) -> Result<Value, String> {
    if depth > 200 {
        return Err("msgpack: nesting too deep".into());
    }
    let t = take(b, i, 1)?[0];
    let str_n = |b: &[u8], i: &mut usize, n: usize| -> Result<Value, String> { Ok(Value::Str(String::from_utf8_lossy(take(b, i, n)?).into_owned())) };
    let arr_n = |b: &[u8], i: &mut usize, n: usize| -> Result<Value, String> {
        let mut a = Vec::with_capacity(n.min(1 << 16));
        for _ in 0..n {
            a.push(mp(b, i, depth + 1)?);
        }
        Ok(Value::Arr(a))
    };
    let map_n = |b: &[u8], i: &mut usize, n: usize| -> Result<Value, String> {
        let mut o = Vec::with_capacity(n.min(1 << 16));
        for _ in 0..n {
            let k = match mp(b, i, depth + 1)? {
                Value::Str(s) => s,
                Value::Int(x) => x.to_string(),
                other => format!("{other:?}"),
            };
            let v = mp(b, i, depth + 1)?;
            o.push((k, v));
        }
        Ok(Value::Obj(o))
    };
    Ok(match t {
        0x00..=0x7f => Value::Int(t as i64),
        0x80..=0x8f => return map_n(b, i, (t & 15) as usize),
        0x90..=0x9f => return arr_n(b, i, (t & 15) as usize),
        0xa0..=0xbf => return str_n(b, i, (t & 31) as usize),
        0xc0 => Value::Null,
        0xc2 => Value::Bool(false),
        0xc3 => Value::Bool(true),
        0xc4..=0xc6 => {
            let n = be(take(b, i, 1 << (t - 0xc4))?) as usize;
            Value::Bin(take(b, i, n)?.to_vec())
        }
        0xc7..=0xc9 => {
            let n = be(take(b, i, 1 << (t - 0xc7))?) as usize;
            take(b, i, 1 + n)?;
            Value::Null // extension types are not used by conda
        }
        0xca => Value::Float(f32::from_bits(be(take(b, i, 4)?) as u32) as f64),
        0xcb => Value::Float(f64::from_bits(be(take(b, i, 8)?))),
        0xcc..=0xcf => Value::Int(be(take(b, i, 1 << (t - 0xcc))?) as i64),
        0xd0 => Value::Int(take(b, i, 1)?[0] as i8 as i64),
        0xd1 => Value::Int(be(take(b, i, 2)?) as u16 as i16 as i64),
        0xd2 => Value::Int(be(take(b, i, 4)?) as u32 as i32 as i64),
        0xd3 => Value::Int(be(take(b, i, 8)?) as i64),
        0xd4..=0xd8 => {
            take(b, i, 1 + (1 << (t - 0xd4)))?;
            Value::Null
        }
        0xd9..=0xdb => {
            let n = be(take(b, i, 1 << (t - 0xd9))?) as usize;
            return str_n(b, i, n);
        }
        0xdc | 0xdd => {
            let n = be(take(b, i, if t == 0xdc { 2 } else { 4 })?) as usize;
            return arr_n(b, i, n);
        }
        0xde | 0xdf => {
            let n = be(take(b, i, if t == 0xde { 2 } else { 4 })?) as usize;
            return map_n(b, i, n);
        }
        0xe0..=0xff => Value::Int(t as i8 as i64),
        _ => return Err(format!("msgpack: bad type 0x{t:02x}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_roundtrip() {
        let v = parse_json(r#"{"a": [1, 2.5, "xé\n"], "b": {"c": null, "d": true}, "e": -3}"#).unwrap();
        assert_eq!(v.get("e").and_then(|x| x.int()), Some(-3));
        assert_eq!(v.get("a").unwrap().arr()[2].str(), Some("x\u{e9}\n"));
        let again = parse_json(&to_json(&v)).unwrap();
        assert_eq!(v, again);
    }

    #[test]
    fn msgpack_basic() {
        // {"a": 1, "b": [true, "hi"], "c": bin(2)}
        let b = [0x83, 0xa1, b'a', 0x01, 0xa1, b'b', 0x92, 0xc3, 0xa2, b'h', b'i', 0xa1, b'c', 0xc4, 2, 9, 8];
        let v = parse_msgpack(&b).unwrap();
        assert_eq!(v.get("a").unwrap().int(), Some(1));
        assert_eq!(v.get("b").unwrap().arr()[1].str(), Some("hi"));
        assert_eq!(v.get("c").unwrap().bin(), Some(&[9u8, 8][..]));
    }
}
