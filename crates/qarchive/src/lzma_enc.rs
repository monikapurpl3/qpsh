//! LZMA/LZMA2 encoding: range encoder, hash-chain match finder, xz's
//! fast-mode parsing heuristics, LZMA2 chunking.

const PROB_INIT: u16 = 1024;
const NUM_STATES: usize = 12;
const POS_STATES_MAX: usize = 16;
const END_POS_MODEL_INDEX: u32 = 14;
const NUM_FULL_DISTANCES: usize = 128;
const ALIGN_BITS: u32 = 4;
const MATCH_LEN_MIN: usize = 2;
pub const MATCH_LEN_MAX: usize = 273;
const REPS: usize = 4;

// ------------------------------------------------------------ range encoder

pub struct RangeEnc {
    low: u64,
    range: u32,
    cache: u8,
    cache_size: u64,
    pub out: Vec<u8>,
}

impl RangeEnc {
    pub fn new() -> RangeEnc {
        RangeEnc { low: 0, range: 0xFFFF_FFFF, cache: 0, cache_size: 1, out: Vec::with_capacity(1 << 16) }
    }

    #[inline(always)]
    fn shift_low(&mut self) {
        if (self.low as u32) < 0xFF00_0000 || (self.low >> 32) != 0 {
            let carry = (self.low >> 32) as u8;
            let mut temp = self.cache;
            loop {
                self.out.push(temp.wrapping_add(carry));
                temp = 0xFF;
                self.cache_size -= 1;
                if self.cache_size == 0 {
                    break;
                }
            }
            self.cache = (self.low >> 24) as u8;
        }
        self.cache_size += 1;
        self.low = (self.low & 0x00FF_FFFF) << 8;
    }

    #[inline(always)]
    fn bit(&mut self, p: &mut u16, b: u32) {
        let bound = (self.range >> 11) * *p as u32;
        if b == 0 {
            self.range = bound;
            *p += (2048 - *p) >> 5;
        } else {
            self.low += bound as u64;
            self.range -= bound;
            *p -= *p >> 5;
        }
        while self.range < (1 << 24) {
            self.range <<= 8;
            self.shift_low();
        }
    }

    #[inline(always)]
    fn direct(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            self.range >>= 1;
            if (v >> i) & 1 != 0 {
                self.low += self.range as u64;
            }
            while self.range < (1 << 24) {
                self.range <<= 8;
                self.shift_low();
            }
        }
    }

    #[inline(always)]
    fn tree(&mut self, probs: &mut [u16], bits: u32, v: u32) {
        let mut m = 1usize;
        for i in (0..bits).rev() {
            let b = (v >> i) & 1;
            self.bit(&mut probs[m], b);
            m = (m << 1) | b as usize;
        }
    }

    #[inline(always)]
    fn tree_rev(&mut self, probs: &mut [u16], base: usize, bits: u32, mut v: u32) {
        let mut m = 1usize;
        for _ in 0..bits {
            let b = v & 1;
            v >>= 1;
            self.bit(&mut probs[base + m - 1], b);
            m = (m << 1) | b as usize;
        }
    }

    /// Bytes the encoder will have written once flushed.
    pub fn pending(&self) -> usize {
        self.out.len() + self.cache_size as usize + 4
    }

    pub fn finish(mut self) -> Vec<u8> {
        for _ in 0..5 {
            self.shift_low();
        }
        self.out
    }
}

// ------------------------------------------------------------ model

#[derive(Clone)]
struct LenEnc {
    choice: u16,
    choice2: u16,
    low: [[u16; 8]; POS_STATES_MAX],
    mid: [[u16; 8]; POS_STATES_MAX],
    high: [u16; 256],
}

impl LenEnc {
    fn new() -> LenEnc {
        LenEnc { choice: PROB_INIT, choice2: PROB_INIT, low: [[PROB_INIT; 8]; POS_STATES_MAX], mid: [[PROB_INIT; 8]; POS_STATES_MAX], high: [PROB_INIT; 256] }
    }
    #[inline(always)]
    fn encode(&mut self, rc: &mut RangeEnc, len: usize, ps: usize) {
        let l = (len - MATCH_LEN_MIN) as u32;
        if l < 8 {
            rc.bit(&mut self.choice, 0);
            rc.tree(&mut self.low[ps], 3, l);
        } else if l < 16 {
            rc.bit(&mut self.choice, 1);
            rc.bit(&mut self.choice2, 0);
            rc.tree(&mut self.mid[ps], 3, l - 8);
        } else {
            rc.bit(&mut self.choice, 1);
            rc.bit(&mut self.choice2, 1);
            rc.tree(&mut self.high, 8, l - 16);
        }
    }
}

#[derive(Clone)]
pub struct Model {
    lc: u32,
    lp: u32,
    pb: u32,
    literal: Vec<u16>,
    is_match: [[u16; POS_STATES_MAX]; NUM_STATES],
    is_rep: [u16; NUM_STATES],
    is_rep0: [u16; NUM_STATES],
    is_rep1: [u16; NUM_STATES],
    is_rep2: [u16; NUM_STATES],
    is_rep0_long: [[u16; POS_STATES_MAX]; NUM_STATES],
    pos_slot: [[u16; 64]; 4],
    pos_special: [u16; NUM_FULL_DISTANCES - END_POS_MODEL_INDEX as usize],
    align: [u16; 1 << ALIGN_BITS],
    len: LenEnc,
    rep_len: LenEnc,
    state: usize,
    reps: [u32; REPS],
}

impl Model {
    pub fn new(lc: u32, lp: u32, pb: u32) -> Model {
        Model {
            lc,
            lp,
            pb,
            literal: vec![PROB_INIT; 0x300 << (lc + lp)],
            is_match: [[PROB_INIT; POS_STATES_MAX]; NUM_STATES],
            is_rep: [PROB_INIT; NUM_STATES],
            is_rep0: [PROB_INIT; NUM_STATES],
            is_rep1: [PROB_INIT; NUM_STATES],
            is_rep2: [PROB_INIT; NUM_STATES],
            is_rep0_long: [[PROB_INIT; POS_STATES_MAX]; NUM_STATES],
            pos_slot: [[PROB_INIT; 64]; 4],
            pos_special: [PROB_INIT; NUM_FULL_DISTANCES - END_POS_MODEL_INDEX as usize],
            align: [PROB_INIT; 1 << ALIGN_BITS],
            len: LenEnc::new(),
            rep_len: LenEnc::new(),
            state: 0,
            reps: [0; REPS],
        }
    }

