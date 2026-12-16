//! bzip2 decoder (whole buffer, concatenated streams), for conda's older
//! `.tar.bz2` packages.

type R<T> = Result<T, String>;

fn err<T>(m: &str) -> R<T> {
    Err(format!("bzip2: {m}"))
}

struct Bits<'a> {
    b: &'a [u8],
    pos: usize, // bit position
}

impl Bits<'_> {
    #[inline]
    fn bit(&mut self) -> R<u32> {
        let byte = self.pos >> 3;
        if byte >= self.b.len() {
            return err("unexpected end of data");
        }
        let v = (self.b[byte] >> (7 - (self.pos & 7))) & 1;
        self.pos += 1;
        Ok(v as u32)
    }
    fn bits(&mut self, n: u32) -> R<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Ok(v)
    }
    fn align(&mut self) {
        self.pos = self.pos.div_ceil(8) * 8;
    }
}

/// Canonical Huffman decoding table for one group.
struct Table {
    limit: [i32; 21],
    base: [i32; 21],
    perm: Vec<u16>,
    min_len: u32,
}

impl Table {
    fn new(lens: &[u8]) -> R<Table> {
        let min_len = *lens.iter().min().unwrap() as u32;
        let max_len = *lens.iter().max().unwrap() as u32;
        if max_len > 20 || min_len == 0 {
            return err("bad code lengths");
        }
        let mut perm = Vec::with_capacity(lens.len());
        for l in min_len..=max_len {
            for (s, &x) in lens.iter().enumerate() {
                if x as u32 == l {
                    perm.push(s as u16);
                }
            }
        }
        let mut count = [0i32; 22];
        for &x in lens {
            count[x as usize] += 1;
        }
        let mut limit = [0i32; 21];
        let mut base = [0i32; 21];
        let (mut code, mut idx) = (0i32, 0i32);
        for l in 1..=20usize {
            base[l] = idx - code; // perm index = code + base
            code += count[l];
            idx += count[l];
            limit[l] = code - 1;
            code <<= 1;
        }
        Ok(Table { limit, base, perm, min_len })
    }

    fn decode(&self, r: &mut Bits) -> R<u16> {
        let mut code = r.bits(self.min_len)? as i32;
        let mut len = self.min_len as usize;
        loop {
            if len > 20 {
                return err("bad Huffman code");
            }
            if code <= self.limit[len] && self.limit[len] >= 0 || (code <= self.limit[len]) {
                let i = code + self.base[len];
                if i >= 0 && (i as usize) < self.perm.len() {
                    return Ok(self.perm[i as usize]);
                }
                return err("bad Huffman code");
            }
            code = (code << 1) | r.bit()? as i32;
            len += 1;
        }
    }
}

pub fn decompress(src: &[u8]) -> R<Vec<u8>> {
    let mut out = Vec::with_capacity(src.len() * 5);
    let mut r = Bits { b: src, pos: 0 };
    loop {
        // Stream header "BZh1".."BZh9".
        if r.pos / 8 + 4 > src.len() {
            break;
        }
        let p = r.pos / 8;
        if &src[p..p + 3] != b"BZh" || !(b'1'..=b'9').contains(&src[p + 3]) {
            if out.is_empty() {
                return err("not a bzip2 stream");
            }
            break; // trailing garbage after a complete stream
        }
        let max_block = (src[p + 3] - b'0') as usize * 100_000;
        r.pos += 32;
        loop {
            let magic = (r.bits(24)? as u64) << 24 | r.bits(24)? as u64;
            if magic == 0x1772_4538_5090 {
                r.bits(32)?; // combined CRC
                r.align();
                break;
            }
            if magic != 0x3141_5926_5359 {
                return err("bad block magic");
            }
            block(&mut r, max_block, &mut out)?;
        }
    }
    Ok(out)
}

