//! LZMA and LZMA2 decoding (whole buffer: the output is the dictionary),
//! and the legacy `.lzma` ("LZMA alone") format.

type R<T> = Result<T, String>;

fn err<T>(m: &str) -> R<T> {
    Err(m.to_string())
}

const PROB_INIT: u16 = 1024;
const NUM_STATES: usize = 12;
const POS_STATES_MAX: usize = 16;
const END_POS_MODEL_INDEX: usize = 14;
const NUM_FULL_DISTANCES: usize = 128;
const ALIGN_BITS: u32 = 4;
const MATCH_MIN_LEN: usize = 2;

// ------------------------------------------------------------ range decoder

#[derive(Clone, Copy)]
pub struct RangeDec<'a> {
    src: &'a [u8],
    pos: usize,
    range: u32,
    code: u32,
}

impl<'a> RangeDec<'a> {
    pub fn new(src: &'a [u8]) -> R<RangeDec<'a>> {
        if src.len() < 5 || src[0] != 0 {
            return err("corrupt data (bad range coder start)");
        }
        let code = u32::from_be_bytes([src[1], src[2], src[3], src[4]]);
        Ok(RangeDec { src, pos: 5, range: 0xFFFF_FFFF, code })
    }

    #[inline(always)]
    fn normalize(&mut self) {
        if self.range < (1 << 24) {
            self.range <<= 8;
            // Reading past the end yields zeros; callers check `pos`.
            let b = if self.pos < self.src.len() { self.src[self.pos] } else { 0 };
            self.pos += 1;
            self.code = (self.code << 8) | b as u32;
        }
    }

    #[inline(always)]
    fn bit(&mut self, p: &mut u16) -> u32 {
        let bound = (self.range >> 11) * *p as u32;
        let r = if self.code < bound {
            self.range = bound;
            *p += (2048 - *p) >> 5;
            0
        } else {
            self.range -= bound;
            self.code -= bound;
            *p -= *p >> 5;
            1
        };
        self.normalize();
        r
    }

    #[inline(always)]
    fn direct(&mut self, n: u32) -> u32 {
        // Branch-free (the bits are random).
        let mut v = 0u32;
        for _ in 0..n {
            self.range >>= 1;
            self.code = self.code.wrapping_sub(self.range);
            let t = 0u32.wrapping_sub(self.code >> 31);
            self.code = self.code.wrapping_add(self.range & t);
            v = (v << 1).wrapping_add(t.wrapping_add(1));
            self.normalize();
        }
        v
    }

    /// Branch-free bit for unpredictable bits (bit trees, literals).
    #[inline(always)]
    fn bit_nb(&mut self, p: &mut u16) -> u32 {
        let pv = *p as u32;
        let bound = (self.range >> 11) * pv;
        let bit = (self.code >= bound) as u32;
        let m = 0u32.wrapping_sub(bit);
        self.range = (bound & !m) | (self.range.wrapping_sub(bound) & m);
        self.code = self.code.wrapping_sub(bound & m);
        *p = (pv + (((2048 - pv) >> 5) & !m) - ((pv >> 5) & m)) as u16;
        self.normalize();
        bit
    }

    #[inline(always)]
    fn tree(&mut self, probs: &mut [u16], bits: u32) -> u32 {
        debug_assert!(probs.len() >= 1 << bits);
        let mut m = 1usize;
        for _ in 0..bits {
            m = (m << 1) | self.bit_nb(&mut probs[m]) as usize;
        }
        (m - (1 << bits)) as u32
    }

    #[inline(always)]
    fn tree_rev(&mut self, probs: &mut [u16], bits: u32) -> u32 {
        let mut m = 1usize;
        let mut v = 0u32;
        for i in 0..bits {
            let b = self.bit_nb(&mut probs[m]);
            m = (m << 1) | b as usize;
            v |= b << i;
        }
        v
    }

    /// Reverse bit tree whose probabilities start at `probs[base - 1]`
    /// (liblzma's `pos_special + dist - slot - 1`).
    #[inline(always)]
    fn tree_rev_at(&mut self, probs: &mut [u16], base: usize, bits: u32) -> u32 {
        let mut m = 1usize;
        let mut v = 0u32;
        for i in 0..bits {
            let b = self.bit_nb(&mut probs[base + m - 1]);
            m = (m << 1) | b as usize;
            v |= b << i;
        }
        v
    }

    /// Bytes consumed so far.
    pub fn consumed(&self) -> usize {
        self.pos
    }

    /// A finished stream leaves code 0 (LZMA2 chunks end exactly).
    pub fn finished_ok(&self) -> bool {
        self.code == 0
    }
}

// ------------------------------------------------------------ model

#[derive(Clone)]
struct LenDec {
    choice: u16,
    choice2: u16,
    low: [[u16; 8]; POS_STATES_MAX],
    mid: [[u16; 8]; POS_STATES_MAX],
    high: [u16; 256],
}

impl LenDec {
    fn new() -> LenDec {
        LenDec { choice: PROB_INIT, choice2: PROB_INIT, low: [[PROB_INIT; 8]; POS_STATES_MAX], mid: [[PROB_INIT; 8]; POS_STATES_MAX], high: [PROB_INIT; 256] }
    }
    #[inline(always)]
    fn decode(&mut self, rc: &mut RangeDec, ps: usize) -> usize {
        if rc.bit(&mut self.choice) == 0 {
            rc.tree(&mut self.low[ps], 3) as usize
        } else if rc.bit(&mut self.choice2) == 0 {
            8 + rc.tree(&mut self.mid[ps], 3) as usize
        } else {
            16 + rc.tree(&mut self.high, 8) as usize
        }
    }
}

/// lc/lp/pb from a properties byte.
pub fn props(b: u8) -> R<(u32, u32, u32)> {
    if b >= 9 * 5 * 5 {
        return err("corrupt data (bad LZMA properties)");
    }
    let b = b as u32;
    Ok((b % 9, (b / 9) % 5, b / 45))
}

/// LZMA decoder state; survives across LZMA2 chunks.
pub struct Lzma {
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
    pos_special: [u16; NUM_FULL_DISTANCES - END_POS_MODEL_INDEX],
    align: [u16; 1 << ALIGN_BITS],
    len: LenDec,
    rep_len: LenDec,
    state: usize,
    reps: [u32; 4],
    /// A match that did not fit in the previous chunk.
    pending: usize,
}

impl Lzma {
    pub fn new(lc: u32, lp: u32, pb: u32) -> Lzma {
        Lzma {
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
            pos_special: [PROB_INIT; NUM_FULL_DISTANCES - END_POS_MODEL_INDEX],
            align: [PROB_INIT; 1 << ALIGN_BITS],
            len: LenDec::new(),
            rep_len: LenDec::new(),
            state: 0,
            reps: [0; 4],
            pending: 0,
        }
    }