    fn literal(&mut self, rc: &mut RangeEnc, data: &[u8], pos: usize, dict_start: usize) {
        let ps = pos & ((1 << self.pb) - 1);
        rc.bit(&mut self.is_match[self.state][ps], 0);
        let prev = if pos > dict_start { data[pos - 1] as usize } else { 0 };
        let base = 0x300 * (((pos & ((1 << self.lp) - 1)) << self.lc) + (prev >> (8 - self.lc)));
        let probs = &mut self.literal[base..base + 0x300];
        let cur = data[pos] as u32;
        if self.state < 7 {
            rc.tree(probs, 8, cur);
        } else {
            let mut mb = data[pos - self.reps[0] as usize - 1] as u32;
            let mut offs = 0x100u32;
            let mut sym = 1u32;
            for i in (0..8).rev() {
                let b = (cur >> i) & 1;
                mb <<= 1;
                let mbit = mb & offs;
                rc.bit(&mut probs[(offs + mbit + sym) as usize], b);
                sym = (sym << 1) | b;
                offs &= if b == 0 { !mbit } else { mbit };
            }
        }
        self.state = if self.state < 4 {
            0
        } else if self.state < 10 {
            self.state - 3
        } else {
            self.state - 6
        };
    }

    fn matched(&mut self, rc: &mut RangeEnc, pos: usize, dist: u32, len: usize) {
        let ps = pos & ((1 << self.pb) - 1);
        rc.bit(&mut self.is_match[self.state][ps], 1);
        rc.bit(&mut self.is_rep[self.state], 0);
        self.len.encode(rc, len, ps);
        let ls = (len - MATCH_LEN_MIN).min(3);
        let slot = dist_slot(dist);
        rc.tree(&mut self.pos_slot[ls], 6, slot);
        if slot >= 4 {
            let fb = (slot >> 1) - 1;
            let base = (2 | (slot & 1)) << fb;
            let reduced = dist - base;
            if slot < END_POS_MODEL_INDEX {
                rc.tree_rev(&mut self.pos_special, (base - slot) as usize, fb, reduced);
            } else {
                rc.direct(reduced >> ALIGN_BITS, fb - ALIGN_BITS);
                rc.tree_rev(&mut self.align, 0, ALIGN_BITS, reduced & ((1 << ALIGN_BITS) - 1));
            }
        }
        self.reps = [dist, self.reps[0], self.reps[1], self.reps[2]];
        self.state = if self.state < 7 { 7 } else { 10 };
    }

    fn rep(&mut self, rc: &mut RangeEnc, pos: usize, idx: usize, len: usize) {
        let ps = pos & ((1 << self.pb) - 1);
        let st = self.state;
        rc.bit(&mut self.is_match[st][ps], 1);
        rc.bit(&mut self.is_rep[st], 1);
        if idx == 0 {
            rc.bit(&mut self.is_rep0[st], 0);
            rc.bit(&mut self.is_rep0_long[st][ps], if len == 1 { 0 } else { 1 });
        } else {
            rc.bit(&mut self.is_rep0[st], 1);
            let d = self.reps[idx];
            if idx == 1 {
                rc.bit(&mut self.is_rep1[st], 0);
            } else {
                rc.bit(&mut self.is_rep1[st], 1);
                rc.bit(&mut self.is_rep2[st], (idx == 3) as u32);
                if idx == 3 {
                    self.reps[3] = self.reps[2];
                }
                self.reps[2] = self.reps[1];
            }
            self.reps[1] = self.reps[0];
            self.reps[0] = d;
        }
        if len == 1 {
            self.state = if st < 7 { 9 } else { 11 };
        } else {
            self.rep_len.encode(rc, len, ps);
            self.state = if st < 7 { 8 } else { 11 };
        }
    }
}

#[inline(always)]
fn dist_slot(dist: u32) -> u32 {
    if dist < 4 {
        return dist;
    }
    let n = 31 - dist.leading_zeros();
    (n << 1) | ((dist >> (n - 1)) & 1)
}

// ------------------------------------------------------------ match finder

/// Hash chains over the whole input (positions relative to the block).
struct Finder {
    head4: Vec<u32>,
    head3: Vec<u32>,
    head2: Vec<u32>,
    prev: Vec<u32>,
    mask: usize,
    bits4: u32,
    depth: u32,
    nice: usize,
    dict: usize,
}

const EMPTY: u32 = u32::MAX;

impl Finder {
    fn new(dict: usize, input_len: usize, depth: u32, nice: usize) -> Finder {
        let window = dict.min(input_len.max(1)).next_power_of_two();
        let bits4 = (window.max(1 << 16).trailing_zeros()).clamp(16, 22);
        Finder { head4: vec![EMPTY; 1 << bits4], head3: vec![EMPTY; 1 << 16], head2: vec![EMPTY; 1 << 10], prev: vec![EMPTY; window], mask: window - 1, bits4, depth, nice, dict }
    }

    #[inline(always)]
    fn hashes(&self, d: &[u8], p: usize) -> (usize, usize, usize) {
        let v = u32::from_le_bytes([d[p], d[p + 1], d[p + 2], d[p + 3]]);
        let h2 = (v & 0xFFFF).wrapping_mul(0x9E37) >> 6 & 0x3FF;
        let h3 = (v & 0xFF_FFFF).wrapping_mul(0x9E37_79B1) >> 16;
        let h4 = v.wrapping_mul(0x9E37_79B1) >> (32 - self.bits4);
        (h2 as usize, h3 as usize & 0xFFFF, h4 as usize)
    }

    /// Insert position `p` (needs 4 bytes of lookahead).
    #[inline(always)]
    fn insert(&mut self, d: &[u8], p: usize) {
        if p + 4 > d.len() {
            return;
        }
        let (h2, h3, h4) = self.hashes(d, p);
        self.prev[p & self.mask] = self.head4[h4];
        self.head4[h4] = p as u32;
        self.head3[h3] = p as u32;
        self.head2[h2] = p as u32;
    }

    /// Longest match at `p` (then inserts `p`). Returns (len, dist-1).
    fn find(&mut self, d: &[u8], p: usize) -> (usize, u32) {
        let avail = (d.len() - p).min(MATCH_LEN_MAX);
        if avail < 4 {
            return (0, 0);
        }
        let nice = self.nice.min(avail);
        let (h2, h3, h4) = self.hashes(d, p);
        let mut best_len = 1usize;
        let mut best_dist = 0u32;
        let limit = p.saturating_sub(self.dict);
        // Short matches first: the newest position with the same 2 / 3 bytes.
        for &c in [self.head2[h2], self.head3[h3]].iter() {
            if c != EMPTY && (c as usize) >= limit && (c as usize) < p {
                let c = c as usize;
                let l = match_len(d, c, p, avail);
                if l > best_len {
                    best_len = l;
                    best_dist = (p - c - 1) as u32;
                }
            }
        }
        let mut cand = if best_len >= nice { EMPTY } else { self.head4[h4] };
        let mut depth = self.depth;
        while cand != EMPTY && depth > 0 {
            let c = cand as usize;
            if c < limit || c >= p {
                break;
            }
            if best_len < avail && d[c + best_len] == d[p + best_len] {
                let l = match_len(d, c, p, avail);
                if l > best_len {
                    best_len = l;
                    best_dist = (p - c - 1) as u32;
                    if l >= nice {
                        break;
                    }
                }
            }
            let nxt = self.prev[c & self.mask];
            if nxt != EMPTY && nxt as usize >= c {
                break;
            }
            cand = nxt;
            depth -= 1;
        }
        self.prev[p & self.mask] = self.head4[h4];
        self.head4[h4] = p as u32;
        self.head3[h3] = p as u32;
        self.head2[h2] = p as u32;
        if best_len < 2 { (0, 0) } else { (best_len, best_dist) }
    }
}

