//! NFA program: instructions, compiler (AST -> NFA) and static analysis.

use crate::class::{utf8_sequences, Class};
use crate::parse::{err, Look, Node, RAW};
use crate::Error;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Inst {
    /// Consume one byte in `lo..=hi`.
    Range(u8, u8, u32),
    /// Consume one byte in set `sets[i]`.
    Set(u32, u32),
    /// Epsilon fork; the first branch has priority.
    Split(u32, u32),
    /// Record the position in capture slot.
    Save(u32, u32),
    Look(Look, u32),
    /// Match the text of a group again (backtracker only).
    Backref(u32, u32),
    /// Record loop-entry position (backtracker only; epsilon elsewhere).
    LoopMark(u32, u32),
    /// Fail if no progress since the loop mark (backtracker only).
    LoopCheck(u32, u32),
    Match,
    Fail,
}

pub(crate) const F_START: u8 = 1;
pub(crate) const F_NL: u8 = 2;
pub(crate) const F_WORD: u8 = 4;

#[inline]
pub(crate) fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

pub(crate) struct Prog {
    pub insts: Vec<Inst>,
    pub sets: Vec<[u64; 4]>,
    /// Anchored entry.
    pub start: u32,
    /// Unanchored entry (lazy prefix loop then `start`).
    pub ustart: u32,
    pub nslots: usize,
    pub nloops: usize,
    pub classes: [u8; 256],
    /// Number of byte classes (the EOT class is `nclasses`).
    pub nclasses: usize,
    pub reps: Vec<u8>,
    /// Bytes that can begin a match (superset).
    pub first: [bool; 256],
    pub nullable: bool,
    /// The unanchored prefix loop consumes single bytes (else whole chars).
    pub any_prefix: bool,
    pub icase: bool,
    pub flag_mask: u8,
    /// What ends a line for `^` and `$`.
    pub eol: u8,
}

impl Prog {
    /// Is a match one ASCII character, any of those in `first`?
    pub fn one_ascii(&self) -> bool {
        let skip = |mut pc: u32| {
            while let Inst::Save(_, n) = self.insts[pc as usize] {
                pc = n;
            }
            &self.insts[pc as usize]
        };
        let (Inst::Range(_, _, next) | Inst::Set(_, next)) = skip(self.start) else { return false };
        matches!(skip(*next), Inst::Match) && !self.first[0x80..].contains(&true)
    }
}

#[inline]
pub(crate) fn set_has(s: &[u64; 4], b: u8) -> bool {
    s[(b >> 6) as usize] & (1u64 << (b & 63)) != 0
}

#[inline]
fn set_add(s: &mut [u64; 4], lo: u8, hi: u8) {
    for b in lo..=hi {
        s[(b >> 6) as usize] |= 1u64 << (b & 63);
    }
}

const MAX_INSTS: usize = 4_000_000;

struct Compiler {
    insts: Vec<Inst>,
    sets: Vec<[u64; 4]>,
    guard: bool,
    nloops: usize,
}

impl Compiler {
    fn push(&mut self, i: Inst) -> Result<u32, Error> {
        if self.insts.len() >= MAX_INSTS {
            return Err(err("Regular expression too big"));
        }
        self.insts.push(i);
        Ok((self.insts.len() - 1) as u32)
    }

    fn push_set(&mut self, s: [u64; 4], next: u32) -> Result<u32, Error> {
        // A contiguous set becomes a Range.
        let mut lo = None;
        let mut hi = 0u8;
        let mut contiguous = true;
        for b in 0..=255u8 {
            if set_has(&s, b) {
                match lo {
                    None => lo = Some(b),
                    Some(_) if hi as u16 + 1 != b as u16 => {
                        contiguous = false;
                        break;
                    }
                    _ => {}
                }
                hi = b;
            }
        }
        match lo {
            None => self.push(Inst::Fail),
            Some(l) if contiguous => self.push(Inst::Range(l, hi, next)),
            _ => {
                let idx = match self.sets.iter().position(|x| *x == s) {
                    Some(i) => i,
                    None => {
                        self.sets.push(s);
                        self.sets.len() - 1
                    }
                };
                self.push(Inst::Set(idx as u32, next))
            }
        }
    }