    /// Reset probabilities and state (keeps lc/lp/pb unless given).
    pub fn reset(&mut self, p: Option<(u32, u32, u32)>) {
        let (lc, lp, pb) = p.unwrap_or((self.lc, self.lp, self.pb));
        *self = Lzma::new(lc, lp, pb);
    }

    /// Decode into `out` until it has grown by `limit` bytes (or, with
    /// `limit == None`, until the end marker). `dict_start` is where the
    /// dictionary begins in `out` (no match may reach before it).
    /// Returns true if the end marker was seen.
    pub fn decode(&mut self, rc_ref: &mut RangeDec, out: &mut Vec<u8>, dict_start: usize, limit: Option<usize>) -> R<bool> {
        // Everything hot lives in locals: the coder, the output pointer
        // and length (stores to the probabilities cannot alias them).
        let mut rc = *rc_ref;
        let end = limit.map(|l| out.len() + l);
        match end {
            Some(e) => out.reserve(e - out.len() + MATCH_MAX_LEN),
            None => out.reserve(1 << 16),
        }
        let pb_mask = (1usize << self.pb) - 1;
        let lp_mask = (1usize << self.lp) - 1;
        let lc = self.lc;
        let mut buf = OutBuf { v: out, len: 0 };
        buf.len = buf.v.len();
        // Finish a match cut by the previous chunk boundary.
        if self.pending > 0 {
            let dist = self.reps[0] as usize + 1;
            let n = match end {
                Some(e) => self.pending.min(e - buf.len),
                None => self.pending,
            };
            buf.copy_match(dist, n);
            self.pending -= n;
        }
        let mut state = self.state;
        let mut reps = self.reps;
        let ended = loop {
            let pos = buf.len;
            match end {
                Some(e) => {
                    if pos >= e {
                        break false;
                    }
                }
                None => buf.ensure(MATCH_MAX_LEN),
            }
            if rc.pos > rc.src.len() + 4 {
                buf.finish();
                return err("corrupt data (unexpected end of input)");
            }
            let ps = pos & pb_mask;
            if rc.bit(&mut self.is_match[state][ps]) == 0 {
                // Literal.
                let prev = if pos > dict_start { buf.at(pos - 1) as usize } else { 0 };
                let base = 0x300 * (((pos & lp_mask) << lc) + (prev >> (8 - lc)));
                let probs: &mut [u16; 0x300] = (&mut self.literal[base..base + 0x300]).try_into().unwrap();
                let mut sym = 1usize;
                if state >= 7 {
                    let d = reps[0] as usize + 1;
                    if d > pos - dict_start {
                        buf.finish();
                        return err("corrupt data (distance too far)");
                    }
                    let mut mb = (buf.at(pos - d) as usize) << 1;
                    let mut offs = 0x100usize;
                    while sym < 0x100 {
                        let bitm = mb & offs;
                        mb <<= 1;
                        let b = rc.bit_nb(&mut probs[offs + bitm + sym]) as usize;
                        sym = (sym << 1) | b;
                        offs &= if b == 0 { !bitm } else { bitm };
                    }
                } else {
                    while sym < 0x100 {
                        sym = (sym << 1) | rc.bit_nb(&mut probs[sym & 0xFF]) as usize;
                    }
                }
                buf.push(sym as u8);
                state = if state < 4 {
                    0
                } else if state < 10 {
                    state - 3
                } else {
                    state - 6
                };
                continue;
            }
            let len;
            if rc.bit(&mut self.is_rep[state]) == 0 {
                // Match with a new distance.
                len = self.len.decode(&mut rc, ps);
                state = if state < 7 { 7 } else { 10 };
                let ls = len.min(3);
                let slot = rc.tree(&mut self.pos_slot[ls], 6);
                let dist = if slot < 4 {
                    slot
                } else {
                    let nd = (slot >> 1) - 1;
                    let mut d = (2 | (slot & 1)) << nd;
                    if (slot as usize) < END_POS_MODEL_INDEX {
                        let base = d as usize - slot as usize;
                        d += rc.tree_rev_at(&mut self.pos_special, base, nd);
                    } else {
                        d += rc.direct(nd - ALIGN_BITS) << ALIGN_BITS;
                        d += rc.tree_rev(&mut self.align, ALIGN_BITS);
                    }
                    d
                };
                if dist == 0xFFFF_FFFF {
                    break true;
                }
                reps = [dist, reps[0], reps[1], reps[2]];
            } else {
                if rc.bit(&mut self.is_rep0[state]) == 0 {
                    if rc.bit(&mut self.is_rep0_long[state][ps]) == 0 {
                        // Short rep: one byte at distance rep0.
                        state = if state < 7 { 9 } else { 11 };
                        let d = reps[0] as usize + 1;
                        if d > pos - dict_start {
                            buf.finish();
                            return err("corrupt data (distance too far)");
                        }
                        let b = buf.at(pos - d);
                        buf.push(b);
                        continue;
                    }
                } else {
                    let d;
                    if rc.bit(&mut self.is_rep1[state]) == 0 {
                        d = reps[1];
                    } else {
                        if rc.bit(&mut self.is_rep2[state]) == 0 {
                            d = reps[2];
                        } else {
                            d = reps[3];
                            reps[3] = reps[2];
                        }
                        reps[2] = reps[1];
                    }
                    reps[1] = reps[0];
                    reps[0] = d;
                }
                len = self.rep_len.decode(&mut rc, ps);
                state = if state < 7 { 8 } else { 11 };
            }
            let dist = reps[0] as usize + 1;
            if dist > pos - dict_start {
                buf.finish();
                return err("corrupt data (distance too far)");
            }
            let mut n = len + MATCH_MIN_LEN;
            if let Some(e) = end {
                let room = e - pos;
                if n > room {
                    self.pending = n - room;
                    n = room;
                }
            }
            buf.copy_match(dist, n);
        };
        buf.finish();
        self.state = state;
        self.reps = reps;
        *rc_ref = rc;
        Ok(ended)
    }
}

const MATCH_MAX_LEN: usize = 273;

/// The output while decoding: writes go to reserved capacity, the length
/// is a local (set on the Vec by `finish`).
struct OutBuf<'a> {
    v: &'a mut Vec<u8>,
    len: usize,
}