#[inline(always)]
fn match_len(d: &[u8], a: usize, b: usize, max: usize) -> usize {
    let mut l = 0;
    while l + 8 <= max {
        let x = u64::from_le_bytes(d[a + l..a + l + 8].try_into().unwrap());
        let y = u64::from_le_bytes(d[b + l..b + l + 8].try_into().unwrap());
        if x != y {
            return l + ((x ^ y).trailing_zeros() / 8) as usize;
        }
        l += 8;
    }
    while l < max && d[a + l] == d[b + l] {
        l += 1;
    }
    l
}

#[inline(always)]
fn rep_len(d: &[u8], p: usize, dist: u32, avail: usize, dict_start: usize) -> usize {
    let back = dist as usize + 1;
    if back > p - dict_start || d[p] != d[p - back] || d[p + 1] != d[p + 1 - back] {
        return 0;
    }
    match_len(d, p - back, p, avail)
}

// ------------------------------------------------------------ settings

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Price-based optimal parsing (xz's normal mode, levels 4-9).
    pub normal: bool,
    pub dict: usize,
    pub lc: u32,
    pub lp: u32,
    pub pb: u32,
    pub depth: u32,
    pub nice: usize,
}

impl Options {
    /// xz's presets 0..9 (and -e); our parser is the fast one at every level.
    pub fn preset(level: u32, extreme: bool) -> Options {
        let level = level.min(9) as usize;
        const DICT: [usize; 10] = [256 << 10, 1 << 20, 2 << 20, 4 << 20, 4 << 20, 8 << 20, 8 << 20, 16 << 20, 32 << 20, 64 << 20];
        // Levels 0-3: fast parser; 4-9: optimal parser (as xz).
        const DEPTH: [u32; 10] = [4, 8, 16, 32, 0, 0, 0, 0, 0, 0];
        const NICE: [usize; 10] = [32, 64, 96, 128, 16, 32, 64, 64, 64, 64];
        let normal = level >= 4 || extreme;
        let nice = if extreme { MATCH_LEN_MAX } else { NICE[level] };
        // Binary trees search 16 + nice/2 deep, as xz's automatic depth.
        let depth = if normal { 16 + nice as u32 / 2 } else { DEPTH[level] };
        Options { normal, dict: DICT[level], lc: 3, lp: 0, pb: 2, depth, nice }
    }

    /// The LZMA2 dictionary-size property byte (smallest size >= dict).
    pub fn dict_byte(&self) -> u8 {
        for b in 0..40u8 {
            if crate::lzma::lzma2_dict_size(b).unwrap() >= self.dict as u64 {
                return b;
            }
        }
        40
    }

    pub fn props_byte(&self) -> u8 {
        ((self.pb * 5 + self.lp) * 9 + self.lc) as u8
    }
}

// ------------------------------------------------------------ parsing

/// One coding decision.
#[derive(Clone, Copy)]
enum Op {
    Lit,
    Match(u32, usize),
    Rep(usize, usize),
}

#[inline(always)]
fn change_pair(small: u32, big: u32) -> bool {
    (big >> 7) > small
}

/// Match finder, model and lookahead for one LZMA stream.
struct Encoder {
    f: Finder,
    m: Model,
    o: Options,
    /// The match found at the current position ahead of time (lazy check).
    next: Option<(usize, u32)>,
    /// Normal mode's parser.
    opt: Option<Optimum>,
}

impl Encoder {
    fn new(data: &[u8], o: &Options) -> Encoder {
        Encoder { f: Finder::new(if o.normal { 1 } else { o.dict }, if o.normal { 1 } else { data.len() }, o.depth, o.nice), m: Model::new(o.lc, o.lp, o.pb), o: *o, next: None, opt: o.normal.then(|| Optimum::new(data.len(), o)) }
    }

    /// Code one symbol at `pos`; returns the position after it.
    fn step(&mut self, data: &[u8], pos: usize, rc: &mut RangeEnc) -> usize {
        if self.opt.is_some() {
            return self.step_normal(data, pos, rc);
        }
        let o = self.o;
        let f = &mut self.f;
        let m = &mut self.m;
        let avail = (data.len() - pos).min(MATCH_LEN_MAX);
        let op = if avail < 2 {
            Op::Lit
        } else {
            let (mut len_main, back_main) = match self.next.take() {
                Some(x) => x,
                None => f.find(data, pos),
            };
            // Best repeated distance.
            let (mut rep_l, mut rep_i) = (0usize, 0usize);
            for (i, &r) in m.reps.iter().enumerate() {
                let l = rep_len(data, pos, r, avail, 0);
                if l > rep_l {
                    rep_l = l;
                    rep_i = i;
                }
            }
            if rep_l >= o.nice.min(avail) {
                Op::Rep(rep_i, rep_l)
            } else if len_main >= o.nice.min(avail) {
                Op::Match(back_main, len_main)
            } else {
                if len_main == 2 && back_main >= 0x80 {
                    len_main = 0;
                }
                if rep_l >= 2 && (rep_l + 1 >= len_main || (rep_l + 2 >= len_main && back_main > (1 << 9)) || (rep_l + 3 >= len_main && back_main > (1 << 15))) {
                    Op::Rep(rep_i, rep_l)
                } else if len_main < 2 {
                    Op::Lit
                } else {
                    // Lazy: a better match one byte later wins.
                    let mut lit = false;
                    if pos + 1 < data.len() {
                        let nx = f.find(data, pos + 1);
                        self.next = Some(nx);
                        let (nl, nd) = nx;
                        if nl >= 2 && ((nl >= len_main && nd < back_main) || (nl == len_main + 1 && !change_pair(back_main, nd)) || nl > len_main + 1 || (nl + 1 >= len_main && len_main >= 3 && change_pair(nd, back_main))) {
                            lit = true;
                        }
                        if !lit {
                            let avail1 = (data.len() - pos - 1).min(MATCH_LEN_MAX);
                            let lim = len_main.saturating_sub(1).max(2);
                            if avail1 >= 2 && m.reps.iter().any(|&r| rep_len(data, pos + 1, r, avail1, 0) >= lim) {
                                lit = true;
                            }
                        }
                    }
                    if lit { Op::Lit } else { Op::Match(back_main, len_main) }
                }
            }
        };
        match op {
            Op::Lit => {
                // `pos` is already in the hash chains (find inserted it).
                m.literal(rc, data, pos, 0);
                pos + 1
            }
            Op::Match(d, l) => {
                m.matched(rc, pos, d, l);
                advance(f, data, pos, l, &mut self.next);
                pos + l
            }
            Op::Rep(i, l) => {
                m.rep(rc, pos, i, l);
                advance(f, data, pos, l, &mut self.next);
                pos + l
            }
        }
    }
}

/// Compress `data` as a raw LZMA stream (no end marker; the size is
/// stored elsewhere).
pub fn encode_lzma(data: &[u8], o: &Options) -> Vec<u8> {
    let mut e = Encoder::new(data, o);
    let mut rc = RangeEnc::new();
    let mut pos = 0;
    while pos < data.len() {
        pos = e.step(data, pos, &mut rc);
    }
    rc.finish()
}

