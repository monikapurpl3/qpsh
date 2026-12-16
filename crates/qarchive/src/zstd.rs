//! Zstandard decoder (RFC 8878), whole-buffer: frames, raw/RLE/compressed
//! blocks, Huffman literals (1 and 4 streams), FSE sequences with
//! predefined/RLE/compressed/repeat tables and repeat offsets. No
//! dictionaries (conda packages and repodata don't use them).

type R<T> = Result<T, String>;

fn err<T>(m: &str) -> R<T> {
    Err(format!("zstd: {m}"))
}

// ------------------------------------------------------------ bit readers

/// Forward little-endian bit reader (FSE table headers).
struct Fwd<'a> {
    b: &'a [u8],
    bit: usize,
}

impl Fwd<'_> {
    fn read(&mut self, n: u32) -> R<u32> {
        let mut v = 0u32;
        for i in 0..n {
            let byte = self.bit / 8;
            if byte >= self.b.len() {
                return err("truncated table header");
            }
            v |= (((self.b[byte] >> (self.bit % 8)) & 1) as u32) << i;
            self.bit += 1;
        }
        Ok(v)
    }
    fn rewind(&mut self, n: usize) {
        self.bit -= n;
    }
    fn bytes_used(&self) -> usize {
        self.bit.div_ceil(8)
    }
}

/// Backward bit reader: starts after the final 1-bit marker of the last
/// byte; reads past the start yield zeros and make `off` negative.
struct Back<'a> {
    b: &'a [u8],
    off: i64,
}

impl<'a> Back<'a> {
    fn new(b: &'a [u8]) -> R<Back<'a>> {
        let Some(&last) = b.last() else { return err("empty bitstream") };
        if last == 0 {
            return err("bitstream without end marker");
        }
        let hb = 7 - last.leading_zeros() as i64;
        Ok(Back { b, off: (b.len() as i64 - 1) * 8 + hb })
    }
    #[inline]
    fn read(&mut self, n: u32) -> u64 {
        if n == 0 {
            return 0;
        }
        self.off -= n as i64;
        let (mut start, mut bits) = (self.off, n as i64);
        if start < 0 {
            bits += start;
            start = 0;
        }
        let mut v = 0u64;
        if bits > 0 {
            let s = start as usize;
            // Gather up to 8 bytes little-endian from byte s/8.
            let byte = s / 8;
            let shift = s % 8;
            let mut w = 0u64;
            for k in 0..9 {
                if byte + k < self.b.len() && k < 8 {
                    w |= (self.b[byte + k] as u64) << (8 * k);
                }
            }
            let mut val = w >> shift;
            if shift + bits as usize > 64 && byte + 8 < self.b.len() {
                val |= (self.b[byte + 8] as u64) << (64 - shift);
            }
            v = if bits >= 64 { val } else { val & ((1u64 << bits) - 1) };
        }
        if self.off < 0 {
            let z = -self.off;
            v = if z >= 64 { 0 } else { v << z };
        }
        v
    }
}

// ------------------------------------------------------------ FSE

#[derive(Clone, Default)]
struct Fse {
    log: u32,
    sym: Vec<u8>,
    bits: Vec<u8>,
    base: Vec<u16>,
}

impl Fse {
    fn build(norm: &[i16], log: u32) -> R<Fse> {
        let size = 1usize << log;
        let mut sym = vec![0u8; size];
        let mut next = vec![0u32; norm.len()];
        let mut high = size;
        for (s, &n) in norm.iter().enumerate() {
            if n == -1 {
                high -= 1;
                sym[high] = s as u8;
                next[s] = 1;
            }
        }
        let step = (size >> 1) + (size >> 3) + 3;
        let mask = size - 1;
        let mut pos = 0usize;
        for (s, &n) in norm.iter().enumerate() {
            if n <= 0 {
                continue;
            }
            next[s] = n as u32;
            for _ in 0..n {
                sym[pos] = s as u8;
                loop {
                    pos = (pos + step) & mask;
                    if pos < high {
                        break;
                    }
                }
            }
        }
        if pos != 0 {
            return err("bad FSE distribution");
        }
        let mut bits = vec![0u8; size];
        let mut base = vec![0u16; size];
        for i in 0..size {
            let s = sym[i] as usize;
            let ns = next[s];
            next[s] += 1;
            let hb = 31 - ns.leading_zeros();
            let nb = log - hb;
            bits[i] = nb as u8;
            base[i] = ((ns << nb) - size as u32) as u16;
        }
        Ok(Fse { log, sym, bits, base })
    }