impl OutBuf<'_> {
    /// Room for `n` more bytes.
    #[inline(always)]
    fn ensure(&mut self, n: usize) {
        if self.len + n > self.v.capacity() {
            self.finish();
            self.v.reserve(n.max(self.v.capacity()));
        }
    }

    #[inline(always)]
    fn at(&self, i: usize) -> u8 {
        debug_assert!(i < self.len);
        // SAFETY: i < len, and bytes below len are initialised.
        unsafe { *self.v.as_ptr().add(i) }
    }

    #[inline(always)]
    fn push(&mut self, b: u8) {
        debug_assert!(self.len < self.v.capacity());
        // SAFETY: the caller reserved room (`ensure` or the chunk size).
        unsafe { *self.v.as_mut_ptr().add(self.len) = b };
        self.len += 1;
    }

    /// Copy `n` bytes from `dist` back (overlap repeats the period).
    #[inline(always)]
    fn copy_match(&mut self, dist: usize, n: usize) {
        debug_assert!(dist <= self.len && self.len + n <= self.v.capacity());
        let p = self.v.as_mut_ptr();
        // SAFETY: source bytes lie below len (initialised), destination is
        // reserved capacity; overlapping copies go byte by byte forward.
        unsafe {
            let src = p.add(self.len - dist);
            let dst = p.add(self.len);
            if dist >= n {
                if n <= 16 && dist >= 16 && self.len + 16 <= self.v.capacity() {
                    std::ptr::copy_nonoverlapping(src, dst, 16);
                } else {
                    std::ptr::copy_nonoverlapping(src, dst, n);
                }
            } else {
                for i in 0..n {
                    *dst.add(i) = *src.add(i);
                }
            }
        }
        self.len += n;
    }

    fn finish(&mut self) {
        // SAFETY: every byte below len was written.
        unsafe { self.v.set_len(self.len) };
    }
}