/// Compress `data` as one LZMA2 stream (dictionary reset at the start),
/// including the end-of-stream byte.
pub fn encode_lzma2(data: &[u8], o: &Options) -> Vec<u8> {
    const CHUNK_UNCOMP_MAX: usize = 1 << 21;
    const CHUNK_COMP_MAX: usize = 1 << 16;
    let mut out = Vec::with_capacity(data.len() / 3 + 64);
    let mut e = Encoder::new(data, o);
    let mut pos = 0usize;
    let mut first = true;
    let mut need_state_reset = false;
    while pos < data.len() {
        let chunk_start = pos;
        if need_state_reset {
            e.m = Model::new(o.lc, o.lp, o.pb);
            if let Some(op) = e.opt.as_mut() {
                op.prices.stale = u32::MAX;
            }
        }
        let mut rc = RangeEnc::new();
        while pos < data.len() && pos - chunk_start + MATCH_LEN_MAX < CHUNK_UNCOMP_MAX && rc.pending() + 96 < CHUNK_COMP_MAX {
            pos = e.step(data, pos, &mut rc);
        }
        let comp = rc.finish();
        let unc = pos - chunk_start;
        if comp.len() + 6 >= unc || comp.len() > CHUNK_COMP_MAX {
            // Store instead; the decoder never sees these symbols, so the
            // next LZMA chunk starts from a fresh state.
            let mut s = chunk_start;
            while s < pos {
                let n = (pos - s).min(1 << 16);
                out.push(if first { 1 } else { 2 });
                out.extend_from_slice(&((n - 1) as u16).to_be_bytes());
                out.extend_from_slice(&data[s..s + n]);
                s += n;
                first = false;
            }
            need_state_reset = true;
            continue;
        }
        let control: u8 = if first {
            0xE0
        } else if need_state_reset {
            0xC0
        } else {
            0x80
        };
        let u = unc - 1;
        out.push(control | (u >> 16) as u8);
        out.extend_from_slice(&(u as u16).to_be_bytes());
        out.extend_from_slice(&((comp.len() - 1) as u16).to_be_bytes());
        if control >= 0xC0 {
            out.push(o.props_byte());
        }
        out.extend_from_slice(&comp);
        first = false;
        need_state_reset = false;
    }
    out.push(0);
    out
}

/// After coding a match of `l` bytes at `pos`, insert the positions it
/// covered (the first may already be in from the lazy check).
#[inline(always)]
fn advance(f: &mut Finder, data: &[u8], pos: usize, l: usize, next: &mut Option<(usize, u32)>) {
    // `pos` was inserted by find(); so was `pos + 1` if the lazy check ran.
    let start = if next.take().is_some() { pos + 2 } else { pos + 1 };
    for p in start..pos + l {
        f.insert(data, p);
    }
}

// ------------------------------------------------------------ prices
//
// xz's "normal" mode: choose matches by price (bits, x16) with dynamic
// programming over up to NUM_OPTS positions (the LZMA SDK's GetOptimum).

const NUM_OPTS: usize = 1 << 12;
const INFINITY: u32 = 1 << 30;

/// Bit prices (x16) by probability / 16: the LZMA SDK's integer table.
const PRICES: [u32; 128] = {
    let mut t = [0u32; 128];
    let mut i = 0;
    while i < 128 {
        let mut w: u32 = ((i as u32) << 4) + (1 << 3);
        let mut bits = 0u32;
        let mut j = 0;
        while j < 4 {
            w *= w;
            bits <<= 1;
            while w >= (1 << 16) {
                w >>= 1;
                bits += 1;
            }
            j += 1;
        }
        t[i] = (11 << 4) - 15 - bits;
        i += 1;
    }
    t
};

#[inline(always)]
fn pb0(p: u16) -> u32 {
    PRICES[(p >> 4) as usize]
}

#[inline(always)]
fn pb1(p: u16) -> u32 {
    PRICES[((2048 - p) >> 4) as usize]
}

#[inline(always)]
fn pbit(p: u16, b: u32) -> u32 {
    if b == 0 { pb0(p) } else { pb1(p) }
}

fn tree_price(probs: &[u16], bits: u32, v: u32) -> u32 {
    let mut m = 1usize;
    let mut s = 0;
    for i in (0..bits).rev() {
        let b = (v >> i) & 1;
        s += pbit(probs[m], b);
        m = (m << 1) | b as usize;
    }
    s
}

fn tree_rev_price(probs: &[u16], base: usize, bits: u32, mut v: u32) -> u32 {
    let mut m = 1usize;
    let mut s = 0;
    for _ in 0..bits {
        let b = v & 1;
        v >>= 1;
        s += pbit(probs[base + m - 1], b);
        m = (m << 1) | b as usize;
    }
    s
}

fn len_price(l: &LenEnc, len_m2: usize, ps: usize) -> u32 {
    let v = len_m2 as u32;
    if v < 8 {
        pb0(l.choice) + tree_price(&l.low[ps], 3, v)
    } else if v < 16 {
        pb1(l.choice) + pb0(l.choice2) + tree_price(&l.mid[ps], 3, v - 8)
    } else {
        pb1(l.choice) + pb1(l.choice2) + tree_price(&l.high, 8, v - 16)
    }
}

struct Prices {
    len: Vec<[u32; MATCH_LEN_MAX - 1]>,
    rep_len: Vec<[u32; MATCH_LEN_MAX - 1]>,
    dist: [[u32; NUM_FULL_DISTANCES]; 4],
    slot: [[u32; 64]; 4],
    align: [u32; 16],
    /// Matches coded since the distance prices were computed.
    stale: u32,
}

impl Prices {
    fn new() -> Prices {
        Prices { len: vec![[0; MATCH_LEN_MAX - 1]; POS_STATES_MAX], rep_len: vec![[0; MATCH_LEN_MAX - 1]; POS_STATES_MAX], dist: [[0; NUM_FULL_DISTANCES]; 4], slot: [[0; 64]; 4], align: [0; 16], stale: u32::MAX }
    }

    fn update(&mut self, m: &Model, nice: usize) {
        // The parser prices lengths up to `nice` only.
        let pstates = 1usize << m.pb;
        let n = (nice.max(MATCH_LEN_MIN) - MATCH_LEN_MIN + 1).min(MATCH_LEN_MAX - 1);
        for ps in 0..pstates {
            for l in 0..n {
                self.len[ps][l] = len_price(&m.len, l, ps);
                self.rep_len[ps][l] = len_price(&m.rep_len, l, ps);
            }
        }
        for ls in 0..4 {
            for s in 0..64u32 {
                let mut p = tree_price(&m.pos_slot[ls], 6, s);
                if s >= END_POS_MODEL_INDEX {
                    p += (((s >> 1) - 1) - ALIGN_BITS) << 4;
                }
                self.slot[ls][s as usize] = p;
            }
            for d in 0..NUM_FULL_DISTANCES as u32 {
                let s = dist_slot(d);
                let mut p = self.slot[ls][s as usize];
                if s >= 4 {
                    let fb = (s >> 1) - 1;
                    let base = (2 | (s & 1)) << fb;
                    p += tree_rev_price(&m.pos_special, (base - s) as usize, fb, d - base);
                }
                self.dist[ls][d as usize] = p;
            }
        }
        for i in 0..16u32 {
            self.align[i as usize] = tree_rev_price(&m.align, 0, ALIGN_BITS, i);
        }
        self.stale = 0;
    }