    fn alts(&mut self, entries: Vec<u32>) -> Result<u32, Error> {
        let mut it = entries.into_iter().rev();
        let mut e = match it.next() {
            None => return self.push(Inst::Fail),
            Some(e) => e,
        };
        for x in it {
            e = self.push(Inst::Split(x, e))?;
        }
        Ok(e)
    }

    fn c(&mut self, n: &Node, next: u32) -> Result<u32, Error> {
        match n {
            Node::Empty => Ok(next),
            Node::Char(c) => {
                if *c >= RAW {
                    let b = (*c - RAW) as u8;
                    return self.push(Inst::Range(b, b, next));
                }
                let mut buf = [0u8; 4];
                let s = char::from_u32(*c).map(|ch| ch.encode_utf8(&mut buf).len()).unwrap_or(0);
                let mut e = next;
                for &b in buf[..s].iter().rev() {
                    e = self.push(Inst::Range(b, b, e))?;
                }
                Ok(e)
            }
            Node::Class(cl) => self.class(cl, next),
            Node::AnyByte => self.push(Inst::Range(0, 255, next)),
            Node::Cat(v) => {
                let mut e = next;
                for x in v.iter().rev() {
                    e = self.c(x, e)?;
                }
                Ok(e)
            }
            Node::Alt(v) => {
                if v.len() >= 3 {
                    if let Some(seqs) = v.iter().map(lit_seq).collect::<Option<Vec<_>>>() {
                        return self.trie(&seqs, next);
                    }
                }
                let mut entries = Vec::with_capacity(v.len());
                for b in v {
                    entries.push(self.c(b, next)?);
                }
                self.alts(entries)
            }
            Node::Repeat(x, mn, mx) => self.repeat(x, *mn, *mx, next),
            Node::Group(idx, x) => {
                let end = self.push(Inst::Save(2 * idx + 1, next))?;
                let body = self.c(x, end)?;
                self.push(Inst::Save(2 * idx, body))
            }
            Node::Backref(g) => self.push(Inst::Backref(*g, next)),
            Node::Look(l) => self.push(Inst::Look(*l, next)),
        }
    }

    fn star(&mut self, x: &Node, next: u32) -> Result<u32, Error> {
        let guard = self.guard && nullable(x);
        let l = self.push(Inst::Split(0, 0))?;
        let k = self.nloops as u32;
        if guard {
            self.nloops += 1;
        }
        let bnext = if guard { self.push(Inst::LoopCheck(k, l))? } else { l };
        let mut body = self.c(x, bnext)?;
        if guard {
            body = self.push(Inst::LoopMark(k, body))?;
        }
        self.insts[l as usize] = Inst::Split(body, next);
        Ok(l)
    }

    fn repeat(&mut self, x: &Node, mn: u32, mx: Option<u32>, next: u32) -> Result<u32, Error> {
        match (mn, mx) {
            (_, Some(0)) => Ok(next),
            (0, None) => self.star(x, next),
            (1, None) if !(self.guard && nullable(x)) => {
                let l = self.push(Inst::Split(0, 0))?;
                let body = self.c(x, l)?;
                self.insts[l as usize] = Inst::Split(body, next);
                Ok(body)
            }
            (mn, None) => {
                let mut e = self.star(x, next)?;
                for _ in 0..mn {
                    e = self.c(x, e)?;
                }
                Ok(e)
            }
            (mn, Some(mx)) => {
                let mut e = next;
                for _ in 0..(mx - mn) {
                    let b = self.c(x, e)?;
                    e = self.push(Inst::Split(b, next))?;
                }
                for _ in 0..mn {
                    e = self.c(x, e)?;
                }
                Ok(e)
            }
        }
    }