// ------------------------------------------------------------ LZMA2

/// Decode an LZMA2 stream starting at `src`; returns bytes of `src`
/// consumed. Output is appended to `out`.
pub fn decode_lzma2(src: &[u8], out: &mut Vec<u8>) -> R<usize> {
    let mut i = 0;
    let mut lz: Option<Lzma> = None;
    let mut dict_start = out.len();
    let mut need_dict_reset = true;
    let mut need_props = true;
    loop {
        let Some(&c) = src.get(i) else { return err("corrupt data (truncated LZMA2 stream)") };
        i += 1;
        if c == 0 {
            return Ok(i);
        }
        if c == 1 || c == 2 {
            if c == 1 {
                dict_start = out.len();
                need_dict_reset = false;
            } else if need_dict_reset {
                return err("corrupt data (LZMA2 dictionary not reset)");
            }
            if i + 2 > src.len() {
                return err("corrupt data (truncated LZMA2 chunk)");
            }
            let n = u16::from_be_bytes([src[i], src[i + 1]]) as usize + 1;
            i += 2;
            if i + n > src.len() {
                return err("corrupt data (truncated LZMA2 chunk)");
            }
            out.extend_from_slice(&src[i..i + n]);
            i += n;
            if let Some(l) = lz.as_mut() {
                l.pending = 0;
            }
            continue;
        }
        if c < 0x80 {
            return err("corrupt data (bad LZMA2 control byte)");
        }
        if i + 4 > src.len() {
            return err("corrupt data (truncated LZMA2 chunk)");
        }
        let unpacked = (((c & 0x1F) as usize) << 16) + u16::from_be_bytes([src[i], src[i + 1]]) as usize + 1;
        let packed = u16::from_be_bytes([src[i + 2], src[i + 3]]) as usize + 1;
        i += 4;
        let mode = (c >> 5) & 3;
        if mode == 3 {
            dict_start = out.len();
            need_dict_reset = false;
        } else if need_dict_reset {
            return err("corrupt data (LZMA2 dictionary not reset)");
        }
        let p = if mode >= 2 {
            let Some(&b) = src.get(i) else { return err("corrupt data (truncated LZMA2 chunk)") };
            i += 1;
            let (lc, lp, pb) = props(b)?;
            if lc + lp > 4 {
                return err("corrupt data (bad LZMA2 properties)");
            }
            need_props = false;
            Some((lc, lp, pb))
        } else {
            if need_props {
                return err("corrupt data (LZMA2 properties missing)");
            }
            None
        };
        match (&mut lz, mode) {
            (None, _) => match p {
                Some((lc, lp, pb)) => lz = Some(Lzma::new(lc, lp, pb)),
                None => return err("corrupt data (LZMA2 properties missing)"),
            },
            (Some(l), m) if m >= 1 => l.reset(p),
            _ => {}
        }
        if i + packed > src.len() {
            return err("corrupt data (truncated LZMA2 chunk)");
        }
        let chunk = &src[i..i + packed];
        let mut rc = RangeDec::new(chunk)?;
        let l = lz.as_mut().unwrap();
        if l.decode(&mut rc, out, dict_start, Some(unpacked))? {
            return err("corrupt data (end marker in LZMA2 chunk)");
        }
        if rc.consumed() != packed || !rc.finished_ok() {
            return err("corrupt data (LZMA2 chunk size mismatch)");
        }
        i += packed;
    }
}