    #[inline(always)]
    fn dist_price(&self, dist: u32, len: usize) -> u32 {
        let ls = (len - MATCH_LEN_MIN).min(3);
        if (dist as usize) < NUM_FULL_DISTANCES {
            self.dist[ls][dist as usize]
        } else {
            self.slot[ls][dist_slot(dist) as usize] + self.align[(dist & 15) as usize]
        }
    }
}

impl Model {
    fn lit_price(&self, data: &[u8], pos: usize, state: usize, rep0: u32) -> u32 {
        let prev = if pos > 0 { data[pos - 1] as usize } else { 0 };
        let base = 0x300 * (((pos & ((1 << self.lp) - 1)) << self.lc) + (prev >> (8 - self.lc)));
        let probs = &self.literal[base..base + 0x300];
        let cur = data[pos] as u32;
        if state < 7 {
            tree_price(probs, 8, cur)
        } else {
            let mut mb = data[pos - rep0 as usize - 1] as u32;
            let mut offs = 0x100u32;
            let mut sym = 1u32;
            let mut s = 0;
            for i in (0..8).rev() {
                let b = (cur >> i) & 1;
                mb <<= 1;
                let mbit = mb & offs;
                s += pbit(probs[(offs + mbit + sym) as usize], b);
                sym = (sym << 1) | b;
                offs &= if b == 0 { !mbit } else { mbit };
            }
            s
        }
    }

    #[inline(always)]
    fn short_rep_price(&self, state: usize, ps: usize) -> u32 {
        pb0(self.is_rep0[state]) + pb0(self.is_rep0_long[state][ps])
    }

    #[inline(always)]
    fn pure_rep_price(&self, idx: usize, state: usize, ps: usize) -> u32 {
        if idx == 0 {
            pb0(self.is_rep0[state]) + pb1(self.is_rep0_long[state][ps])
        } else {
            let mut p = pb1(self.is_rep0[state]);
            if idx == 1 {
                p += pb0(self.is_rep1[state]);
            } else {
                p += pb1(self.is_rep1[state]) + pbit(self.is_rep2[state], (idx - 2) as u32);
            }
            p
        }
    }
}

#[inline(always)]
fn lit_next(s: usize) -> usize {
    if s < 4 {
        0
    } else if s < 10 {
        s - 3
    } else {
        s - 6
    }
}
#[inline(always)]
fn match_next(s: usize) -> usize {
    if s < 7 { 7 } else { 10 }
}
#[inline(always)]
fn rep_next(s: usize) -> usize {
    if s < 7 { 8 } else { 11 }
}
#[inline(always)]
fn shortrep_next(s: usize) -> usize {
    if s < 7 { 9 } else { 11 }
}

#[derive(Clone, Copy)]
struct OptNode {
    price: u32,
    pos_prev: u32,
    /// -1 literal, 0..3 rep index (0 with length 1: short rep), >= 4 match (dist + 4).
    back_prev: i64,
    back_prev2: i64,
    pos_prev2: u32,
    state: u8,
    prev1_is_char: bool,
    prev2: bool,
    reps: [u32; REPS],
}

const NODE0: OptNode = OptNode { price: INFINITY, pos_prev: 0, back_prev: -1, back_prev2: 0, pos_prev2: 0, state: 0, prev1_is_char: false, prev2: false, reps: [0; REPS] };

/// A decision with absolute distances (valid whatever the rep history).
#[derive(Clone, Copy)]
enum AbsOp {
    Lit,
    ShortRep(u32),
    Rep(u32, usize),
    Match(u32, usize),
}

/// The optimal parser's state between calls.
struct Optimum {
    bt: BtFinder,
    opt: Vec<OptNode>,
    queue: std::collections::VecDeque<(usize, AbsOp)>,
    /// Matches already found at the position where the next parse starts.
    ahead: Option<(usize, Vec<(u32, u32)>)>,
    pairs: Vec<(u32, u32)>,
    /// Reused buffer for the matches at the start of a window.
    main: Vec<(u32, u32)>,
    prices: Prices,
}

impl Optimum {
    fn new(data_len: usize, o: &Options) -> Optimum {
        Optimum { bt: BtFinder::new(o.dict, data_len, o.depth, o.nice), opt: vec![NODE0; NUM_OPTS + MATCH_LEN_MAX + 2], queue: Default::default(), ahead: None, pairs: Vec::new(), main: Vec::new(), prices: Prices::new() }
    }
}

impl Encoder {
    /// Normal mode: code the next decision (parsing a new window when the
    /// previous one is used up). Returns the position after it.
    fn step_normal(&mut self, data: &[u8], pos: usize, rc: &mut RangeEnc) -> usize {
        if self.opt.as_ref().unwrap().queue.is_empty() {
            self.parse(data, pos);
        }
        let (len, op) = self.opt.as_mut().unwrap().queue.pop_front().unwrap();
        let m = &mut self.m;
        match op {
            AbsOp::Lit => m.literal(rc, data, pos, 0),
            AbsOp::ShortRep(d) => {
                if m.reps[0] == d {
                    m.rep(rc, pos, 0, 1);
                } else {
                    m.literal(rc, data, pos, 0);
                }
            }
            AbsOp::Rep(d, l) | AbsOp::Match(d, l) => {
                match m.reps.iter().position(|&r| r == d) {
                    Some(i) => m.rep(rc, pos, i, l),
                    None => m.matched(rc, pos, d, l),
                }
                let o = self.opt.as_mut().unwrap();
                o.prices.stale = o.prices.stale.saturating_add(1);
            }
        }
        pos + len
    }

