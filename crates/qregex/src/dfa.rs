//! Lazy (on-demand) DFA over bytes, with look-around assertions resolved at
//! transition time (one byte of lookahead) and a bounded state cache.
//!
//! A DFA state is a sorted set of NFA "kernel" instructions (consumers,
//! `Match`, unresolved `Look`s) plus context flags describing the previous
//! byte. Matches are reported with a one-byte delay: the transition out of a
//! state on byte `b` carries the MATCH tag if a match ends *before* `b`.

use crate::bytes::{memchr, memchr2, memchr3, Finder};
use crate::parse::Look;
use crate::prog::{is_word_byte, set_has, Inst, Prog, F_NL, F_START, F_WORD};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

pub(crate) const UNKNOWN: u32 = u32::MAX;
pub(crate) const MATCH: u32 = 1 << 31;
pub(crate) const DEAD: u32 = 1 << 30;
pub(crate) const ACCEL: u32 = 1 << 29;
pub(crate) const SPECIAL: u32 = 1 << 29;
pub(crate) const ID_MASK: u32 = SPECIAL - 1;

const CACHE_LIMIT: usize = 32 << 20;

#[derive(Debug)]
pub(crate) struct GaveUp;

#[derive(Default)]
pub(crate) struct FxHasher(u64);

impl Hasher for FxHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ b as u64).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
        }
    }
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ i as u64).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn write_usize(&mut self, i: usize) {
        self.0 = (self.0.rotate_left(5) ^ i as u64).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

type FxBuild = BuildHasherDefault<FxHasher>;

pub(crate) struct SparseSet {
    dense: Vec<u32>,
    sparse: Vec<u32>,
}

impl SparseSet {
    pub fn new(n: usize) -> SparseSet {
        SparseSet { dense: Vec::with_capacity(n), sparse: vec![0; n] }
    }
    #[inline]
    pub fn clear(&mut self) {
        self.dense.clear();
    }
    #[inline]
    pub fn contains(&self, x: u32) -> bool {
        let i = self.sparse[x as usize] as usize;
        i < self.dense.len() && self.dense[i] == x
    }
    #[inline]
    pub fn insert(&mut self, x: u32) -> bool {
        if self.contains(x) {
            return false;
        }
        self.sparse[x as usize] = self.dense.len() as u32;
        self.dense.push(x);
        true
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.dense.len()
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.dense.is_empty()
    }
    #[inline]
    pub fn get(&self, i: usize) -> u32 {
        self.dense[i]
    }
}

pub(crate) enum Accel {
    None,
    /// Every match starts with this literal: skip to its next occurrence.
    Prefix(Finder),
    /// The start state loops on every byte except these.
    Bytes(usize, [u8; 3]),
}

pub(crate) struct Dfa {
    pub prog: Prog,
    pub accel: Accel,
    stride: usize,
    /// Kernel of the unanchored start state (without flags).
    ukernel: Vec<u32>,
}

pub(crate) struct DfaCache {
    trans: Vec<u32>,
    keys: Vec<Box<[u32]>>,
    map: HashMap<Box<[u32]>, u32, FxBuild>,
    starts: [u32; 16],
    mem: usize,
    clears: u32,
    last_clear_pos: usize,
    stack: Vec<u32>,
    seen: SparseSet,
    seen2: SparseSet,
    cons: Vec<u32>,
    next: Vec<u32>,
    kbuf: Vec<u32>,
}

#[inline]
fn look_ok(l: Look, flags: u8, next: Option<u8>, eol: u8) -> bool {
    let pw = flags & F_WORD != 0;
    let nw = matches!(next, Some(b) if is_word_byte(b));
    match l {
        Look::Start => flags & F_START != 0,
        Look::End => next.is_none(),
        Look::LineStart => flags & (F_START | F_NL) != 0,
        Look::LineEnd => next.is_none_or(|b| b == eol),
        Look::WordB => pw != nw,
        Look::NotWordB => pw == nw,
        Look::WordStart => !pw && nw,
        Look::WordEnd => pw && !nw,
        Look::NotWordPrev => !pw,
        Look::NotWordNext => !nw,
        Look::NotContNext => !matches!(next, Some(0x80..=0xBF)),
    }
}

impl Dfa {
    pub fn new(prog: Prog, prefix: &[u8]) -> Dfa {
        let stride = prog.nclasses + 1;
        let mut ukernel = Vec::new();
        {
            let mut seen = SparseSet::new(prog.insts.len());
            let mut stack = Vec::new();
            close_into(&prog, prog.ustart, &mut seen, &mut stack, &mut ukernel);
            ukernel.sort_unstable();
        }
        let accel = if prefix.len() >= 2 && !(0x80..=0xBF).contains(&prefix[0]) {
            Accel::Prefix(Finder::new(prefix))
        } else if prog.any_prefix && prog.flag_mask & (F_NL | F_WORD) == 0 && !prog.nullable {
            let bytes: Vec<u8> = (0..=255u8).filter(|&b| prog.first[b as usize]).collect();
            if !bytes.is_empty() && bytes.len() <= 3 {
                let mut a = [0u8; 3];
                a[..bytes.len()].copy_from_slice(&bytes);
                Accel::Bytes(bytes.len(), a)
            } else {
                Accel::None
            }
        } else {
            Accel::None
        };
        Dfa { prog, accel, stride, ukernel }
    }

    pub fn new_cache(&self) -> DfaCache {
        let n = self.prog.insts.len();
        let mut c = DfaCache {
            trans: Vec::new(),
            keys: Vec::new(),
            map: HashMap::default(),
            starts: [UNKNOWN; 16],
            mem: 0,
            clears: 0,
            last_clear_pos: 0,
            stack: Vec::new(),
            seen: SparseSet::new(n),
            seen2: SparseSet::new(n),
            cons: Vec::new(),
            next: Vec::new(),
            kbuf: Vec::new(),
        };
        self.init_cache(&mut c);
        c
    }

    fn init_cache(&self, c: &mut DfaCache) {
        c.trans.clear();
        c.keys.clear();
        c.map.clear();
        c.starts = [UNKNOWN; 16];
        // State 0: dead (never entered; transitions are tagged DEAD).
        c.trans.resize(self.stride, DEAD);
        c.keys.push(Box::new([]));
        c.mem = self.stride * 4;
    }

    fn intern(&self, c: &mut DfaCache, key: &[u32]) -> u32 {
        if let Some(&id) = c.map.get(key) {
            return id;
        }
        let idx = c.keys.len();
        let id = (idx * self.stride) as u32;
        c.trans.resize(c.trans.len() + self.stride, UNKNOWN);
        c.keys.push(key.into());
        c.mem += self.stride * 4 + key.len() * 8 + 64;
        let mut tagged = id;
        if !matches!(self.accel, Accel::None) && key[..key.len() - 1] == self.ukernel[..] {
            tagged |= ACCEL;
        }
        c.map.insert(key.into(), tagged);
        tagged
    }

    #[inline]
    fn start_state(&self, c: &mut DfaCache, text: &[u8], pos: usize, anchored: bool) -> u32 {
        let flags = if pos == 0 {
            F_START
        } else {
            let b = text[pos - 1];
            (if b == self.prog.eol { F_NL } else { 0 }) | (if is_word_byte(b) { F_WORD } else { 0 })
        } & self.prog.flag_mask;
        let si = (anchored as usize) * 8 + flags as usize;
        let v = c.starts[si];
        if v != UNKNOWN {
            return v;
        }
        let mut k = std::mem::take(&mut c.kbuf);
        k.clear();
        c.seen.clear();
        close_into(&self.prog, if anchored { self.prog.start } else { self.prog.ustart }, &mut c.seen, &mut c.stack, &mut k);
        k.sort_unstable();
        k.push(flags as u32);
        let id = self.intern(c, &k);
        c.kbuf = k;
        c.starts[si] = id;
        id
    }

    #[cold]
    #[inline(never)]
    fn clear(&self, c: &mut DfaCache, s: u32, pos: usize) -> Result<u32, GaveUp> {
        c.clears += 1;
        let nstates = c.keys.len();
        if c.clears > 3 && pos.saturating_sub(c.last_clear_pos) < 10 * nstates {
            return Err(GaveUp);
        }
        let key = c.keys[s as usize / self.stride].clone();
        self.init_cache(c);
        c.last_clear_pos = pos;
        Ok(self.intern(c, &key) & ID_MASK)
    }

    /// Compute (and cache) the transition of state `s` on class `cls`.
    #[inline(never)]
    fn compute(&self, c: &mut DfaCache, s: u32, cls: usize, pos: usize) -> Result<u32, GaveUp> {
        let mut s = s;
        if c.mem > CACHE_LIMIT {
            s = self.clear(c, s, pos)?;
        }
        let prog = &self.prog;
        let mut key = std::mem::take(&mut c.kbuf);
        key.clear();
        key.extend_from_slice(&c.keys[s as usize / self.stride]);
        let flags = key.pop().unwrap_or(0) as u8;
        let b: Option<u8> = if cls == prog.nclasses { None } else { Some(prog.reps[cls]) };
        c.seen.clear();
        c.cons.clear();
        let mut is_match = false;
        for &pc in &key {
            c.stack.push(pc);
            while let Some(pc) = c.stack.pop() {
                if !c.seen.insert(pc) {
                    continue;
                }
                match prog.insts[pc as usize] {
                    Inst::Range(..) | Inst::Set(..) => c.cons.push(pc),
                    Inst::Match => is_match = true,
                    Inst::Look(l, n) => {
                        if look_ok(l, flags, b, prog.eol) {
                            c.stack.push(n);
                        }
                    }
                    Inst::Split(x, y) => {
                        c.stack.push(y);
                        c.stack.push(x);
                    }
                    Inst::Save(_, n) | Inst::LoopMark(_, n) | Inst::LoopCheck(_, n) => c.stack.push(n),
                    Inst::Backref(..) | Inst::Fail => {}
                }
            }
        }
        let m = if is_match { MATCH } else { 0 };
        let result = match b {
            None => DEAD | m,
            Some(b) => {
                c.seen2.clear();
                let mut next = std::mem::take(&mut c.next);
                next.clear();
                for i in 0..c.cons.len() {
                    let pc = c.cons[i];
                    let target = match prog.insts[pc as usize] {
                        Inst::Range(lo, hi, n) if lo <= b && b <= hi => n,
                        Inst::Set(si, n) if set_has(&prog.sets[si as usize], b) => n,
                        _ => continue,
                    };
                    close_into(prog, target, &mut c.seen2, &mut c.stack, &mut next);
                }
                let r = if next.is_empty() {
                    DEAD | m
                } else {
                    next.sort_unstable();
                    let nf = ((if b == prog.eol { F_NL } else { 0 }) | (if is_word_byte(b) { F_WORD } else { 0 })) & prog.flag_mask;
                    next.push(nf as u32);
                    self.intern(c, &next) | m
                };
                c.next = next;
                r
            }
        };
        c.trans[s as usize + cls] = result;
        c.kbuf = key;
        Ok(result)
    }

    #[inline(never)]
    fn accel(&self, c: &mut DfaCache, text: &[u8], pos: usize, s: u32) -> Option<(u32, usize)> {
        match &self.accel {
            Accel::None => Some((s, pos)),
            Accel::Prefix(f) => match f.find(&text[pos..]) {
                None => None,
                Some(0) => Some((s, pos)),
                Some(k) => {
                    let q = pos + k;
                    Some((self.start_state(c, text, q, false) & ID_MASK, q))
                }
            },
            Accel::Bytes(n, b) => {
                let h = &text[pos..];
                let r = match n {
                    1 => memchr(b[0], h),
                    2 => memchr2(b[0], b[1], h),
                    _ => memchr3(b[0], b[1], b[2], h),
                };
                match r {
                    Some(k) if k == 0 || self.prog.flag_mask == 0 => Some((s, pos + k)),
                    // No longer where `^` matches.
                    Some(k) => Some((self.start_state(c, text, pos + k, false) & ID_MASK, pos + k)),
                    None => None,
                }
            }
        }
    }

    /// End of the earliest match starting at or after `start`.
    pub fn earliest(&self, c: &mut DfaCache, text: &[u8], start: usize, anchored: bool) -> Result<Option<usize>, GaveUp> {
        c.clears = 0;
        c.last_clear_pos = start;
        let len = text.len();
        let mut pos = start;
        let mut s = self.start_state(c, text, start, anchored);
        if s & ACCEL != 0 {
            match self.accel(c, text, pos, s & ID_MASK) {
                None => return Ok(None),
                Some((s2, p2)) => {
                    s = s2;
                    pos = p2;
                }
            }
        }
        let classes = &self.prog.classes;
        loop {
            let v;
            {
                let trans = &c.trans[..];
                loop {
                    if pos >= len {
                        return self.eot(c, s, len).map(|m| if m { Some(len) } else { None });
                    }
                    let x = trans[s as usize + classes[text[pos] as usize] as usize];
                    if x >= SPECIAL {
                        v = x;
                        break;
                    }
                    s = x;
                    pos += 1;
                }
            }
            let v = if v == UNKNOWN { self.compute(c, s, classes[text[pos] as usize] as usize, pos)? } else { v };
            if v & MATCH != 0 {
                return Ok(Some(pos));
            }
            if v & DEAD != 0 {
                return Ok(None);
            }
            pos += 1;
            if v & ACCEL != 0 {
                match self.accel(c, text, pos, v & ID_MASK) {
                    None => return Ok(None),
                    Some((s2, p2)) => {
                        s = s2;
                        pos = p2;
                    }
                }
            } else {
                s = v;
            }
        }
    }

    fn eot(&self, c: &mut DfaCache, s: u32, pos: usize) -> Result<bool, GaveUp> {
        let eot = self.prog.nclasses;
        let mut v = c.trans[s as usize + eot];
        if v == UNKNOWN {
            v = self.compute(c, s, eot, pos)?;
        }
        Ok(v & MATCH != 0)
    }

    /// End of the longest match anchored at `start`. `budget` is decreased
    /// by the number of bytes scanned.
    pub fn longest(&self, c: &mut DfaCache, text: &[u8], start: usize, budget: &mut usize) -> Result<Option<usize>, GaveUp> {
        c.clears = 0;
        c.last_clear_pos = start;
        let len = text.len();
        let mut pos = start;
        let mut s = self.start_state(c, text, start, true) & ID_MASK;
        let mut last = None;
        let classes = &self.prog.classes;
        loop {
            let v;
            {
                let trans = &c.trans[..];
                loop {
                    if pos >= len {
                        *budget = budget.saturating_sub(pos - start + 1);
                        if self.eot(c, s, len)? {
                            last = Some(len);
                        }
                        return Ok(last);
                    }
                    let x = trans[s as usize + classes[text[pos] as usize] as usize];
                    if x >= SPECIAL {
                        v = x;
                        break;
                    }
                    s = x;
                    pos += 1;
                }
            }
            let v = if v == UNKNOWN { self.compute(c, s, classes[text[pos] as usize] as usize, pos)? } else { v };
            if v & MATCH != 0 {
                last = Some(pos);
            }
            if v & DEAD != 0 {
                *budget = budget.saturating_sub(pos - start + 1);
                return Ok(last);
            }
            s = v & ID_MASK;
            pos += 1;
        }
    }
}

/// Epsilon closure of `pc`, not following assertions; appends consumers,
/// `Match` and `Look` instructions to `out`.
pub(crate) fn close_into(prog: &Prog, pc: u32, seen: &mut SparseSet, stack: &mut Vec<u32>, out: &mut Vec<u32>) {
    stack.push(pc);
    while let Some(pc) = stack.pop() {
        if !seen.insert(pc) {
            continue;
        }
        match prog.insts[pc as usize] {
            Inst::Split(x, y) => {
                stack.push(y);
                stack.push(x);
            }
            Inst::Save(_, n) | Inst::LoopMark(_, n) | Inst::LoopCheck(_, n) => stack.push(n),
            Inst::Range(..) | Inst::Set(..) | Inst::Match | Inst::Look(..) => out.push(pc),
            Inst::Backref(..) | Inst::Fail => {}
        }
    }
}