    /// Compile a class: one byte-set alternative for single bytes plus
    /// UTF-8 sequences for multibyte characters and invalid units.
    fn class(&mut self, cl: &Class, next: u32) -> Result<u32, Error> {
        let mut cl = cl.clone();
        cl.normalize();
        let mut alts = Vec::new();
        let mut set = [0u64; 4];
        for &(lo, hi) in &cl.ranges {
            if lo < 0x80 {
                set_add(&mut set, lo as u8, hi.min(0x7F) as u8);
            }
        }
        for i in 0..128usize {
            if cl.raw[i / 64] & (1 << (i % 64)) != 0 {
                set_add(&mut set, 0x80 + i as u8, 0x80 + i as u8);
            }
        }
        if cl.invalid {
            set_add(&mut set, 0x80, 0xC1);
            set_add(&mut set, 0xF5, 0xFF);
        }
        if set != [0; 4] {
            alts.push(self.push_set(set, next)?);
        }
        let has_nonascii = cl.ranges.last().is_some_and(|r| r.1 >= 0x80);
        if has_nonascii {
            if cl.covers_all_nonascii() {
                let k1 = self.push(Inst::Range(0x80, 0xBF, next))?;
                let k2 = self.push(Inst::Range(0x80, 0xBF, k1))?;
                let k3 = self.push(Inst::Range(0x80, 0xBF, k2))?;
                alts.push(self.push(Inst::Range(0xC2, 0xDF, k1))?);
                alts.push(self.push(Inst::Range(0xE0, 0xEF, k2))?);
                alts.push(self.push(Inst::Range(0xF0, 0xF4, k3))?);
            } else {
                let mut seqs = Vec::new();
                utf8_sequences(&cl.ranges, &mut seqs);
                for s in seqs {
                    let mut e = next;
                    for &(lo, hi) in s.iter().rev() {
                        e = self.push(Inst::Range(lo, hi, e))?;
                    }
                    alts.push(e);
                }
            }
        }
        if cl.invalid {
            let nc = self.push(Inst::Look(Look::NotContNext, next))?;
            alts.push(self.push(Inst::Range(0xC2, 0xF4, nc))?);
            let t1 = self.push(Inst::Range(0x80, 0xBF, nc))?;
            alts.push(self.push(Inst::Range(0xE0, 0xF4, t1))?);
            let t2a = self.push(Inst::Range(0x80, 0xBF, nc))?;
            let t2b = self.push(Inst::Range(0x80, 0xBF, t2a))?;
            alts.push(self.push(Inst::Range(0xF0, 0xF4, t2b))?);
        }
        self.alts(alts)
    }

    /// Alternation of literal byte-set sequences, compiled as a trie.
    fn trie(&mut self, seqs: &[Vec<[u64; 4]>], next: u32) -> Result<u32, Error> {
        struct T {
            kids: Vec<([u64; 4], usize)>,
            term: bool,
        }
        let mut nodes = vec![T { kids: Vec::new(), term: false }];
        for s in seqs {
            let mut cur = 0;
            for set in s {
                let found = nodes[cur].kids.iter().find(|(k, _)| k == set).map(|&(_, i)| i);
                cur = match found {
                    Some(i) => i,
                    None => {
                        nodes.push(T { kids: Vec::new(), term: false });
                        let i = nodes.len() - 1;
                        nodes[cur].kids.push((*set, i));
                        i
                    }
                };
            }
            nodes[cur].term = true;
        }
        // Compile bottom-up (children have larger indices).
        let mut entry = vec![0u32; nodes.len()];
        for i in (0..nodes.len()).rev() {
            let mut alts = Vec::new();
            if nodes[i].term {
                alts.push(next);
            }
            for k in 0..nodes[i].kids.len() {
                let (set, child) = nodes[i].kids[k];
                alts.push(self.push_set(set, entry[child])?);
            }
            entry[i] = self.alts(alts)?;
        }
        Ok(entry[0])
    }
}