    /// Run the optimal parser at `pos` and queue its decisions.
    fn parse(&mut self, data: &[u8], pos: usize) {
        let nice = self.o.nice;
        let pb_mask = (1usize << self.m.pb) - 1;
        let mut o = self.opt.take().unwrap();
        if o.prices.stale >= 128 {
            o.prices.update(&self.m, nice);
        }
        let m = &self.m;
        let avail = |p: usize| (data.len() - p).min(MATCH_LEN_MAX);
        // Matches at `pos`.
        let main_pairs = match o.ahead.take() {
            Some((p, v)) if p == pos => v,
            _ => {
                let mut v = std::mem::take(&mut o.main);
                o.bt.find_all(data, pos, &mut v);
                v
            }
        };
        let f = &mut o.bt;
        let main_len = main_pairs.last().map(|x| x.0 as usize).unwrap_or(0);
        let num_avail = avail(pos);
        let skip = |f: &mut BtFinder, from: usize, to: usize| {
            for p in from..to {
                f.skip(data, p);
            }
        };
        if num_avail < 2 {
            o.queue.push_back((1, AbsOp::Lit));
            o.main = main_pairs;
            self.opt = Some(o);
            return;
        }
        let reps = m.reps;
        let mut rep_lens = [0usize; REPS];
        let mut rep_max = 0;
        for i in 0..REPS {
            rep_lens[i] = rep_len(data, pos, reps[i], num_avail, 0);
            if rep_lens[i] > rep_lens[rep_max] {
                rep_max = i;
            }
        }
        if rep_lens[rep_max] >= nice {
            let l = rep_lens[rep_max];
            skip(f, pos + 1, pos + l);
            o.queue.push_back((l, AbsOp::Rep(reps[rep_max], l)));
            o.main = main_pairs;
            self.opt = Some(o);
            return;
        }
        if main_len >= nice {
            let d = main_pairs.last().unwrap().1;
            skip(f, pos + 1, pos + main_len);
            o.queue.push_back((main_len, AbsOp::Match(d, main_len)));
            o.main = main_pairs;
            self.opt = Some(o);
            return;
        }
        let state = m.state;
        let cur_byte = data[pos];
        let match_byte = if (reps[0] as usize) < pos { data[pos - reps[0] as usize - 1] } else { !cur_byte };
        if main_len < 2 && cur_byte != match_byte && rep_lens[rep_max] < 2 {
            o.queue.push_back((1, AbsOp::Lit));
            o.main = main_pairs;
            self.opt = Some(o);
            return;
        }
        let ps = pos & pb_mask;
        let opt = &mut o.opt;
        opt[0].state = state as u8;
        opt[0].reps = reps;
        opt[1] = NODE0;
        opt[1].price = pb0(m.is_match[state][ps]) + m.lit_price(data, pos, state, reps[0]);
        opt[1].back_prev = -1;
        let match_price = pb1(m.is_match[state][ps]);
        let rep_match_price = match_price + pb1(m.is_rep[state]);
        if match_byte == cur_byte {
            let p = rep_match_price + m.short_rep_price(state, ps);
            if p < opt[1].price {
                opt[1].price = p;
                opt[1].back_prev = 0;
            }
        }
        let mut len_end = main_len.max(rep_lens[rep_max]);
        if len_end < 2 {
            let op = if opt[1].back_prev == 0 { AbsOp::ShortRep(reps[0]) } else { AbsOp::Lit };
            o.queue.push_back((1, op));
            o.main = main_pairs;
            self.opt = Some(o);
            return;
        }
        opt[1].pos_prev = 0;
        for n in opt.iter_mut().take(len_end + 1).skip(2) {
            n.price = INFINITY;
        }
        let pr = &o.prices;
        for i in 0..REPS {
            let mut rl = rep_lens[i];
            if rl < 2 {
                continue;
            }
            let price = rep_match_price + m.pure_rep_price(i, state, ps);
            while rl >= 2 {
                let c = price + pr.rep_len[ps][rl - 2];
                if c < opt[rl].price {
                    opt[rl] = OptNode { price: c, pos_prev: 0, back_prev: i as i64, ..NODE0 };
                }
                rl -= 1;
            }
        }
        let normal_match_price = match_price + pb0(m.is_rep[state]);
        let mut len = if rep_lens[0] >= 2 { rep_lens[0] + 1 } else { 2 };
        if len <= main_len {
            let mut k = 0;
            while len > main_pairs[k].0 as usize {
                k += 1;
            }
            loop {
                let dist = main_pairs[k].1;
                let c = normal_match_price + pr.len[ps][len - 2] + pr.dist_price(dist, len);
                if c < opt[len].price {
                    opt[len] = OptNode { price: c, pos_prev: 0, back_prev: dist as i64 + 4, ..NODE0 };
                }
                if len == main_pairs[k].0 as usize {
                    k += 1;
                    if k == main_pairs.len() {
                        break;
                    }
                }
                len += 1;
            }
        }
        let mut cur = 0usize;
        let mut pairs = std::mem::take(&mut o.pairs);
        let end_cur;
        loop {
            cur += 1;
            if cur == len_end {
                end_cur = cur;
                break;
            }
            let p = pos + cur;
            let new_len = f.find_all(data, p, &mut pairs);
            if new_len >= nice {
                o.ahead = Some((p, pairs.clone()));
                end_cur = cur;
                break;
            }
            // State and reps on arrival at `cur`.
            let node = opt[cur];
            let mut pos_prev = node.pos_prev as usize;
            let mut st;
            if node.prev1_is_char {
                pos_prev -= 1;
                if node.prev2 {
                    st = opt[node.pos_prev2 as usize].state as usize;
                    st = if node.back_prev2 < REPS as i64 { rep_next(st) } else { match_next(st) };
                } else {
                    st = opt[pos_prev].state as usize;
                }
                st = lit_next(st);
            } else {
                st = opt[pos_prev].state as usize;
            }
            let reps_here: [u32; REPS];
            if pos_prev == cur - 1 {
                st = if node.back_prev == 0 { shortrep_next(st) } else { lit_next(st) };
                reps_here = opt[pos_prev].reps;
            } else {
                let (pp, b) = if node.prev1_is_char && node.prev2 {
                    st = rep_next(st);
                    (node.pos_prev2 as usize, node.back_prev2)
                } else {
                    let b = node.back_prev;
                    st = if b < REPS as i64 { rep_next(st) } else { match_next(st) };
                    (pos_prev, b)
                };
                let r = opt[pp].reps;
                reps_here = if b < REPS as i64 {
                    let b = b as usize;
                    let mut n = [r[b], 0, 0, 0];
                    let mut j = 1;
                    for (k, &x) in r.iter().enumerate() {
                        if k != b {
                            n[j] = x;
                            j += 1;
                        }
                    }
                    n
                } else {
                    [(b - REPS as i64) as u32, r[0], r[1], r[2]]
                };
            }
            opt[cur].state = st as u8;
            opt[cur].reps = reps_here;
            let cur_price = opt[cur].price;
            let cb = data[p];
            let mb = if (reps_here[0] as usize) < p { data[p - reps_here[0] as usize - 1] } else { !cb };
            let ps = p & pb_mask;
            let cur_and1 = cur_price + pb0(m.is_match[st][ps]) + m.lit_price(data, p, st, reps_here[0]);
            let mut next_is_char = false;
            if cur_and1 < opt[cur + 1].price {
                opt[cur + 1] = OptNode { price: cur_and1, pos_prev: cur as u32, back_prev: -1, ..NODE0 };
                next_is_char = true;
            }
            let match_price = cur_price + pb1(m.is_match[st][ps]);
            let rep_match_price = match_price + pb1(m.is_rep[st]);
            if mb == cb && !(opt[cur + 1].pos_prev < cur as u32 && opt[cur + 1].back_prev == 0) {
                let sp = rep_match_price + m.short_rep_price(st, ps);
                if sp <= opt[cur + 1].price {
                    opt[cur + 1] = OptNode { price: sp, pos_prev: cur as u32, back_prev: 0, ..NODE0 };
                    next_is_char = true;
                }
            }
            let num_avail_full = (data.len() - p).min(NUM_OPTS - 1 - cur);
            let num_avail = num_avail_full.min(nice);
            if num_avail_full < 2 {
                continue;
            }
            let reach = |opt: &mut Vec<OptNode>, len_end: &mut usize, to: usize| {
                while *len_end < to {
                    *len_end += 1;
                    opt[*len_end].price = INFINITY;
                }
            };
            if !next_is_char && mb != cb {
                // Literal, then rep0.
                let t = (num_avail_full - 1).min(nice);
                let back = reps_here[0] as usize + 1;
                if back <= p {
                    let l2 = match_len_limit(data, p + 1 - back, p + 1, t);
                    if l2 >= 2 {
                        let st2 = lit_next(st);
                        let ps2 = (p + 1) & pb_mask;
                        let next_rep = cur_and1 + pb1(m.is_match[st2][ps2]) + pb1(m.is_rep[st2]);
                        let offset = cur + 1 + l2;
                        reach(opt, &mut len_end, offset);
                        let c = next_rep + pr.rep_len[ps2][l2 - 2] + m.pure_rep_price(0, st2, ps2);
                        if c < opt[offset].price {
                            opt[offset] = OptNode { price: c, pos_prev: (cur + 1) as u32, back_prev: 0, prev1_is_char: true, ..NODE0 };
                        }
                    }
                }
            }
            let mut start_len = 2;
            for ri in 0..REPS {
                let back = reps_here[ri] as usize + 1;
                if back > p || data[p] != data[p - back] || data[p + 1] != data[p + 1 - back] {
                    continue;
                }
                let mut lt = match_len_limit(data, p - back, p, num_avail);
                if lt < 2 {
                    continue;
                }
                reach(opt, &mut len_end, cur + lt);
                let lt_saved = lt;
                let price = rep_match_price + m.pure_rep_price(ri, st, ps);
                while lt >= 2 {
                    let c = price + pr.rep_len[ps][lt - 2];
                    if c < opt[cur + lt].price {
                        opt[cur + lt] = OptNode { price: c, pos_prev: cur as u32, back_prev: ri as i64, ..NODE0 };
                    }
                    lt -= 1;
                }
                lt = lt_saved;
                if ri == 0 {
                    start_len = lt + 1;
                }
                // Rep, literal, rep0.
                let limit = num_avail_full.min(lt + 1 + nice);
                let l2 = if lt + 1 < limit { lt + 1 + match_len_limit(data, p + lt + 1 - back, p + lt + 1, limit - lt - 1) } else { lt + 1 };
                let l2 = l2 - (lt + 1);
                if l2 >= 2 {
                    let mut st2 = rep_next(st);
                    let mut ps2 = (p + lt) & pb_mask;
                    let char_price = price + pr.rep_len[ps][lt - 2] + pb0(m.is_match[st2][ps2]) + m.lit_price(data, p + lt, st2, (back - 1) as u32);
                    st2 = lit_next(st2);
                    ps2 = (p + lt + 1) & pb_mask;
                    let next_rep = char_price + pb1(m.is_match[st2][ps2]) + pb1(m.is_rep[st2]);
                    let offset = cur + lt + 1 + l2;
                    reach(opt, &mut len_end, offset);
                    let c = next_rep + pr.rep_len[ps2][l2 - 2] + m.pure_rep_price(0, st2, ps2);
                    if c < opt[offset].price {
                        opt[offset] = OptNode { price: c, pos_prev: (cur + lt + 1) as u32, back_prev: 0, prev1_is_char: true, prev2: true, pos_prev2: cur as u32, back_prev2: ri as i64, ..NODE0 };
                    }
                }
            }
            // Normal matches.
            let mut new_len = new_len;
            if new_len > num_avail {
                new_len = num_avail;
                let mut n = 0;
                while n < pairs.len() && (pairs[n].0 as usize) < num_avail {
                    n += 1;
                }
                if n < pairs.len() {
                    pairs[n].0 = num_avail as u32;
                    pairs.truncate(n + 1);
                }
            }
            if new_len >= start_len && !pairs.is_empty() {
                let nmp = match_price + pb0(m.is_rep[st]);
                reach(opt, &mut len_end, cur + new_len);
                let mut k = 0;
                while k < pairs.len() && start_len > pairs[k].0 as usize {
                    k += 1;
                }
                if k < pairs.len() {
                    let mut lt = start_len;
                    loop {
                        let dist = pairs[k].1;
                        let c = nmp + pr.len[ps][lt - 2] + pr.dist_price(dist, lt);
                        if c < opt[cur + lt].price {
                            opt[cur + lt] = OptNode { price: c, pos_prev: cur as u32, back_prev: dist as i64 + 4, ..NODE0 };
                        }
                        if lt == pairs[k].0 as usize {
                            // Match, literal, rep0.
                            let back = dist as usize + 1;
                            let limit = num_avail_full.min(lt + 1 + nice);
                            let l2 = if lt + 1 < limit && p + lt + 1 >= back { match_len_limit(data, p + lt + 1 - back, p + lt + 1, limit - lt - 1) } else { 0 };
                            if l2 >= 2 {
                                let mut st2 = match_next(st);
                                let mut ps2 = (p + lt) & pb_mask;
                                let char_price = c + pb0(m.is_match[st2][ps2]) + m.lit_price(data, p + lt, st2, dist);
                                st2 = lit_next(st2);
                                ps2 = (ps2 + 1) & pb_mask;
                                let next_rep = char_price + pb1(m.is_match[st2][ps2]) + pb1(m.is_rep[st2]);
                                let offset = cur + lt + 1 + l2;
                                reach(opt, &mut len_end, offset);
                                let c2 = next_rep + pr.rep_len[ps2][l2 - 2] + m.pure_rep_price(0, st2, ps2);
                                if c2 < opt[offset].price {
                                    opt[offset] = OptNode { price: c2, pos_prev: (cur + lt + 1) as u32, back_prev: 0, prev1_is_char: true, prev2: true, pos_prev2: cur as u32, back_prev2: dist as i64 + 4, ..NODE0 };
                                }
                            }
                            k += 1;
                            if k == pairs.len() {
                                break;
                            }
                        }
                        lt += 1;
                    }
                }
            }
        }
        o.pairs = pairs;
        o.main = main_pairs;
        // Walk back from end_cur to recover the path, then queue it with
        // absolute distances.
        let opt = &mut o.opt;
        let mut cur = end_cur;
        let mut pos_mem = opt[cur].pos_prev as usize;
        let mut back_mem = opt[cur].back_prev;
        loop {
            if opt[cur].prev1_is_char {
                opt[pos_mem].back_prev = -1;
                opt[pos_mem].prev1_is_char = false;
                opt[pos_mem].pos_prev = (pos_mem - 1) as u32;
                if opt[cur].prev2 {
                    opt[pos_mem - 1].prev1_is_char = false;
                    opt[pos_mem - 1].pos_prev = opt[cur].pos_prev2;
                    opt[pos_mem - 1].back_prev = opt[cur].back_prev2;
                }
            }
            let pos_prev = pos_mem;
            let back_cur = back_mem;
            back_mem = opt[pos_prev].back_prev;
            pos_mem = opt[pos_prev].pos_prev as usize;
            opt[pos_prev].back_prev = back_cur;
            opt[pos_prev].pos_prev = cur as u32;
            cur = pos_prev;
            if cur == 0 {
                break;
            }
        }
        // Forward: opt[x].pos_prev is now the next node, back_prev the op.
        let mut r = reps;
        let mut x = 0usize;
        while x < end_cur {
            let nx = opt[x].pos_prev as usize;
            let len = nx - x;
            let b = opt[x].back_prev;
            let op = if b < 0 {
                AbsOp::Lit
            } else if b < REPS as i64 {
                let d = r[b as usize];
                if len == 1 && b == 0 {
                    AbsOp::ShortRep(d)
                } else {
                    let bi = b as usize;
                    let mut n = [r[bi], 0, 0, 0];
                    let mut j = 1;
                    for (k, &v) in r.iter().enumerate() {
                        if k != bi {
                            n[j] = v;
                            j += 1;
                        }
                    }
                    r = n;
                    AbsOp::Rep(d, len)
                }
            } else {
                let d = (b - REPS as i64) as u32;
                r = [d, r[0], r[1], r[2]];
                AbsOp::Match(d, len)
            };
            o.queue.push_back((len, op));
            x = nx;
        }
        self.opt = Some(o);
    }
}