    fn rle(symbol: u8) -> Fse {
        Fse { log: 0, sym: vec![symbol], bits: vec![0], base: vec![0] }
    }

    /// Parse a table description; returns the table and bytes consumed.
    fn read(src: &[u8], max_log: u32, max_sym: usize) -> R<(Fse, usize)> {
        let mut r = Fwd { b: src, bit: 0 };
        let log = 5 + r.read(4)?;
        if log > max_log {
            return err("FSE accuracy log too large");
        }
        let mut remaining: i32 = 1 << log;
        let mut norm: Vec<i16> = Vec::new();
        while remaining > 0 && norm.len() <= max_sym {
            let bits = 32 - ((remaining + 1) as u32).leading_zeros();
            let mut val = r.read(bits)?;
            let lower = (1u32 << (bits - 1)) - 1;
            let threshold = (1u32 << bits) - 1 - (remaining as u32 + 1);
            if (val & lower) < threshold {
                r.rewind(1);
                val &= lower;
            } else if val > lower {
                val -= threshold;
            }
            let p = val as i32 - 1;
            remaining -= p.abs();
            norm.push(p as i16);
            if p == 0 {
                loop {
                    let rep = r.read(2)?;
                    for _ in 0..rep {
                        norm.push(0);
                    }
                    if rep != 3 {
                        break;
                    }
                }
            }
        }
        if remaining != 0 || norm.len() > max_sym + 1 {
            return err("corrupt FSE table");
        }
        Ok((Fse::build(&norm, log)?, r.bytes_used()))
    }
}

pub(crate) const LL_DEFAULT: [i16; 36] = [4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1, -1, -1, -1, -1];
pub(crate) const ML_DEFAULT: [i16; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];
pub(crate) const OF_DEFAULT: [i16; 29] = [1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1];

pub(crate) const LL_BASE: [u32; 36] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28, 32, 40, 48, 64, 128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536,
];
pub(crate) const LL_BITS: [u8; 36] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
pub(crate) const ML_BASE: [u32; 53] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 37, 39, 41, 43, 47, 51, 59, 67, 83, 99, 131, 259, 515, 1027, 2051, 4099,
    8195, 16387, 32771, 65539,
];
pub(crate) const ML_BITS: [u8; 53] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
];

// ------------------------------------------------------------ Huffman

#[derive(Clone, Default)]
struct Huf {
    max_bits: u32,
    sym: Vec<u8>,
    bits: Vec<u8>,
}

impl Huf {
    fn from_weights(w: &[u8]) -> R<Huf> {
        // The last weight is implied: the sum must reach a power of two.
        let mut total: u32 = 0;
        for &x in w {
            if x > 12 {
                return err("Huffman weight too large");
            }
            if x > 0 {
                total += 1 << (x - 1);
            }
        }
        if total == 0 {
            return err("empty Huffman table");
        }
        let max_bits = 32 - total.leading_zeros();
        let left = (1u32 << max_bits) - total;
        if !left.is_power_of_two() {
            return err("bad Huffman weights");
        }
        let last = left.trailing_zeros() + 1;
        let mut weights = w.to_vec();
        weights.push(last as u8);
        if max_bits > 11 {
            return err("Huffman code too long");
        }
        let n = weights.len();
        let mut nbits = vec![0u32; n];
        let mut rank_count = [0u32; 13];
        for i in 0..n {
            nbits[i] = if weights[i] > 0 { max_bits + 1 - weights[i] as u32 } else { 0 };
            rank_count[nbits[i] as usize] += 1;
        }
        let size = 1usize << max_bits;
        let mut sym = vec![0u8; size];
        let mut bits = vec![0u8; size];
        let mut rank_idx = [0usize; 13];
        rank_idx[max_bits as usize] = 0;
        for i in (1..=max_bits as usize).rev() {
            rank_idx[i - 1] = rank_idx[i] + rank_count[i] as usize * (1 << (max_bits as usize - i));
            for b in bits.iter_mut().take(rank_idx[i - 1]).skip(rank_idx[i]) {
                *b = i as u8;
            }
        }
        for i in 0..n {
            if nbits[i] != 0 {
                let code = rank_idx[nbits[i] as usize];
                let len = 1usize << (max_bits - nbits[i]);
                if code + len > size {
                    return err("bad Huffman table");
                }
                for s in sym.iter_mut().skip(code).take(len) {
                    *s = i as u8;
                }
                rank_idx[nbits[i] as usize] += len;
            }
        }
        Ok(Huf { max_bits, sym, bits })
    }