/// Dictionary size from the LZMA2 filter property byte.
pub fn lzma2_dict_size(b: u8) -> R<u64> {
    if b > 40 {
        return err("corrupt data (bad LZMA2 dictionary size)");
    }
    if b == 40 {
        return Ok(0xFFFF_FFFF);
    }
    Ok((2 | (b as u64 & 1)) << (b / 2 + 11))
}

// ------------------------------------------------------------ .lzma (alone)

/// Does this look like a `.lzma` file? (No magic; xz uses these checks.)
pub fn is_lzma_alone(b: &[u8]) -> bool {
    if b.len() < 13 || b[0] >= 9 * 5 * 5 {
        return false;
    }
    let dict = u32::from_le_bytes([b[1], b[2], b[3], b[4]]);
    let size = u64::from_le_bytes(b[5..13].try_into().unwrap());
    // Dictionary 2^n or 2^n + 2^(n-1); size known (< 256 GiB) or unknown.
    let pow_ok = dict == 0xFFFF_FFFF || {
        let d = dict.max(1 << 12);
        let n = 31 - d.leading_zeros();
        d == 1 << n || d == (1 << n) | (1 << (n - 1))
    };
    pow_ok && (size == u64::MAX || size < (1 << 38))
}

/// Decode a whole `.lzma` file (concatenation is not part of the format).
pub fn decode_alone(b: &[u8]) -> R<Vec<u8>> {
    if b.len() < 13 {
        return err("file format not recognized");
    }
    let (lc, lp, pb) = props(b[0])?;
    let size = u64::from_le_bytes(b[5..13].try_into().unwrap());
    let mut out = Vec::new();
    let mut lz = Lzma::new(lc, lp, pb);
    let mut rc = RangeDec::new(&b[13..])?;
    let known = (size != u64::MAX).then_some(size as usize);
    let ended = lz.decode(&mut rc, &mut out, 0, known)?;
    if known.is_none() && !ended {
        return err("corrupt data (no end marker)");
    }
    if rc.consumed() > b.len() - 13 {
        return err("unexpected end of input");
    }
    Ok(out)
}