#[inline(always)]
fn match_len_limit(d: &[u8], a: usize, b: usize, max: usize) -> usize {
    let max = max.min(d.len() - b);
    match_len(d, a, b, max)
}

// ------------------------------------------------------------ BT4 finder

/// Binary-tree match finder (xz's bt4) for normal mode: a tree per 4-byte
/// hash bucket finds the best match of every length with a small depth.
struct BtFinder {
    head4: Vec<u32>,
    head3: Vec<u32>,
    head2: Vec<u32>,
    son: Vec<u32>,
    cyclic: usize,
    bits4: u32,
    depth: u32,
    nice: usize,
}

impl BtFinder {
    fn new(dict: usize, input_len: usize, depth: u32, nice: usize) -> BtFinder {
        // A power of two (indexing by mask); distances stay below it.
        let cyclic = dict.min(input_len + 1).max(2).next_power_of_two().min(dict.next_power_of_two());
        let bits4 = ((cyclic.next_power_of_two()).max(1 << 16).trailing_zeros()).clamp(16, 22);
        BtFinder { head4: vec![EMPTY; 1 << bits4], head3: vec![EMPTY; 1 << 16], head2: vec![EMPTY; 1 << 10], son: vec![EMPTY; cyclic * 2], cyclic, bits4, depth, nice }
    }