fn block(r: &mut Bits, max_block: usize, out: &mut Vec<u8>) -> R<()> {
    r.bits(32)?; // block CRC
    if r.bit()? != 0 {
        return err("randomized blocks are not supported");
    }
    let orig_ptr = r.bits(24)? as usize;
    // Symbol map.
    let used16 = r.bits(16)?;
    let mut seq_to_unseq: Vec<u8> = Vec::with_capacity(256);
    for i in 0..16 {
        if used16 & (0x8000 >> i) != 0 {
            let m = r.bits(16)?;
            for j in 0..16 {
                if m & (0x8000 >> j) != 0 {
                    seq_to_unseq.push((i * 16 + j) as u8);
                }
            }
        }
    }
    if seq_to_unseq.is_empty() {
        return err("no symbols in use");
    }
    let alpha = seq_to_unseq.len() + 2;
    let n_groups = r.bits(3)? as usize;
    if !(2..=6).contains(&n_groups) {
        return err("bad group count");
    }
    let n_sel = r.bits(15)? as usize;
    if n_sel == 0 {
        return err("no selectors");
    }
    let mut mtf_groups: Vec<u8> = (0..n_groups as u8).collect();
    let mut selectors = Vec::with_capacity(n_sel);
    for _ in 0..n_sel {
        let mut j = 0usize;
        while r.bit()? == 1 {
            j += 1;
            if j >= n_groups {
                return err("bad selector");
            }
        }
        let v = mtf_groups[j];
        mtf_groups.copy_within(0..j, 1);
        mtf_groups[0] = v;
        selectors.push(v);
    }
    let mut tables = Vec::with_capacity(n_groups);
    for _ in 0..n_groups {
        let mut lens = vec![0u8; alpha];
        let mut cur = r.bits(5)? as i32;
        for l in lens.iter_mut() {
            loop {
                if !(1..=20).contains(&cur) {
                    return err("bad code length");
                }
                if r.bit()? == 0 {
                    break;
                }
                if r.bit()? == 0 {
                    cur += 1;
                } else {
                    cur -= 1;
                }
            }
            *l = cur as u8;
        }
        tables.push(Table::new(&lens)?);
    }
    // MTF + RLE2 decoding into tt.
    let eob = (alpha - 1) as u16;
    let mut mtf: Vec<u8> = (0..=255u8).collect();
    let mut tt: Vec<u32> = Vec::with_capacity(max_block);
    let mut counts = [0u32; 256];
    let (mut run, mut weight) = (0usize, 1usize);
    let mut group_pos = 0usize;
    let mut sel_i = 0usize;
    loop {
        if group_pos == 0 {
            if sel_i >= selectors.len() {
                return err("ran out of selectors");
            }
            group_pos = 50;
            sel_i += 1;
        }
        group_pos -= 1;
        let sym = tables[selectors[sel_i - 1] as usize].decode(r)?;
        if sym <= 1 {
            run += weight << sym;
            weight <<= 1;
            if run > max_block {
                return err("run too long");
            }
            continue;
        }
        if run > 0 {
            let b = seq_to_unseq[mtf[0] as usize];
            if tt.len() + run > max_block {
                return err("block too large");
            }
            counts[b as usize] += run as u32;
            tt.extend(std::iter::repeat_n(b as u32, run));
            run = 0;
            weight = 1;
        }
        if sym == eob {
            break;
        }
        let idx = (sym - 1) as usize;
        if idx >= seq_to_unseq.len() {
            return err("bad MTF index");
        }
        let v = mtf[idx];
        mtf.copy_within(0..idx, 1);
        mtf[0] = v;
        let b = seq_to_unseq[v as usize];
        if tt.len() >= max_block {
            return err("block too large");
        }
        counts[b as usize] += 1;
        tt.push(b as u32);
    }
    let n = tt.len();
    if orig_ptr >= n {
        return err("bad origin pointer");
    }
    // Inverse BWT.
    let mut cf = [0u32; 256];
    let mut sum = 0u32;
    for i in 0..256 {
        cf[i] = sum;
        sum += counts[i];
    }
    for i in 0..n {
        let b = (tt[i] & 0xff) as usize;
        let j = cf[b] as usize;
        tt[j] |= (i as u32) << 8;
        cf[b] += 1;
    }
    // Walk, undoing the initial run-length encoding (4 equal bytes + count).
    let mut pos = (tt[orig_ptr] >> 8) as usize;
    let (mut last, mut same) = (-1i32, 0u32);
    let mut i = 0;
    while i < n {
        let t = tt[pos];
        let b = (t & 0xff) as u8;
        pos = (t >> 8) as usize;
        i += 1;
        if same == 4 {
            out.extend(std::iter::repeat_n(last as u8, b as usize));
            same = 0;
            last = -1;
            continue;
        }
        if b as i32 == last {
            same += 1;
        } else {
            last = b as i32;
            same = 1;
        }
        out.push(b);
    }
    Ok(())
}
