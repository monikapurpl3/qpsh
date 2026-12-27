//! Record input (big-buffer reader with RS modes), field splitting and
//! the current record ($0 / fields).

use crate::regex::Re;
use crate::util::{char_len_at, memchr, memchr2};
use crate::value::{Value, num_to_bytes};
use qcore::crlf::TextInput;
use qcore::{ChildReader, ChildWriter};
use std::io::{self, Read, Write};
use std::rc::Rc;

pub enum Src {
    Stdin,
    File(std::fs::File),
    Pipe(Box<dyn ChildReader>),
}

pub enum RsMode {
    Byte(u8),
    Para,
    Regex(Rc<Re>),
}

pub struct Reader {
    pub src: Option<Src>,
    buf: Vec<u8>,
    start: usize,
    end: usize,
    scan: usize,
    eof: bool,
    text: TextInput,
}

const INIT_BUF: usize = 128 * 1024;

impl Reader {
    /// With `text`, CR LF is a line end.
    pub fn new(src: Src, text: bool) -> Reader {
        Reader { src: Some(src), buf: Vec::new(), start: 0, end: 0, scan: 0, eof: false, text: TextInput::new(text) }
    }

    /// The same for one that nothing was read from yet.
    pub fn set_text(&mut self, text: bool) {
        if self.buf.is_empty() {
            self.text = TextInput::new(text);
        }
    }