    #[inline(always)]
    fn hashes(&self, d: &[u8], p: usize) -> (usize, usize, usize) {
        let v = u32::from_le_bytes([d[p], d[p + 1], d[p + 2], d[p + 3]]);
        let h2 = (v & 0xFFFF).wrapping_mul(0x9E37) >> 6 & 0x3FF;
        let h3 = (v & 0xFF_FFFF).wrapping_mul(0x9E37_79B1) >> 16;
        let h4 = v.wrapping_mul(0x9E37_79B1) >> (32 - self.bits4);
        (h2 as usize, h3 as usize & 0xFFFF, h4 as usize)
    }

    /// Walk (and rebuild) the tree at `p`; records matches longer than
    /// `best` into `pairs` when given.
    #[inline(always)]
    fn tree(&mut self, d: &[u8], p: usize, mut cur: u32, limit: usize, mut best: usize, mut pairs: Option<&mut Vec<(u32, u32)>>) {
        let cyc = self.cyclic;
        let mask = cyc - 1;
        let cp = p & mask;
        let mut ptr0 = cp * 2 + 1;
        let mut ptr1 = cp * 2;
        let (mut len0, mut len1) = (0usize, 0usize);
        let mut depth = self.depth;
        loop {
            if cur == EMPTY || depth == 0 || p - cur as usize >= cyc {
                self.son[ptr0] = EMPTY;
                self.son[ptr1] = EMPTY;
                return;
            }
            depth -= 1;
            let c = cur as usize;
            let delta = p - c;
            let pair = (c & mask) * 2;
            let mut len = len0.min(len1);
            if d[c + len] == d[p + len] {
                len += 1;
                len += match_len(d, c + len, p + len, limit - len);
                if len > best {
                    best = len;
                    if let Some(v) = pairs.as_deref_mut() {
                        v.push((len as u32, (delta - 1) as u32));
                    }
                }
                if len == limit {
                    self.son[ptr1] = self.son[pair];
                    self.son[ptr0] = self.son[pair + 1];
                    return;
                }
            }
            if d[c + len] < d[p + len] {
                self.son[ptr1] = cur;
                ptr1 = pair + 1;
                cur = self.son[ptr1];
                len1 = len;
            } else {
                self.son[ptr0] = cur;
                ptr0 = pair;
                cur = self.son[ptr0];
                len0 = len;
            }
        }
    }

    /// Every match at `p` of increasing length (then inserts `p`).
    /// Matches reaching `nice` are extended as far as they go.
    fn find_all(&mut self, d: &[u8], p: usize, pairs: &mut Vec<(u32, u32)>) -> usize {
        pairs.clear();
        let avail = (d.len() - p).min(MATCH_LEN_MAX);
        if avail < 4 {
            return 0;
        }
        let limit = self.nice.min(avail);
        let (h2, h3, h4) = self.hashes(d, p);
        let maxd = self.cyclic - 1;
        let mut best = 1usize;
        for &c in [self.head2[h2], self.head3[h3]].iter() {
            if c != EMPTY && p - (c as usize) <= maxd && (c as usize) < p {
                let c = c as usize;
                let l = match_len(d, c, p, limit);
                if l > best {
                    best = l;
                    pairs.push((l as u32, (p - c - 1) as u32));
                }
            }
        }
        let cur = self.head4[h4];
        self.head4[h4] = p as u32;
        self.head3[h3] = p as u32;
        self.head2[h2] = p as u32;
        if best >= limit {
            // Keep the tree consistent: insert without recording.
            self.tree(d, p, cur, limit, usize::MAX, None);
        } else {
            self.tree(d, p, cur, limit, best, Some(pairs));
        }
        match pairs.last_mut() {
            None => 0,
            Some(last) => {
                let mut l = last.0 as usize;
                if l == limit && limit < avail {
                    let c = p - last.1 as usize - 1;
                    l += match_len(d, c + l, p + l, avail - l);
                    last.0 = l as u32;
                }
                l
            }
        }
    }

    fn skip(&mut self, d: &[u8], p: usize) {
        let avail = (d.len() - p).min(MATCH_LEN_MAX);
        if avail < 4 {
            return;
        }
        let limit = self.nice.min(avail);
        let (h2, h3, h4) = self.hashes(d, p);
        let cur = self.head4[h4];
        self.head4[h4] = p as u32;
        self.head3[h3] = p as u32;
        self.head2[h2] = p as u32;
        self.tree(d, p, cur, limit, usize::MAX, None);
    }
}