/// A literal as a sequence of single-byte sets (for trie building).
fn lit_seq(n: &Node) -> Option<Vec<[u64; 4]>> {
    fn one(b: u8) -> [u64; 4] {
        let mut s = [0u64; 4];
        set_add(&mut s, b, b);
        s
    }
    let mut out = Vec::new();
    fn go(n: &Node, out: &mut Vec<[u64; 4]>) -> bool {
        match n {
            Node::Empty => true,
            Node::Char(c) => {
                if *c >= RAW {
                    out.push(one((*c - RAW) as u8));
                } else {
                    let mut buf = [0u8; 4];
                    match char::from_u32(*c) {
                        Some(ch) => {
                            for &b in ch.encode_utf8(&mut buf).as_bytes() {
                                out.push(one(b));
                            }
                        }
                        None => return false,
                    }
                }
                true
            }
            Node::Class(cl) => {
                if cl.invalid || cl.raw != [0; 2] || cl.ranges.is_empty() || cl.ranges.iter().any(|r| r.1 >= 0x80) {
                    return false;
                }
                let mut s = [0u64; 4];
                for &(lo, hi) in &cl.ranges {
                    set_add(&mut s, lo as u8, hi as u8);
                }
                out.push(s);
                true
            }
            Node::Cat(v) => v.iter().all(|x| go(x, out)),
            _ => false,
        }
    }
    if go(n, &mut out) { Some(out) } else { None }
}

/// Can `n` match the empty string (ignoring assertions)?
pub(crate) fn nullable(n: &Node) -> bool {
    match n {
        Node::Empty | Node::Look(_) => true,
        Node::Backref(_) => true,
        Node::Char(_) | Node::Class(_) | Node::AnyByte => false,
        Node::Cat(v) => v.iter().all(nullable),
        Node::Alt(v) => v.iter().any(nullable),
        Node::Repeat(x, mn, _) => *mn == 0 || nullable(x),
        Node::Group(_, x) => nullable(x),
    }
}

pub(crate) fn compile(node: &Node, ngroups: u32, icase: bool, backrefs: bool, eol: u8) -> Result<Prog, Error> {
    let mut c = Compiler { insts: Vec::new(), sets: Vec::new(), guard: backrefs, nloops: 0 };
    let m = c.push(Inst::Match)?;
    let s1 = c.push(Inst::Save(1, m))?;
    let body = c.c(node, s1)?;
    let start = c.push(Inst::Save(0, body))?;
    let (first, nullable) = analyze_first(&c.insts, &c.sets, start);
    let any_prefix = !nullable && (0x80..=0xBFu8).all(|b| !first[b as usize]);
    let l = c.push(Inst::Split(0, 0))?;
    let x = if any_prefix {
        c.push(Inst::Range(0, 255, l))?
    } else {
        let mut cl = Class::full();
        cl.normalize();
        c.class(&cl, l)?
    };
    c.insts[l as usize] = Inst::Split(start, x);
    let ustart = l;

    let mut looks = 0u32;
    for i in &c.insts {
        if let Inst::Look(l, _) = i {
            looks |= l.bit();
        }
    }
    let word_looks = Look::WordB.bit()
        | Look::NotWordB.bit()
        | Look::WordStart.bit()
        | Look::WordEnd.bit()
        | Look::NotWordPrev.bit()
        | Look::NotWordNext.bit();
    let mut flag_mask = 0u8;
    if looks & (Look::Start.bit() | Look::LineStart.bit()) != 0 {
        flag_mask |= F_START;
    }
    if looks & Look::LineStart.bit() != 0 {
        flag_mask |= F_NL;
    }
    if looks & word_looks != 0 {
        flag_mask |= F_WORD;
    }

    // Byte classes.
    let mut bound = [false; 257];
    let mut mark = |lo: usize, hi: usize| {
        bound[lo] = true;
        bound[hi + 1] = true;
    };
    for i in &c.insts {
        match *i {
            Inst::Range(lo, hi, _) => mark(lo as usize, hi as usize),
            Inst::Set(s, _) => {
                let s = &c.sets[s as usize];
                for b in 0..256usize {
                    if set_has(s, b as u8) {
                        mark(b, b);
                    }
                }
            }
            _ => {}
        }
    }
    if looks & (Look::LineStart.bit() | Look::LineEnd.bit()) != 0 {
        mark(eol as usize, eol as usize);
    }
    if flag_mask & F_WORD != 0 {
        for b in 0..256usize {
            if is_word_byte(b as u8) {
                mark(b, b);
            }
        }
    }
    if looks & Look::NotContNext.bit() != 0 {
        mark(0x80, 0xBF);
    }
    let mut classes = [0u8; 256];
    let mut reps = Vec::new();
    let mut cls: i32 = -1;
    for b in 0..256usize {
        if b == 0 || bound[b] {
            cls += 1;
            reps.push(b as u8);
        }
        classes[b] = cls as u8;
    }
    let nclasses = (cls + 1) as usize;

    Ok(Prog {
        insts: c.insts,
        sets: c.sets,
        start,
        ustart,
        nslots: 2 * (ngroups as usize + 1),
        nloops: c.nloops,
        classes,
        nclasses,
        reps,
        first,
        nullable,
        any_prefix,
        icase,
        flag_mask,
        eol,
    })
}