    /// Read more data. Returns false at end of input.
    fn fill(&mut self, stdin: &mut dyn Read) -> io::Result<bool> {
        if self.eof {
            return Ok(false);
        }
        if self.buf.is_empty() {
            self.buf = vec![0; INIT_BUF];
        }
        if self.start > 0 {
            if self.start == self.end {
                self.scan -= self.start;
                self.start = 0;
                self.end = 0;
            } else if self.end == self.buf.len() || self.start > self.buf.len() / 2 {
                self.buf.copy_within(self.start..self.end, 0);
                self.end -= self.start;
                self.scan -= self.start;
                self.start = 0;
            }
        }
        if self.end + 2 > self.buf.len() {
            let n = self.buf.len() * 2;
            self.buf.resize(n, 0);
        }
        loop {
            let dst = &mut self.buf[self.end..];
            let src = &mut self.src;
            let r = self.text.read(dst, |dst| match src {
                Some(Src::Stdin) => stdin.read(dst),
                Some(Src::File(f)) => qcore::signals::read_file(f, dst),
                Some(Src::Pipe(p)) => p.read(dst),
                None => Ok(0),
            });
            match r {
                Ok(0) => {
                    self.eof = true;
                    return Ok(false);
                }
                Ok(n) => {
                    self.end += n;
                    return Ok(true);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if qcore::is_broken_pipe(&e) => {
                    self.eof = true;
                    return Ok(false);
                }
                Err(e) => {
                    self.eof = true;
                    return Err(e);
                }
            }
        }
    }

    /// Read the next record into `rec` (cleared first); the terminator
    /// goes to `rt`. Returns false at end of input.
    pub fn read_record(&mut self, mode: &RsMode, stdin: &mut dyn Read, rec: &mut Vec<u8>, rt: &mut Vec<u8>) -> io::Result<bool> {
        rec.clear();
        rt.clear();
        match mode {
            RsMode::Byte(sep) => {
                let sep = *sep;
                loop {
                    if let Some(p) = memchr(sep, &self.buf[self.scan..self.end]) {
                        let i = self.scan + p;
                        rec.extend_from_slice(&self.buf[self.start..i]);
                        rt.push(sep);
                        self.start = i + 1;
                        self.scan = self.start;
                        return Ok(true);
                    }
                    self.scan = self.end;
                    if !self.fill(stdin)? {
                        return Ok(self.take_rest(rec));
                    }
                }
            }
            RsMode::Para => {
                loop {
                    while self.start < self.end && self.buf[self.start] == b'\n' {
                        self.start += 1;
                    }
                    if self.start < self.end {
                        break;
                    }
                    self.scan = self.end;
                    if !self.fill(stdin)? {
                        return Ok(false);
                    }
                }
                self.scan = self.scan.max(self.start);
                loop {
                    let mut found = None;
                    let mut k = self.scan;
                    while let Some(p) = memchr(b'\n', &self.buf[k..self.end]) {
                        let i = k + p;
                        if i + 1 < self.end && self.buf[i + 1] == b'\n' {
                            found = Some(i);
                            break;
                        }
                        k = i + 1;
                    }
                    if let Some(i) = found {
                        let mut j = i;
                        while j < self.end && self.buf[j] == b'\n' {
                            j += 1;
                        }
                        rec.extend_from_slice(&self.buf[self.start..i]);
                        rt.extend_from_slice(&self.buf[i..j]);
                        self.start = j;
                        self.scan = j;
                        return Ok(true);
                    }
                    self.scan = self.end.saturating_sub(1).max(self.start);
                    if !self.fill(stdin)? {
                        let mut e = self.end;
                        while e > self.start && self.buf[e - 1] == b'\n' {
                            e -= 1;
                        }
                        if e > self.start {
                            rec.extend_from_slice(&self.buf[self.start..e]);
                            rt.extend_from_slice(&self.buf[e..self.end]);
                            self.start = self.end;
                            self.scan = self.end;
                            return Ok(true);
                        }
                        self.start = self.end;
                        return Ok(false);
                    }
                }
            }
            RsMode::Regex(re) => loop {
                let hay = &self.buf[self.start..self.end];
                let mut pos = 0;
                let mut m = None;
                while pos <= hay.len() {
                    match re.find_at(hay, pos) {
                        Some((s, e)) if e > s => {
                            m = Some((s, e));
                            break;
                        }
                        Some((s, _)) => pos = s + char_len_at(hay, s),
                        None => break,
                    }
                }
                match m {
                    Some((s, e)) if e < hay.len() || self.eof => {
                        rec.extend_from_slice(&hay[..s]);
                        rt.extend_from_slice(&hay[s..e]);
                        self.start += e;
                        self.scan = self.start;
                        return Ok(true);
                    }
                    _ => {
                        self.scan = self.end;
                        if !self.fill(stdin)? && m.is_none() {
                            return Ok(self.take_rest(rec));
                        }
                    }
                }
            },
        }
    }

    fn take_rest(&mut self, rec: &mut Vec<u8>) -> bool {
        if self.start < self.end {
            rec.extend_from_slice(&self.buf[self.start..self.end]);
            self.start = self.end;
            self.scan = self.end;
            true
        } else {
            false
        }
    }

    /// Close the source; returns the exit status for commands.
    pub fn close(&mut self) -> i32 {
        match self.src.take() {
            Some(Src::Pipe(p)) => p.wait(),
            _ => 0,
        }
    }
}

// ---------------------------------------------------------------- fields

pub enum FsMode {
    Space,
    Byte(u8),
    /// Byte separator plus newline (paragraph mode).
    ByteNl(u8),
    Chars,
    Regex(Rc<Re>),
}

#[inline]
fn is_blank(c: u8) -> bool {
    c == b' ' || c == b'\t' || c == b'\n'
}

/// Split `text` into field ranges.
pub fn split_ranges(text: &[u8], fs: &FsMode, out: &mut Vec<(usize, usize)>) {
    out.clear();
    let n = text.len();
    match fs {
        FsMode::Space => {
            let mut i = 0;
            loop {
                while i < n && is_blank(text[i]) {
                    i += 1;
                }
                if i >= n {
                    break;
                }
                let s = i;
                while i < n && !is_blank(text[i]) {
                    i += 1;
                }
                out.push((s, i));
            }
        }
        FsMode::Byte(c) => {
            if n == 0 {
                return;
            }
            let mut s = 0;
            while let Some(p) = memchr(*c, &text[s..]) {
                out.push((s, s + p));
                s += p + 1;
            }
            out.push((s, n));
        }
        FsMode::ByteNl(c) => {
            if n == 0 {
                return;
            }
            let mut s = 0;
            while let Some(p) = memchr2(*c, b'\n', &text[s..]) {
                out.push((s, s + p));
                s += p + 1;
            }
            out.push((s, n));
        }
        FsMode::Chars => {
            let mut i = 0;
            while i < n {
                let l = char_len_at(text, i).min(n - i);
                out.push((i, i + l));
                i += l;
            }
        }
        FsMode::Regex(re) => {
            if n == 0 {
                return;
            }
            let mut start = 0;
            let mut pos = 0;
            while pos <= n {
                match re.find_at(text, pos) {
                    Some((ms, me)) if me > ms => {
                        out.push((start, ms));
                        start = me;
                        pos = me;
                    }
                    Some((ms, _)) => pos = ms + char_len_at(text, ms),
                    None => break,
                }
            }
            out.push((start, n));
        }
    }
}

/// The current input record.
#[derive(Default)]
pub struct Record {
    pub text: Vec<u8>,
    /// `text` reflects the fields (false after a field assignment).
    pub text_ok: bool,
    pub split: bool,
    /// Fields live in `fields` (after assignment) instead of `ranges`.
    pub mat: bool,
    pub nf: usize,
    pub ranges: Vec<(usize, usize)>,
    pub fields: Vec<Value>,
}

impl Record {
    pub fn new() -> Record {
        Record { text_ok: true, ..Default::default() }
    }
    /// Call after replacing `text`.
    #[inline]
    pub fn reset(&mut self) {
        self.text_ok = true;
        self.split = false;
        self.mat = false;
    }
    pub fn rebuild(&mut self, ofs: &[u8], convfmt: &[u8]) {
        let mut t = std::mem::take(&mut self.text);
        t.clear();
        for (i, f) in self.fields[..self.nf].iter().enumerate() {
            if i > 0 {
                t.extend_from_slice(ofs);
            }
            match f {
                Value::Num(n) => num_to_bytes(&mut t, *n, convfmt),
                v => v.push_to(&mut t, convfmt),
            }
        }
        self.text = t;
        self.text_ok = true;
    }
    #[inline]
    pub fn ensure_split(&mut self, fs: &FsMode) {
        if !self.split {
            split_ranges(&self.text, fs, &mut self.ranges);
            self.nf = self.ranges.len();
            self.split = true;
            self.mat = false;
        }
    }
    pub fn materialize(&mut self) {
        if !self.mat {
            self.fields.clear();
            for &(s, e) in &self.ranges[..self.nf] {
                self.fields.push(Value::strnum(&self.text[s..e]));
            }
            self.mat = true;
        }
    }
    /// Bytes of field i (1-based, split done) when not materialized.
    #[inline]
    pub fn field_slice(&self, i: usize) -> Option<&[u8]> {
        if i > self.nf {
            return Some(b"");
        }
        if self.mat {
            match &self.fields[i - 1] {
                Value::Str(s) | Value::StrNum(s) => Some(s),
                Value::Uninit => Some(b""),
                Value::Num(_) => None,
            }
        } else {
            let (s, e) = self.ranges[i - 1];
            Some(&self.text[s..e])
        }
    }
}

// ---------------------------------------------------------------- output

pub enum Sink {
    Stdout,
    Stderr,
    Clipboard(qcore::clipboard::Writer),
    File(std::fs::File),
    Pipe(Box<dyn ChildWriter>),
}

pub struct OutStream {
    pub name: Vec<u8>,
    pub sink: Sink,
    pub buf: Vec<u8>,
}

impl OutStream {
    /// Flush the buffer of a File/Pipe sink.
    pub fn flush(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let r = match &mut self.sink {
            Sink::File(f) => f.write_all(&self.buf),
            Sink::Clipboard(w) => w.write_all(&self.buf),
            Sink::Pipe(p) => p.write_all(&self.buf).and_then(|_| p.flush()),
            _ => Ok(()),
        };
        self.buf.clear();
        r
    }
}
