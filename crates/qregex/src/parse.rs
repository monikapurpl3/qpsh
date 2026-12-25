//! POSIX BRE/ERE parser (GNU flavour) producing an AST.

use crate::class::{case_variants, Class};
use crate::{Error, LeadingRepeat, Syntax};

/// Characters >= RAW encode a raw (non-UTF-8) byte: `RAW + byte`.
pub(crate) const RAW: u32 = 0x110000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Look {
    /// Start of text (`\``, or `^` without newline mode).
    Start,
    /// End of text.
    End,
    /// Start of a line (`^` in newline mode).
    LineStart,
    /// End of a line.
    LineEnd,
    WordB,
    NotWordB,
    WordStart,
    WordEnd,
    /// Previous char is not a word char (grep -w).
    NotWordPrev,
    /// Next char is not a word char (grep -w).
    NotWordNext,
    /// Next byte is not a UTF-8 continuation byte (internal).
    NotContNext,
}

impl Look {
    pub fn bit(self) -> u32 {
        1 << (self as u32)
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Node {
    Empty,
    Char(u32),
    Class(Box<Class>),
    /// Any single byte (internal; used by relaxed backref programs).
    AnyByte,
    Cat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat(Box<Node>, u32, Option<u32>),
    Group(u32, Box<Node>),
    Backref(u32),
    Look(Look),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Opts {
    pub syntax: Syntax,
    pub icase: bool,
    pub newline: bool,
    pub never_nl: bool,
    pub anchor_nl: bool,
    pub eol: u8,
    pub lines: bool,
    pub check_brackets: bool,
    pub c_escapes: bool,
    pub lone_paren: bool,
    pub leading_repeat: LeadingRepeat,
}

fn negated(mut c: Class) -> Class {
    c.negate();
    c
}

pub(crate) const DUP_MAX: u32 = 32767;

pub(crate) fn err(msg: &str) -> Error {
    Error { msg: msg.to_string() }
}

const UNMATCHED_BRACKET: &str = "Unmatched [, [^, [:, [., or [=";

/// Decode one character at `p[*i]`, advancing `i`. Invalid bytes are
/// returned as `RAW + byte`.
pub(crate) fn decode(p: &[u8], i: &mut usize) -> u32 {
    let b = p[*i];
    if b < 0x80 {
        *i += 1;
        return b as u32;
    }
    let w = match b {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => 0,
    };
    if w > 0 && *i + w <= p.len() {
        if let Ok(s) = std::str::from_utf8(&p[*i..*i + w]) {
            if let Some(c) = s.chars().next() {
                *i += w;
                return c as u32;
            }
        }
    }
    *i += 1;
    RAW + b as u32
}

/// A literal character node honouring icase / never_nl.
pub(crate) fn lit(c: u32, o: &Opts) -> Node {
    if c == b'\n' as u32 && o.never_nl {
        return Node::Class(Box::default());
    }
    if o.icase && c < RAW {
        let v = case_variants(c);
        if v.len() > 1 {
            let mut cl = Class::default();
            for x in v {
                cl.add_char(x);
            }
            cl.normalize();
            return Node::Class(Box::new(cl));
        }
    }
    Node::Char(c)
}

pub(crate) struct Parser<'a> {
    p: &'a [u8],
    i: usize,
    o: Opts,
    base: u32,
    ngroups: u32,
    closed: Vec<bool>,
    has_backrefs: bool,
}

pub(crate) struct Parsed {
    pub node: Node,
    pub ngroups: u32,
    pub has_backrefs: bool,
}

impl<'a> Parser<'a> {
    pub fn new(p: &'a [u8], o: Opts, base: u32) -> Self {
        Parser { p, i: 0, o, base, ngroups: 0, closed: Vec::new(), has_backrefs: false }
    }

    pub fn parse(mut self) -> Result<Parsed, Error> {
        let node = self.alt(0)?;
        if self.i < self.p.len() {
            return Err(err("Unmatched ) or \\)"));
        }
        Ok(Parsed { node, ngroups: self.ngroups, has_backrefs: self.has_backrefs })
    }

    fn ere(&self) -> bool {
        self.o.syntax == Syntax::Extended
    }

    fn peek(&self) -> Option<u8> {
        self.p.get(self.i).copied()
    }

    fn peek_at(&self, k: usize) -> Option<u8> {
        self.p.get(self.i + k).copied()
    }

    fn at_alt(&self) -> bool {
        if self.ere() {
            self.peek() == Some(b'|')
        } else {
            self.peek() == Some(b'\\') && self.peek_at(1) == Some(b'|')
        }
    }

    fn at_close(&self, depth: u32) -> bool {
        depth > 0
            && if self.ere() {
                self.peek() == Some(b')')
            } else {
                self.peek() == Some(b'\\') && self.peek_at(1) == Some(b')')
            }
    }

    /// A group in one alternative can't be referred to in another.
    fn alt(&mut self, depth: u32) -> Result<Node, Error> {
        let before = self.closed.clone();
        let mut br = vec![self.branch(depth)?];
        let mut closed = Vec::new();
        while self.at_alt() {
            self.i += if self.ere() { 1 } else { 2 };
            closed.append(&mut self.closed);
            self.closed.clone_from(&before);
            self.closed.resize(self.ngroups as usize, false);
            br.push(self.branch(depth)?);
            for (all, c) in self.closed.iter_mut().zip(closed.drain(..)) {
                *all |= c;
            }
        }
        Ok(if br.len() == 1 { br.pop().unwrap_or(Node::Empty) } else { Node::Alt(br) })
    }

    fn start_look(&self) -> Look {
        if self.o.newline || self.o.anchor_nl { Look::LineStart } else { Look::Start }
    }

    fn end_look(&self) -> Look {
        if self.o.newline || self.o.anchor_nl { Look::LineEnd } else { Look::End }
    }

    fn group(&mut self, depth: u32) -> Result<Node, Error> {
        self.ngroups += 1;
        let idx = self.ngroups;
        self.closed.push(false);
        let inner = self.alt(depth + 1)?;
        if self.ere() {
            if self.peek() != Some(b')') {
                return Err(err("Unmatched ( or \\("));
            }
            self.i += 1;
        } else {
            if !(self.peek() == Some(b'\\') && self.peek_at(1) == Some(b')')) {
                return Err(err("Unmatched ( or \\("));
            }
            self.i += 2;
        }
        self.closed[idx as usize - 1] = true;
        Ok(Node::Group(self.base + idx, Box::new(inner)))
    }

    /// At a repetition without anything before it: skip it?
    fn nothing_to_repeat(&self) -> Result<bool, Error> {
        match self.o.leading_repeat {
            LeadingRepeat::Literal => Ok(false),
            LeadingRepeat::Ignored => Ok(true),
            LeadingRepeat::Error => Err(err("Invalid preceding regular expression")),
        }
    }

    fn branch(&mut self, depth: u32) -> Result<Node, Error> {
        let mut items: Vec<Node> = Vec::new();
        fn wrap(items: &mut Vec<Node>, mn: u32, mx: Option<u32>) {
            if let Some(last) = items.pop() {
                items.push(Node::Repeat(Box::new(last), mn, mx));
            }
        }
        loop {
            if self.i >= self.p.len() || self.at_alt() || self.at_close(depth) {
                break;
            }
            let c = self.p[self.i];
            let can_rep = matches!(items.last(), Some(n) if !matches!(n, Node::Look(_)));
            if self.ere() {
                match c {
                    b'(' => {
                        self.i += 1;
                        let g = self.group(depth)?;
                        items.push(g);
                    }
                    b')' if !self.o.lone_paren => return Err(err("Unmatched ) or \\)")),
                    b'*' | b'+' | b'?' if can_rep => {
                        self.i += 1;
                        let (mn, mx) = match c {
                            b'*' => (0, None),
                            b'+' => (1, None),
                            _ => (0, Some(1)),
                        };
                        wrap(&mut items, mn, mx);
                    }
                    b'{' if can_rep => {
                        let save = self.i;
                        self.i += 1;
                        match self.interval()? {
                            Some((mn, mx)) => wrap(&mut items, mn, mx),
                            None => {
                                self.i = save + 1;
                                items.push(lit(b'{' as u32, &self.o));
                            }
                        }
                    }
                    // For grep they do repeat an anchor.
                    b'*' | b'+' | b'?' if self.nothing_to_repeat()? => {
                        self.i += 1;
                        if c != b'+' {
                            items.pop();
                        }
                    }
                    b'{' if self.o.leading_repeat != LeadingRepeat::Literal => {
                        self.nothing_to_repeat()?;
                        let save = self.i;
                        self.i += 1;
                        match self.interval()? {
                            Some((least, _)) => {
                                if least == 0 {
                                    items.pop();
                                }
                            }
                            None => {
                                self.i = save + 1;
                                items.push(lit(b'{' as u32, &self.o));
                            }
                        }
                    }
                    b'^' => {
                        self.i += 1;
                        items.push(Node::Look(self.start_look()));
                    }
                    b'$' => {
                        self.i += 1;
                        items.push(Node::Look(self.end_look()));
                    }
                    b'.' => {
                        self.i += 1;
                        items.push(self.dot());
                    }
                    b'[' => {
                        self.i += 1;
                        let n = self.bracket()?;
                        items.push(n);
                    }
                    b'\\' => {
                        let n = self.escape()?;
                        items.push(n);
                    }
                    _ => {
                        let ch = decode(self.p, &mut self.i);
                        items.push(lit(ch, &self.o));
                    }
                }
            } else {
                match c {
                    b'\\' => match self.peek_at(1) {
                        None => return Err(err("Trailing backslash")),
                        Some(b'(') => {
                            self.i += 2;
                            let g = self.group(depth)?;
                            items.push(g);
                        }
                        Some(b')') => return Err(err("Unmatched ) or \\)")),
                        Some(b'{') => {
                            if !can_rep {
                                return Err(err("Invalid preceding regular expression"));
                            }
                            self.i += 2;
                            match self.interval()? {
                                Some((mn, mx)) => wrap(&mut items, mn, mx),
                                None => return Err(err("Invalid content of \\{\\}")),
                            }
                        }
                        Some(d @ (b'+' | b'?')) => {
                            self.i += 2;
                            if can_rep {
                                if d == b'+' { wrap(&mut items, 1, None) } else { wrap(&mut items, 0, Some(1)) }
                            } else {
                                items.push(lit(d as u32, &self.o));
                            }
                        }
                        _ => {
                            let n = self.escape()?;
                            items.push(n);
                        }
                    },
                    b'*' if can_rep => {
                        self.i += 1;
                        wrap(&mut items, 0, None);
                    }
                    b'^' if items.is_empty() => {
                        self.i += 1;
                        items.push(Node::Look(self.start_look()));
                    }
                    b'$' if self.bre_dollar_anchor() => {
                        self.i += 1;
                        items.push(Node::Look(self.end_look()));
                    }
                    b'.' => {
                        self.i += 1;
                        items.push(self.dot());
                    }
                    b'[' => {
                        self.i += 1;
                        let n = self.bracket()?;
                        items.push(n);
                    }
                    _ => {
                        let ch = decode(self.p, &mut self.i);
                        items.push(lit(ch, &self.o));
                    }
                }
            }
        }
        Ok(match items.len() {
            0 => Node::Empty,
            1 => items.pop().unwrap_or(Node::Empty),
            _ => Node::Cat(items),
        })
    }

    fn bre_dollar_anchor(&self) -> bool {
        match self.peek_at(1) {
            None => true,
            Some(b'\\') => matches!(self.peek_at(2), Some(b')') | Some(b'|')),
            _ => false,
        }
    }

    fn dot(&self) -> Node {
        let mut c = Class::full();
        if self.o.newline || self.o.never_nl {
            c.remove(b'\n' as u32);
            c.remove(self.o.eol as u32);
        }
        Node::Class(Box::new(c))
    }

    fn neg_class(&self, mut c: Class) -> Node {
        c.negate();
        if self.o.newline || self.o.never_nl {
            c.remove(b'\n' as u32);
            c.remove(self.o.eol as u32);
        }
        Node::Class(Box::new(c))
    }

    fn pos_class(&self, mut c: Class) -> Node {
        if self.o.never_nl {
            c.remove(b'\n' as u32);
            c.remove(self.o.eol as u32);
        }
        Node::Class(Box::new(c))
    }

    /// Parse an escape at `p[i] == '\\'`.
    fn escape(&mut self) -> Result<Node, Error> {
        let d = match self.peek_at(1) {
            None => return Err(err("Trailing backslash")),
            Some(d) => d,
        };
        self.i += 2;
        Ok(match d {
            b'w' => self.pos_class(Class::word()),
            // Unlike `[^...]`, these match a newline in newline mode.
            b'W' => self.pos_class(negated(Class::word())),
            b's' => self.pos_class(Class::space()),
            b'S' => self.pos_class(negated(Class::space())),
            b'b' => Node::Look(Look::WordB),
            b'B' => Node::Look(Look::NotWordB),
            b'<' => Node::Look(Look::WordStart),
            b'>' => Node::Look(Look::WordEnd),
            b'`' => Node::Look(if self.o.lines { Look::LineStart } else { Look::Start }),
            b'\'' => Node::Look(if self.o.lines { Look::LineEnd } else { Look::End }),
            b'n' if self.o.c_escapes => lit(b'\n' as u32, &self.o),
            b't' if self.o.c_escapes => lit(b'\t' as u32, &self.o),
            b'r' if self.o.c_escapes => lit(b'\r' as u32, &self.o),
            b'f' if self.o.c_escapes => lit(0x0C, &self.o),
            b'v' if self.o.c_escapes => lit(0x0B, &self.o),
            b'a' if self.o.c_escapes => lit(0x07, &self.o),
            b'1'..=b'9' => {
                let k = (d - b'0') as u32;
                if k > self.ngroups || !self.closed[k as usize - 1] {
                    return Err(err("Invalid back reference"));
                }
                self.has_backrefs = true;
                Node::Backref(self.base + k)
            }
            _ => {
                self.i -= 1;
                let ch = decode(self.p, &mut self.i);
                lit(ch, &self.o)
            }
        })
    }

    fn num(&mut self) -> Result<Option<u32>, Error> {
        let mut v: Option<u32> = None;
        while let Some(c @ b'0'..=b'9') = self.peek() {
            let n = v.unwrap_or(0).saturating_mul(10).saturating_add((c - b'0') as u32);
            v = Some(n.min(DUP_MAX + 1));
            self.i += 1;
        }
        if let Some(n) = v {
            if n > DUP_MAX {
                return Err(err("Regular expression too big"));
            }
        }
        Ok(v)
    }

    /// Parse an interval body (after `{` / `\{`). ERE: Ok(None) means "not
    /// an interval, treat `{` literally".
    fn interval(&mut self) -> Result<Option<(u32, Option<u32>)>, Error> {
        let ere = self.ere();
        let invalid = |s: &Self| -> Result<Option<(u32, Option<u32>)>, Error> {
            if ere && s.o.leading_repeat != LeadingRepeat::Error {
                Ok(None)
            } else if ere {
                Err(err("Unmatched \\{"))
            } else if s.i >= s.p.len() {
                Err(err("Unmatched \\{"))
            } else {
                Err(err("Invalid content of \\{\\}"))
            }
        };
        let m = self.num()?;
        let (mn, mx) = if self.peek() == Some(b',') {
            self.i += 1;
            let n = self.num()?;
            (m.unwrap_or(0), n)
        } else {
            match m {
                Some(m) => (m, Some(m)),
                None => return invalid(self),
            }
        };
        if ere {
            if self.peek() == Some(b'}') {
                self.i += 1;
            } else {
                return invalid(self);
            }
        } else if self.peek() == Some(b'\\') && self.peek_at(1) == Some(b'}') {
            self.i += 2;
        } else {
            return invalid(self);
        }
        if let Some(mx) = mx {
            if mn > mx {
                return Err(err("Invalid content of \\{\\}"));
            }
        }
        Ok(Some((mn, mx)))
    }

    /// Parse `[.x.]` / `[=x=]` / `[:name:]` body at `p[i] == '['`; returns
    /// (kind, body).
    fn bracket_special(&mut self) -> Result<(u8, &'a [u8]), Error> {
        let kind = self.p[self.i + 1];
        let start = self.i + 2;
        let mut j = start;
        while j + 1 < self.p.len() && !(self.p[j] == kind && self.p[j + 1] == b']') {
            j += 1;
        }
        if j + 1 >= self.p.len() {
            return Err(err(UNMATCHED_BRACKET));
        }
        self.i = j + 2;
        Ok((kind, &self.p[start..j]))
    }

    fn single(body: &[u8]) -> Result<u32, Error> {
        if body.is_empty() {
            return Err(err("Invalid collation character"));
        }
        let mut k = 0;
        let c = decode(body, &mut k);
        if k != body.len() {
            return Err(err("Invalid collation character"));
        }
        Ok(c)
    }

    fn bracket(&mut self) -> Result<Node, Error> {
        let mut cl = Class::default();
        let neg = self.peek() == Some(b'^');
        if neg {
            self.i += 1;
        }
        let mut first = true;
        let start = self.i;
        loop {
            let c = match self.peek() {
                None => return Err(err(UNMATCHED_BRACKET)),
                Some(c) => c,
            };
            if c == b']' && !first {
                let set = &self.p[start..self.i];
                if self.o.check_brackets && !neg && set.len() > 2 && set[0] == b':' && set[set.len() - 1] == b':' {
                    return Err(err("character class syntax is [[:space:]], not [:space:]"));
                }
                self.i += 1;
                break;
            }
            first = false;
            let lo: u32;
            if c == b'[' && matches!(self.peek_at(1), Some(b':' | b'=' | b'.')) {
                let (kind, body) = self.bracket_special()?;
                match kind {
                    b':' => {
                        if !cl.add_posix(body) {
                            return Err(err("Invalid character class name"));
                        }
                        continue;
                    }
                    b'=' => {
                        cl.add_char(Self::single(body)?);
                        continue;
                    }
                    _ => lo = Self::single(body)?,
                }
            } else {
                lo = decode(self.p, &mut self.i);
            }
            if self.peek() == Some(b'-') && self.peek_at(1).is_some() && self.peek_at(1) != Some(b']') {
                self.i += 1;
                let hi = if self.peek() == Some(b'[') && self.peek_at(1) == Some(b'.') {
                    let (_, body) = self.bracket_special()?;
                    Self::single(body)?
                } else {
                    decode(self.p, &mut self.i)
                };
                if hi < lo {
                    return Err(err("Invalid range end"));
                }
                cl.add_range(lo, hi);
            } else {
                cl.add_char(lo);
            }
        }
        cl.normalize();
        if self.o.icase {
            cl.fold_case();
        }
        Ok(if neg { self.neg_class(cl) } else { self.pos_class(cl) })
    }
}

/// Build the AST for a fixed (literal) pattern.
pub(crate) fn literal_node(p: &[u8], o: &Opts) -> Node {
    let mut items = Vec::new();
    let mut i = 0;
    while i < p.len() {
        let c = decode(p, &mut i);
        items.push(lit(c, o));
    }
    match items.len() {
        0 => Node::Empty,
        1 => items.pop().unwrap_or(Node::Empty),
        _ => Node::Cat(items),
    }
}