fn analyze_first(insts: &[Inst], sets: &[[u64; 4]], start: u32) -> ([bool; 256], bool) {
    let mut first = [false; 256];
    let mut nullable = false;
    let mut seen = vec![false; insts.len()];
    let mut stack = vec![start];
    while let Some(pc) = stack.pop() {
        if seen[pc as usize] {
            continue;
        }
        seen[pc as usize] = true;
        match insts[pc as usize] {
            Inst::Range(lo, hi, _) => {
                for b in lo..=hi {
                    first[b as usize] = true;
                }
            }
            Inst::Set(s, _) => {
                for b in 0..=255u8 {
                    if set_has(&sets[s as usize], b) {
                        first[b as usize] = true;
                    }
                }
            }
            Inst::Split(x, y) => {
                stack.push(y);
                stack.push(x);
            }
            Inst::Save(_, n) | Inst::Look(_, n) | Inst::LoopMark(_, n) | Inst::LoopCheck(_, n) => stack.push(n),
            Inst::Backref(_, n) => {
                first = [true; 256];
                stack.push(n);
            }
            Inst::Match => nullable = true,
            Inst::Fail => {}
        }
    }
    (first, nullable)
}

// ---------------------------------------------------------------------------
// Literal analysis

#[derive(Clone, Debug, Default)]
pub(crate) struct LitInfo {
    /// The node always matches exactly this string (ignoring assertions).
    pub exact: Option<Vec<u8>>,
    pub prefix: Vec<u8>,
    pub suffix: Vec<u8>,
    /// A string every match contains.
    pub req: Vec<u8>,
}

const LIT_CAP: usize = 256;

fn char_bytes(c: u32) -> Option<Vec<u8>> {
    if c >= RAW {
        return Some(vec![(c - RAW) as u8]);
    }
    let mut buf = [0u8; 4];
    char::from_u32(c).map(|ch| ch.encode_utf8(&mut buf).as_bytes().to_vec())
}

fn longest(a: Vec<u8>, b: Vec<u8>) -> Vec<u8> {
    if b.len() > a.len() { b } else { a }
}

fn cap(mut v: Vec<u8>) -> Vec<u8> {
    v.truncate(LIT_CAP);
    v
}

fn common_prefix(a: &[u8], b: &[u8]) -> Vec<u8> {
    a.iter().zip(b).take_while(|(x, y)| x == y).map(|(x, _)| *x).collect()
}

fn common_suffix(a: &[u8], b: &[u8]) -> Vec<u8> {
    let n = a.iter().rev().zip(b.iter().rev()).take_while(|(x, y)| x == y).count();
    a[a.len() - n..].to_vec()
}

