//! NFA simulations: a Pike VM (leftmost-longest, with captures; linear time)
//! and a backtracker used only for patterns containing backreferences.

use crate::class::fold;
use crate::dfa::SparseSet;
use crate::parse::{decode, Look};
use crate::prog::{is_word_byte, set_has, Inst, Prog};

pub(crate) const NONE: usize = usize::MAX;

/// Length of the character unit starting at `i` (a valid UTF-8 sequence, a
/// truncated sequence, or a single invalid byte).
#[inline]
pub(crate) fn unit_len(t: &[u8], i: usize) -> usize {
    let b = t[i];
    if b < 0x80 {
        return 1;
    }
    let need = match b {
        0xC2..=0xDF => 1,
        0xE0..=0xEF => 2,
        0xF0..=0xF4 => 3,
        _ => return 1,
    };
    let mut k = 0;
    while k < need && i + 1 + k < t.len() && (0x80..=0xBF).contains(&t[i + 1 + k]) {
        k += 1;
    }
    1 + k
}

#[inline]
pub(crate) fn look_at(l: Look, t: &[u8], pos: usize, eol: u8) -> bool {
    let prev = if pos > 0 { Some(t[pos - 1]) } else { None };
    let next = t.get(pos).copied();
    let pw = matches!(prev, Some(b) if is_word_byte(b));
    let nw = matches!(next, Some(b) if is_word_byte(b));
    match l {
        Look::Start => pos == 0,
        Look::End => next.is_none(),
        Look::LineStart => prev.is_none_or(|b| b == eol),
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

struct Threads {
    set: SparseSet,
    caps: Vec<usize>,
}

impl Threads {
    fn new(n: usize, nslots: usize) -> Threads {
        Threads { set: SparseSet::new(n), caps: vec![NONE; n * nslots] }
    }
}

enum Frame {
    Explore(u32),
    Restore(u32, usize),
}

pub(crate) struct PikeCache {
    clist: Threads,
    nlist: Threads,
    stack: Vec<Frame>,
    scratch: Vec<usize>,
}

impl PikeCache {
    pub fn new(prog: &Prog) -> PikeCache {
        let n = prog.insts.len();
        PikeCache {
            clist: Threads::new(n, prog.nslots),
            nlist: Threads::new(n, prog.nslots),
            stack: Vec::new(),
            scratch: vec![NONE; prog.nslots],
        }
    }
}

fn add(prog: &Prog, list: &mut Threads, stack: &mut Vec<Frame>, pc: u32, pos: usize, caps: &mut [usize], text: &[u8]) {
    let ns = prog.nslots;
    stack.push(Frame::Explore(pc));
    while let Some(f) = stack.pop() {
        match f {
            Frame::Restore(slot, v) => caps[slot as usize] = v,
            Frame::Explore(pc) => {
                let mut pc = pc;
                loop {
                    if !list.set.insert(pc) {
                        break;
                    }
                    match prog.insts[pc as usize] {
                        Inst::Split(x, y) => {
                            stack.push(Frame::Explore(y));
                            pc = x;
                        }
                        Inst::Save(slot, n) => {
                            if (slot as usize) < ns {
                                stack.push(Frame::Restore(slot, caps[slot as usize]));
                                caps[slot as usize] = pos;
                            }
                            pc = n;
                        }
                        Inst::Look(l, n) => {
                            if look_at(l, text, pos, prog.eol) {
                                pc = n;
                            } else {
                                break;
                            }
                        }
                        Inst::LoopMark(_, n) | Inst::LoopCheck(_, n) => pc = n,
                        Inst::Range(..) | Inst::Set(..) | Inst::Match => {
                            let o = pc as usize * ns;
                            list.caps[o..o + ns].copy_from_slice(caps);
                            break;
                        }
                        Inst::Backref(..) | Inst::Fail => break,
                    }
                }
            }
        }
    }
}

/// Leftmost-longest search. With `anchored`, only matches starting at
/// `start`; with `end`, only matches ending exactly there (used to recover
/// captures for a span found by the DFA). Returns capture slots.
pub(crate) fn pike(
    prog: &Prog,
    c: &mut PikeCache,
    text: &[u8],
    start: usize,
    anchored: bool,
    end: Option<usize>,
) -> Option<Vec<usize>> {
    let ns = prog.nslots;
    let mut clist = std::mem::replace(&mut c.clist, Threads::new(0, 0));
    let mut nlist = std::mem::replace(&mut c.nlist, Threads::new(0, 0));
    clist.set.clear();
    nlist.set.clear();
    let mut best: Option<Vec<usize>> = None;
    let mut pos = start;
    let mut next_inject = start;
    loop {
        if best.is_none() && pos == next_inject && (!anchored || pos == start) {
            c.scratch.fill(NONE);
            add(prog, &mut clist, &mut c.stack, prog.start, pos, &mut c.scratch, text);
        }
        if pos == next_inject && pos < text.len() {
            next_inject = pos + unit_len(text, pos);
        }
        if clist.set.is_empty() && (best.is_some() || anchored || pos >= text.len()) {
            break;
        }
        nlist.set.clear();
        let b = text.get(pos).copied();
        for i in 0..clist.set.len() {
            let pc = clist.set.get(i);
            let o = pc as usize * ns;
            let tstart = clist.caps[o];
            if let Some(bc) = &best {
                if tstart > bc[0] {
                    continue;
                }
            }
            match prog.insts[pc as usize] {
                Inst::Match => {
                    if let Some(e) = end {
                        if pos != e {
                            continue;
                        }
                    }
                    let take = match &best {
                        None => true,
                        Some(bc) => tstart < bc[0] || (tstart == bc[0] && pos > bc[1]),
                    };
                    if take {
                        let mut v = clist.caps[o..o + ns].to_vec();
                        v[1] = pos;
                        best = Some(v);
                    }
                }
                Inst::Range(lo, hi, n) => {
                    if let Some(b) = b {
                        if lo <= b && b <= hi {
                            c.scratch.copy_from_slice(&clist.caps[o..o + ns]);
                            add(prog, &mut nlist, &mut c.stack, n, pos + 1, &mut c.scratch, text);
                        }
                    }
                }
                Inst::Set(s, n) => {
                    if let Some(b) = b {
                        if set_has(&prog.sets[s as usize], b) {
                            c.scratch.copy_from_slice(&clist.caps[o..o + ns]);
                            add(prog, &mut nlist, &mut c.stack, n, pos + 1, &mut c.scratch, text);
                        }
                    }
                }
                _ => {}
            }
        }
        if pos >= text.len() {
            break;
        }
        if let Some(e) = end {
            if pos >= e {
                break;
            }
        }
        std::mem::swap(&mut clist, &mut nlist);
        pos += 1;
    }
    c.clist = clist;
    c.nlist = nlist;
    best
}

// ---------------------------------------------------------------------------
// Backtracker (backreferences)

enum BtFrame {
    Explore(u32, usize),
    Cap(u32, usize),
    Loop(u32, usize),
}

pub(crate) struct BtCache {
    stack: Vec<BtFrame>,
    caps: Vec<usize>,
    loops: Vec<usize>,
    best: Vec<usize>,
}

impl BtCache {
    pub fn new(prog: &Prog) -> BtCache {
        BtCache { stack: Vec::new(), caps: vec![NONE; prog.nslots], loops: vec![NONE; prog.nloops], best: vec![NONE; prog.nslots] }
    }
}

/// Compare the backreferenced text `t[a..b]` at `pos`; returns the length
/// consumed on success.
fn backref_len(t: &[u8], a: usize, b: usize, pos: usize, icase: bool) -> Option<usize> {
    let r = &t[a..b];
    if !icase {
        return if t.len() - pos >= r.len() && &t[pos..pos + r.len()] == r { Some(r.len()) } else { None };
    }
    let (mut i, mut j) = (0usize, pos);
    while i < r.len() {
        if j >= t.len() {
            return None;
        }
        let x = decode(r, &mut i);
        let y = decode(t, &mut j);
        if x != y && fold(x) != fold(y) {
            return None;
        }
    }
    Some(j - pos)
}

/// Try to match at exactly `p`. With `longest`, explores all paths
/// (within `budget`) and keeps the longest; result in `c.best`.
fn bt_at(prog: &Prog, c: &mut BtCache, text: &[u8], p: usize, longest: bool, budget: &mut u64) -> bool {
    c.caps.fill(NONE);
    c.loops.fill(NONE);
    c.stack.clear();
    c.stack.push(BtFrame::Explore(prog.start, p));
    let mut found = false;
    let mut exhaustive = longest;
    while let Some(f) = c.stack.pop() {
        let (mut pc, mut pos) = match f {
            BtFrame::Cap(s, v) => {
                c.caps[s as usize] = v;
                continue;
            }
            BtFrame::Loop(k, v) => {
                c.loops[k as usize] = v;
                continue;
            }
            BtFrame::Explore(pc, pos) => (pc, pos),
        };
        loop {
            if exhaustive {
                if *budget == 0 {
                    if found {
                        return true;
                    }
                    exhaustive = false;
                } else {
                    *budget -= 1;
                }
            }
            match prog.insts[pc as usize] {
                Inst::Range(lo, hi, n) => match text.get(pos) {
                    Some(&b) if lo <= b && b <= hi => {
                        pc = n;
                        pos += 1;
                    }
                    _ => break,
                },
                Inst::Set(s, n) => match text.get(pos) {
                    Some(&b) if set_has(&prog.sets[s as usize], b) => {
                        pc = n;
                        pos += 1;
                    }
                    _ => break,
                },
                Inst::Split(x, y) => {
                    c.stack.push(BtFrame::Explore(y, pos));
                    pc = x;
                }
                Inst::Save(s, n) => {
                    c.stack.push(BtFrame::Cap(s, c.caps[s as usize]));
                    c.caps[s as usize] = pos;
                    pc = n;
                }
                Inst::Look(l, n) => {
                    if look_at(l, text, pos, prog.eol) {
                        pc = n;
                    } else {
                        break;
                    }
                }
                Inst::Backref(g, n) => {
                    let (a, b) = (c.caps[2 * g as usize], c.caps[2 * g as usize + 1]);
                    if a == NONE || b == NONE || b < a {
                        break;
                    }
                    match backref_len(text, a, b, pos, prog.icase) {
                        Some(l) => {
                            pos += l;
                            pc = n;
                        }
                        None => break,
                    }
                }
                Inst::LoopMark(k, n) => {
                    c.stack.push(BtFrame::Loop(k, c.loops[k as usize]));
                    c.loops[k as usize] = pos;
                    pc = n;
                }
                Inst::LoopCheck(k, n) => {
                    if c.loops[k as usize] == pos {
                        break;
                    }
                    pc = n;
                }
                Inst::Match => {
                    if !found || pos > c.best[1] {
                        c.best.copy_from_slice(&c.caps);
                        c.best[1] = pos;
                        found = true;
                    }
                    if !exhaustive || pos == text.len() {
                        return true;
                    }
                    break;
                }
                Inst::Fail => break,
            }
        }
    }
    found
}

/// Leftmost(-longest) search with backtracking. Returns capture slots.
pub(crate) fn backtrack(prog: &Prog, c: &mut BtCache, text: &[u8], start: usize, longest: bool) -> Option<Vec<usize>> {
    let mut budget: u64 = 2_000_000;
    let mut p = start;
    loop {
        let ok = prog.nullable || (p < text.len() && prog.first[text[p] as usize]);
        if ok && bt_at(prog, c, text, p, longest, &mut budget) {
            return Some(c.best.clone());
        }
        if p >= text.len() {
            return None;
        }
        p += unit_len(text, p);
    }
}