    /// Tree description; returns table and bytes consumed.
    fn read(src: &[u8]) -> R<(Huf, usize)> {
        let Some(&h) = src.first() else { return err("missing Huffman header") };
        if h >= 128 {
            let n = (h - 127) as usize;
            let nbytes = n.div_ceil(2);
            if src.len() < 1 + nbytes {
                return err("truncated Huffman weights");
            }
            let mut w = Vec::with_capacity(n);
            for i in 0..n {
                let b = src[1 + i / 2];
                w.push(if i % 2 == 0 { b >> 4 } else { b & 15 });
            }
            return Ok((Huf::from_weights(&w)?, 1 + nbytes));
        }
        let size = h as usize;
        if src.len() < 1 + size {
            return err("truncated Huffman weights");
        }
        let data = &src[1..1 + size];
        let (fse, used) = Fse::read(data, 6, 255)?;
        let mut br = Back::new(&data[used..])?;
        let mut s1 = br.read(fse.log) as usize;
        let mut s2 = br.read(fse.log) as usize;
        let mut w = Vec::new();
        loop {
            if w.len() > 255 {
                return err("too many Huffman weights");
            }
            w.push(fse.sym[s1]);
            s1 = fse.base[s1] as usize + br.read(fse.bits[s1] as u32) as usize;
            if br.off < 0 {
                w.push(fse.sym[s2]);
                break;
            }
            w.push(fse.sym[s2]);
            s2 = fse.base[s2] as usize + br.read(fse.bits[s2] as u32) as usize;
            if br.off < 0 {
                w.push(fse.sym[s1]);
                break;
            }
        }
        Ok((Huf::from_weights(&w)?, 1 + size))
    }

    fn decode_stream(&self, src: &[u8], n: usize, out: &mut Vec<u8>) -> R<()> {
        let mut br = Back::new(src)?;
        let mask = (1usize << self.max_bits) - 1;
        let mut state = br.read(self.max_bits) as usize;
        for _ in 0..n {
            out.push(self.sym[state]);
            let nb = self.bits[state] as u32;
            state = ((state << nb) + br.read(nb) as usize) & mask;
        }
        if br.off < -(self.max_bits as i64) {
            return err("Huffman stream overrun");
        }
        Ok(())
    }
}

// ------------------------------------------------------------ frames

struct Ctx {
    huf: Option<Huf>,
    ll: Option<Fse>,
    of: Option<Fse>,
    ml: Option<Fse>,
    rep: [usize; 3],
}

fn le(b: &[u8], n: usize) -> u64 {
    let mut v = 0u64;
    for i in 0..n {
        v |= (b[i] as u64) << (8 * i);
    }
    v
}

/// Decompress every frame in `src`.
pub fn decompress(src: &[u8]) -> R<Vec<u8>> {
    let mut out = Vec::with_capacity(src.len() * 4);
    let mut p = 0usize;
    while p < src.len() {
        if src.len() - p < 4 {
            return err("trailing garbage");
        }
        let magic = le(&src[p..], 4) as u32;
        if (magic & 0xFFFF_FFF0) == 0x184D_2A50 {
            if src.len() - p < 8 {
                return err("truncated skippable frame");
            }
            let n = le(&src[p + 4..], 4) as usize;
            p += 8 + n;
            continue;
        }
        if magic != 0xFD2F_B528 {
            return err("not a zstd frame");
        }
        p = frame(src, p + 4, &mut out)?;
    }
    Ok(out)
}