pub(crate) fn lit_info(n: &Node) -> LitInfo {
    let none = LitInfo::default();
    let exact = |s: Vec<u8>| LitInfo { exact: Some(s.clone()), prefix: s.clone(), suffix: s.clone(), req: s };
    match n {
        Node::Empty | Node::Look(_) => exact(Vec::new()),
        Node::Char(c) => match char_bytes(*c) {
            Some(b) => exact(b),
            None => none,
        },
        Node::Class(cl) => match cl.single_char().and_then(char_bytes) {
            Some(b) => exact(b),
            None => none,
        },
        Node::AnyByte | Node::Backref(_) => none,
        Node::Group(_, x) => lit_info(x),
        Node::Cat(v) => {
            let mut acc = exact(Vec::new());
            for x in v {
                let b = lit_info(x);
                let ex = match (&acc.exact, &b.exact) {
                    (Some(p), Some(q)) if p.len() + q.len() <= LIT_CAP => Some([&p[..], &q[..]].concat()),
                    _ => None,
                };
                let prefix = match &acc.exact {
                    Some(p) => cap([&p[..], &b.prefix[..]].concat()),
                    None => acc.prefix.clone(),
                };
                let suffix = match &b.exact {
                    Some(q) => {
                        let s = [&acc.suffix[..], &q[..]].concat();
                        s[s.len().saturating_sub(LIT_CAP)..].to_vec()
                    }
                    None => b.suffix.clone(),
                };
                let mid = cap([&acc.suffix[..], &b.prefix[..]].concat());
                let req = longest(longest(acc.req.clone(), b.req.clone()), mid);
                let req = longest(req, ex.clone().unwrap_or_default());
                acc = LitInfo { exact: ex, prefix, suffix, req };
            }
            acc
        }
        Node::Alt(v) => {
            let infos: Vec<LitInfo> = v.iter().map(lit_info).collect();
            let mut it = infos.iter();
            let f = match it.next() {
                None => return none,
                Some(f) => f.clone(),
            };
            let (mut pre, mut suf) = (f.prefix.clone(), f.suffix.clone());
            let mut all_exact_eq = f.exact.is_some();
            for i in it {
                pre = common_prefix(&pre, &i.prefix);
                suf = common_suffix(&suf, &i.suffix);
                if i.exact != f.exact {
                    all_exact_eq = false;
                }
            }
            if all_exact_eq {
                return f;
            }
            let req = longest(pre.clone(), suf.clone());
            LitInfo { exact: None, prefix: pre, suffix: suf, req }
        }
        Node::Repeat(x, mn, mx) => {
            if *mn == 0 {
                return none;
            }
            let b = lit_info(x);
            match &b.exact {
                Some(e) => {
                    let rep = cap(e.repeat(*mn as usize));
                    let exact = if *mx == Some(*mn) && e.len() * (*mn as usize) <= LIT_CAP { Some(rep.clone()) } else { None };
                    let suffix = rep.clone();
                    LitInfo { exact, prefix: rep.clone(), suffix, req: rep }
                }
                None => LitInfo { exact: None, prefix: b.prefix, suffix: b.suffix, req: b.req },
            }
        }
    }
}

/// The exact literal if the node is a plain string without assertions,
/// groups or classes.
pub(crate) fn pure_literal(n: &Node, out: &mut Vec<u8>) -> bool {
    match n {
        Node::Empty => true,
        Node::Char(c) => match char_bytes(*c) {
            Some(b) => {
                out.extend_from_slice(&b);
                true
            }
            None => false,
        },
        Node::Class(cl) => match cl.single_char().and_then(char_bytes) {
            Some(b) => {
                out.extend_from_slice(&b);
                true
            }
            None => false,
        },
        Node::Cat(v) => v.iter().all(|x| pure_literal(x, out)),
        _ => false,
    }
}

/// Does every match begin with `Look::Start`?
pub(crate) fn anchored_start(n: &Node) -> bool {
    match n {
        Node::Look(Look::Start) => true,
        Node::Group(_, x) => anchored_start(x),
        Node::Cat(v) => {
            for x in v {
                match x {
                    Node::Empty => continue,
                    _ => return anchored_start(x),
                }
            }
            false
        }
        Node::Alt(v) => !v.is_empty() && v.iter().all(anchored_start),
        Node::Repeat(x, mn, _) => *mn >= 1 && anchored_start(x),
        _ => false,
    }
}

/// Replace backreferences by "any string" (for a DFA prefilter).
pub(crate) fn relax(n: &Node) -> Node {
    match n {
        Node::Backref(_) => Node::Repeat(Box::new(Node::AnyByte), 0, None),
        Node::Cat(v) => Node::Cat(v.iter().map(relax).collect()),
        Node::Alt(v) => Node::Alt(v.iter().map(relax).collect()),
        Node::Repeat(x, a, b) => Node::Repeat(Box::new(relax(x)), *a, *b),
        Node::Group(i, x) => Node::Group(*i, Box::new(relax(x))),
        other => other.clone(),
    }
}