fn frame(src: &[u8], mut p: usize, out: &mut Vec<u8>) -> R<usize> {
    let Some(&fhd) = src.get(p) else { return err("truncated frame header") };
    p += 1;
    let fcs_flag = fhd >> 6;
    let single = fhd & 0x20 != 0;
    let checksum = fhd & 0x04 != 0;
    let did_flag = fhd & 3;
    if fhd & 0x08 != 0 {
        return err("reserved bit set");
    }
    if !single {
        p += 1; // window descriptor: the whole output is our window
    }
    let did_len = [0, 1, 2, 4][did_flag as usize];
    if did_len > 0 && src.len() >= p + did_len && le(&src[p..], did_len) != 0 {
        return err("dictionaries are not supported");
    }
    p += did_len;
    let fcs_len = match fcs_flag {
        0 => usize::from(single),
        1 => 2,
        2 => 4,
        _ => 8,
    };
    if src.len() < p + fcs_len {
        return err("truncated frame header");
    }
    if fcs_len > 0 {
        let mut fcs = le(&src[p..], fcs_len);
        if fcs_len == 2 {
            fcs += 256;
        }
        out.reserve(fcs.min(1 << 31) as usize);
    }
    p += fcs_len;
    let mut cx = Ctx { huf: None, ll: None, of: None, ml: None, rep: [1, 4, 8] };
    let frame_start = out.len();
    loop {
        if src.len() < p + 3 {
            return err("truncated block header");
        }
        let h = le(&src[p..], 3) as u32;
        p += 3;
        let last = h & 1 != 0;
        let ty = (h >> 1) & 3;
        let size = (h >> 3) as usize;
        match ty {
            0 => {
                if src.len() < p + size {
                    return err("truncated raw block");
                }
                out.extend_from_slice(&src[p..p + size]);
                p += size;
            }
            1 => {
                let Some(&b) = src.get(p) else { return err("truncated RLE block") };
                out.resize(out.len() + size, b);
                p += 1;
            }
            2 => {
                if src.len() < p + size {
                    return err("truncated compressed block");
                }
                block(&src[p..p + size], &mut cx, out, frame_start)?;
                p += size;
            }
            _ => return err("reserved block type"),
        }
        if last {
            break;
        }
    }
    if checksum {
        p += 4;
    }
    Ok(p)
}

fn block(src: &[u8], cx: &mut Ctx, out: &mut Vec<u8>, frame_start: usize) -> R<()> {
    // ---- literals
    let Some(&b0) = src.first() else { return err("empty block") };
    let lt = b0 & 3;
    let sf = (b0 >> 2) & 3;
    let mut literals: Vec<u8>;
    let mut p;
    match lt {
        0 | 1 => {
            let (regen, hl) = match sf {
                0 | 2 => ((b0 >> 3) as usize, 1),
                1 => {
                    if src.len() < 2 {
                        return err("truncated literals header");
                    }
                    (((b0 >> 4) as usize) | ((src[1] as usize) << 4), 2)
                }
                _ => {
                    if src.len() < 3 {
                        return err("truncated literals header");
                    }
                    (((b0 >> 4) as usize) | ((src[1] as usize) << 4) | ((src[2] as usize) << 12), 3)
                }
            };
            p = hl;
            if lt == 0 {
                if src.len() < p + regen {
                    return err("truncated raw literals");
                }
                literals = src[p..p + regen].to_vec();
                p += regen;
            } else {
                let Some(&b) = src.get(p) else { return err("truncated RLE literals") };
                literals = vec![b; regen];
                p += 1;
            }
        }
        _ => {
            let (hl, bits) = match sf {
                0 | 1 => (3, 10),
                2 => (4, 14),
                _ => (5, 18),
            };
            if src.len() < hl {
                return err("truncated literals header");
            }
            let h = le(src, hl);
            let mask = (1u64 << bits) - 1;
            let regen = ((h >> 4) & mask) as usize;
            let comp = ((h >> (4 + bits)) & mask) as usize;
            let streams = if sf == 0 { 1 } else { 4 };
            p = hl;
            if src.len() < p + comp {
                return err("truncated compressed literals");
            }
            let mut data = &src[p..p + comp];
            p += comp;
            if lt == 2 {
                let (h, used) = Huf::read(data)?;
                cx.huf = Some(h);
                data = &data[used..];
            }
            let Some(huf) = cx.huf.as_ref() else { return err("treeless literals without a table") };
            literals = Vec::with_capacity(regen);
            if streams == 1 {
                huf.decode_stream(data, regen, &mut literals)?;
            } else {
                if data.len() < 6 {
                    return err("truncated jump table");
                }
                let s1 = le(data, 2) as usize;
                let s2 = le(&data[2..], 2) as usize;
                let s3 = le(&data[4..], 2) as usize;
                let body = &data[6..];
                if s1 + s2 + s3 > body.len() {
                    return err("bad jump table");
                }
                let seg = regen.div_ceil(4);
                let last = regen.checked_sub(3 * seg).ok_or("zstd: bad literal size")?;
                huf.decode_stream(&body[..s1], seg, &mut literals)?;
                huf.decode_stream(&body[s1..s1 + s2], seg, &mut literals)?;
                huf.decode_stream(&body[s1 + s2..s1 + s2 + s3], seg, &mut literals)?;
                huf.decode_stream(&body[s1 + s2 + s3..], last, &mut literals)?;
            }
        }
    }

    // ---- sequences
    let s = &src[p..];
    let Some(&n0) = s.first() else {
        out.extend_from_slice(&literals);
        return Ok(());
    };
    let (nseq, mut q) = if n0 == 0 {
        out.extend_from_slice(&literals);
        return Ok(());
    } else if n0 < 128 {
        (n0 as usize, 1)
    } else if n0 < 255 {
        if s.len() < 2 {
            return err("truncated sequence count");
        }
        ((((n0 - 128) as usize) << 8) + s[1] as usize, 2)
    } else {
        if s.len() < 3 {
            return err("truncated sequence count");
        }
        (s[1] as usize + ((s[2] as usize) << 8) + 0x7F00, 3)
    };
    let Some(&modes) = s.get(q) else { return err("missing sequence modes") };
    q += 1;
    let table = |mode: u8, slot: &mut Option<Fse>, def: &[i16], def_log: u32, max_log: u32, max_sym: usize, q: &mut usize| -> R<()> {
        match mode {
            0 => *slot = Some(Fse::build(def, def_log)?),
            1 => {
                let Some(&b) = s.get(*q) else { return err("missing RLE symbol") };
                *slot = Some(Fse::rle(b));
                *q += 1;
            }
            2 => {
                let (t, used) = Fse::read(&s[*q..], max_log, max_sym)?;
                *slot = Some(t);
                *q += used;
            }
            _ => {
                if slot.is_none() {
                    return err("repeat table without a previous one");
                }
            }
        }
        Ok(())
    };
    table(modes >> 6, &mut cx.ll, &LL_DEFAULT, 6, 9, 35, &mut q)?;
    table((modes >> 4) & 3, &mut cx.of, &OF_DEFAULT, 5, 8, 31, &mut q)?;
    table((modes >> 2) & 3, &mut cx.ml, &ML_DEFAULT, 6, 9, 52, &mut q)?;
    let (ll, of, ml) = (cx.ll.as_ref().unwrap(), cx.of.as_ref().unwrap(), cx.ml.as_ref().unwrap());
    let mut br = Back::new(&s[q..])?;
    let mut sll = br.read(ll.log) as usize;
    let mut sof = br.read(of.log) as usize;
    let mut sml = br.read(ml.log) as usize;
    let mut lit_pos = 0usize;
    for i in 0..nseq {
        let ofc = of.sym[sof] as u32;
        let llc = ll.sym[sll] as usize;
        let mlc = ml.sym[sml] as usize;
        if ofc > 31 || llc >= 36 || mlc >= 53 {
            return err("bad sequence code");
        }
        let ofv = (1u64 << ofc) + br.read(ofc);
        let mlen = ML_BASE[mlc] as usize + br.read(ML_BITS[mlc] as u32) as usize;
        let llen = LL_BASE[llc] as usize + br.read(LL_BITS[llc] as u32) as usize;
        let offset = if ofv > 3 {
            let o = (ofv - 3) as usize;
            cx.rep = [o, cx.rep[0], cx.rep[1]];
            o
        } else {
            let idx = ofv as usize + usize::from(llen == 0);
            match idx {
                1 => cx.rep[0],
                2 => {
                    let o = cx.rep[1];
                    cx.rep = [o, cx.rep[0], cx.rep[2]];
                    o
                }
                3 => {
                    let o = cx.rep[2];
                    cx.rep = [o, cx.rep[0], cx.rep[1]];
                    o
                }
                _ => {
                    let o = cx.rep[0].wrapping_sub(1);
                    cx.rep = [o, cx.rep[0], cx.rep[1]];
                    o
                }
            }
        };
        if lit_pos + llen > literals.len() {
            return err("literal length out of range");
        }
        out.extend_from_slice(&literals[lit_pos..lit_pos + llen]);
        lit_pos += llen;
        if offset == 0 || offset > out.len() - frame_start {
            return err("match offset out of range");
        }
        let start = out.len() - offset;
        if offset >= mlen {
            out.extend_from_within(start..start + mlen);
        } else {
            for k in 0..mlen {
                let b = out[start + k];
                out.push(b);
            }
        }
        if i + 1 < nseq {
            sll = ll.base[sll] as usize + br.read(ll.bits[sll] as u32) as usize;
            sml = ml.base[sml] as usize + br.read(ml.bits[sml] as u32) as usize;
            sof = of.base[sof] as usize + br.read(of.bits[sof] as u32) as usize;
        }
    }
    out.extend_from_slice(&literals[lit_pos..]);
    literals.clear();
    Ok(())
}

/// Compress (see `zstd_enc`).
pub fn compress(data: &[u8], level: i32) -> Vec<u8> {
    crate::zstd_enc::compress(data, level)
}
