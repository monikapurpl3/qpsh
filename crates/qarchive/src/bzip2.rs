//! bzip2: decoder (CRC-checked, inverse BWT of blocks on all cores) and
//! encoder (RLE1, BWT by SA-IS suffix sorting, MTF/RLE2, multi-table
//! Huffman as bzip2 1.0 builds it; blocks compressed on all cores).

use qcore::deflate::Input;
use qcore::stream::{in_memory, ordered, Error};
use std::io::{BufRead, Write};

type R<T> = Result<T, String>;

fn err<T>(m: &str) -> R<T> {
    Err(m.to_string())
}

const BLOCK_MAGIC: u64 = 0x3141_5926_5359;
const END_MAGIC: u64 = 0x1772_4538_5090;
const MAX_CODE_LEN: usize = 20;
const GROUP_SIZE: usize = 50;

// ------------------------------------------------------------ CRC

const CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = (i as u32) << 24;
        let mut k = 0;
        while k < 8 {
            c = if c & 0x8000_0000 != 0 { (c << 1) ^ 0x04C1_1DB7 } else { c << 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

#[inline(always)]
fn crc_byte(crc: u32, b: u8) -> u32 {
    (crc << 8) ^ CRC_TABLE[((crc >> 24) as u8 ^ b) as usize]
}

/// bzip2's block CRC (MSB-first CRC-32).
pub fn block_crc(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c = crc_byte(c, b);
    }
    !c
}

// ------------------------------------------------------------ bit reader

struct BitReader<'a> {
    src: &'a [u8],
    pos: usize,
    buf: u64,
    cnt: u32,
}

impl<'a> BitReader<'a> {
    fn new(src: &'a [u8]) -> Self {
        BitReader { src, pos: 0, buf: 0, cnt: 0 }
    }
    #[inline(always)]
    fn refill(&mut self) {
        while self.cnt <= 56 {
            let b = if self.pos < self.src.len() { self.src[self.pos] } else { 0 };
            self.buf |= (b as u64) << (56 - self.cnt);
            self.cnt += 8;
            self.pos += 1;
        }
    }
    #[inline(always)]
    fn bits(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        if self.cnt < n {
            self.refill();
        }
        let v = (self.buf >> (64 - n)) as u32;
        self.buf <<= n;
        self.cnt -= n;
        v
    }
    #[inline(always)]
    fn bit(&mut self) -> u32 {
        self.bits(1)
    }
    #[inline(always)]
    fn peek(&mut self, n: u32) -> u32 {
        if self.cnt < n {
            self.refill();
        }
        (self.buf >> (64 - n)) as u32
    }
    #[inline(always)]
    fn consume(&mut self, n: u32) {
        self.buf <<= n;
        self.cnt -= n;
    }
    /// Bits consumed from the start.
    fn bit_pos(&self) -> usize {
        self.pos * 8 - self.cnt as usize
    }
    fn overrun(&self) -> bool {
        self.bit_pos() > self.src.len() * 8
    }
    fn align(&mut self) {
        let r = self.cnt % 8;
        self.consume(r);
    }
}

// ------------------------------------------------------------ decoding

/// Canonical Huffman table: a 10-bit lookup, then limits for longer codes.
struct Table {
    fast: Vec<u16>, // (sym << 5) | len, 0 = not in table
    limit: [i32; MAX_CODE_LEN + 2],
    base: [i32; MAX_CODE_LEN + 2],
    perm: Vec<u16>,
    min_len: u32,
    max_len: u32,
}

const FAST_BITS: u32 = 10;

impl Table {
    fn new(lens: &[u8]) -> R<Table> {
        let min_len = *lens.iter().min().unwrap() as u32;
        let max_len = *lens.iter().max().unwrap() as u32;
        if max_len as usize > MAX_CODE_LEN || min_len == 0 {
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
        let mut count = [0i32; MAX_CODE_LEN + 2];
        for &x in lens {
            count[x as usize] += 1;
        }
        let mut limit = [-1i32; MAX_CODE_LEN + 2];
        let mut base = [0i32; MAX_CODE_LEN + 2];
        let (mut code, mut idx) = (0i32, 0i32);
        let mut fast = vec![0u16; 1 << FAST_BITS];
        let mut codes = vec![0u32; lens.len()];
        for l in 1..=MAX_CODE_LEN {
            base[l] = idx - code;
            // Canonical codes of this length, in symbol order.
            let first = code;
            for (s, &x) in lens.iter().enumerate() {
                if x as usize == l {
                    codes[s] = code as u32;
                    code += 1;
                }
            }
            idx += count[l];
            limit[l] = code - 1;
            if code > (1 << l) {
                return err("bad code lengths");
            }
            let _ = first;
            code <<= 1;
        }
        for (s, &l) in lens.iter().enumerate() {
            let l = l as u32;
            if l <= FAST_BITS {
                let c = codes[s] << (FAST_BITS - l);
                for k in 0..(1u32 << (FAST_BITS - l)) {
                    fast[(c + k) as usize] = ((s as u16) << 5) | l as u16;
                }
            }
        }
        Ok(Table { fast, limit, base, perm, min_len, max_len })
    }

    #[inline(always)]
    fn decode(&self, r: &mut BitReader) -> R<u16> {
        let p = r.peek(MAX_CODE_LEN as u32);
        let f = self.fast[(p >> (MAX_CODE_LEN as u32 - FAST_BITS)) as usize];
        if f != 0 {
            r.consume((f & 31) as u32);
            return Ok(f >> 5);
        }
        let mut l = self.min_len.max(FAST_BITS + 1);
        while l <= self.max_len {
            let code = (p >> (MAX_CODE_LEN as u32 - l)) as i32;
            if code <= self.limit[l as usize] {
                let i = code + self.base[l as usize];
                if i >= 0 && (i as usize) < self.perm.len() {
                    r.consume(l);
                    return Ok(self.perm[i as usize]);
                }
                break;
            }
            l += 1;
        }
        err("bad Huffman code")
    }
}

/// A block after Huffman/MTF decoding, before the inverse BWT.
struct Parsed {
    crc: u32,
    orig_ptr: usize,
    tt: Vec<u32>,
    counts: [u32; 256],
}

fn parse_block(r: &mut BitReader, max_block: usize) -> R<Parsed> {
    let crc = r.bits(32);
    if r.bit() != 0 {
        return err("randomized blocks are not supported");
    }
    let orig_ptr = r.bits(24) as usize;
    let used16 = r.bits(16);
    let mut seq_to_unseq: Vec<u8> = Vec::with_capacity(256);
    for i in 0..16 {
        if used16 & (0x8000 >> i) != 0 {
            let m = r.bits(16);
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
    let n_groups = r.bits(3) as usize;
    if !(2..=6).contains(&n_groups) {
        return err("bad group count");
    }
    let n_sel = r.bits(15) as usize;
    if n_sel == 0 {
        return err("no selectors");
    }
    let mut mtf_groups: Vec<u8> = (0..n_groups as u8).collect();
    let mut selectors = Vec::with_capacity(n_sel);
    for _ in 0..n_sel {
        let mut j = 0usize;
        while r.bit() == 1 {
            j += 1;
            if j >= n_groups {
                return err("bad selector");
            }
        }
        let v = mtf_groups[j];
        mtf_groups.copy_within(0..j, 1);
        mtf_groups[0] = v;
        selectors.push(v);
        if r.overrun() {
            return err("unexpected end of input");
        }
    }
    let mut tables = Vec::with_capacity(n_groups);
    for _ in 0..n_groups {
        let mut lens = vec![0u8; alpha];
        let mut cur = r.bits(5) as i32;
        for l in lens.iter_mut() {
            loop {
                if !(1..=20).contains(&cur) {
                    return err("bad code length");
                }
                if r.bit() == 0 {
                    break;
                }
                if r.bit() == 0 {
                    cur += 1;
                } else {
                    cur -= 1;
                }
            }
            *l = cur as u8;
        }
        tables.push(Table::new(&lens)?);
    }
    let eob = (alpha - 1) as u16;
    let mut mtf: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut tt: Vec<u32> = Vec::with_capacity(max_block);
    let mut counts = [0u32; 256];
    let (mut run, mut weight) = (0usize, 1usize);
    let mut group_left = 0usize;
    let mut sel_i = 0usize;
    let mut table = &tables[0];
    loop {
        if group_left == 0 {
            if sel_i >= selectors.len() {
                return err("ran out of selectors");
            }
            table = &tables[selectors[sel_i] as usize];
            sel_i += 1;
            group_left = GROUP_SIZE;
        }
        group_left -= 1;
        let sym = table.decode(r)?;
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
            tt.resize(tt.len() + run, b as u32);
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
        if r.overrun() {
            return err("unexpected end of input");
        }
    }
    if orig_ptr >= tt.len() {
        return err("bad origin pointer");
    }
    Ok(Parsed { crc, orig_ptr, tt, counts })
}

/// Inverse BWT and RLE1; checks the block CRC.
fn invert(mut p: Parsed) -> R<Vec<u8>> {
    let n = p.tt.len();
    let mut cf = [0u32; 256];
    let mut sum = 0u32;
    for (c, &k) in cf.iter_mut().zip(p.counts.iter()) {
        *c = sum;
        sum += k;
    }
    let tt = &mut p.tt;
    for i in 0..n {
        let b = (tt[i] & 0xff) as usize;
        let j = cf[b] as usize;
        tt[j] |= (i as u32) << 8;
        cf[b] += 1;
    }
    let mut out = Vec::with_capacity(n + n / 4);
    let mut pos = (tt[p.orig_ptr] >> 8) as usize;
    let (mut last, mut same) = (-1i32, 0u32);
    let mut crc = 0xFFFF_FFFFu32;
    for _ in 0..n {
        let t = tt[pos];
        let b = (t & 0xff) as u8;
        pos = (t >> 8) as usize;
        if same == 4 {
            for _ in 0..b {
                crc = crc_byte(crc, last as u8);
            }
            out.resize(out.len() + b as usize, last as u8);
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
        crc = crc_byte(crc, b);
        out.push(b);
    }
    if !crc != p.crc {
        return err("data integrity error (block CRC)");
    }
    Ok(out)
}

/// Decompress all streams in pieces. Returns the sizes before and after,
/// and whether something else followed the last stream; what was decoded
/// before an error has been written.
pub fn decompress_stream(src: &mut dyn BufRead, dst: &mut dyn Write) -> Result<(u64, u64, bool), Error> {
    // More than one block takes, whatever is in it.
    const BLOCK: usize = 5 << 19;
    enum Job {
        Block(Parsed),
        /// The end of a stream and its CRC.
        End(u32),
    }
    let bad = |s: &str| Error::Data(s.into());
    let mut input = Input::new(src);
    // Bits of the next byte that are used already.
    let mut skip = 0u32;
    let mut max_block = None;
    let (mut first, mut garbage) = (true, false);
    let next = || -> Result<Option<Job>, Error> {
        input.need(BLOCK)?;
        let mut r = BitReader::new(&input.buf);
        r.pos = input.pos;
        let max = match max_block {
            Some(m) => m,
            None => {
                let b = &input.buf[input.pos..];
                if b.len() < 4 || !b.starts_with(b"BZh") || !(b'1'..=b'9').contains(&b[3]) {
                    if first {
                        return Err(bad("not a bzip2 stream"));
                    }
                    garbage = b.len() >= 4;
                    while !input.need(1)?.is_empty() {
                        input.pos = input.buf.len();
                    }
                    return Ok(None);
                }
                first = false;
                r.bits(32);
                (b[3] - b'0') as usize * 100_000
            }
        };
        r.bits(skip);
        let magic = ((r.bits(24) as u64) << 24) | r.bits(24) as u64;
        if r.overrun() {
            return Err(bad("unexpected end of input"));
        }
        let job = match magic {
            END_MAGIC => {
                let crc = r.bits(32);
                r.align();
                if r.overrun() {
                    return Err(bad("unexpected end of input"));
                }
                max_block = None;
                Job::End(crc)
            }
            BLOCK_MAGIC => {
                max_block = Some(max);
                match parse_block(&mut r, max) {
                    Ok(b) if !r.overrun() => Job::Block(b),
                    // Running out of input shows up as any kind of garbage.
                    Err(e) if !r.overrun() => return Err(Error::Data(e)),
                    _ => return Err(bad("unexpected end of input")),
                }
            }
            _ => return Err(bad("bad block magic")),
        };
        let at = r.bit_pos();
        input.pos = at / 8;
        skip = (at % 8) as u32;
        Ok(Some(job))
    };
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let (mut combined, mut made) = (0u32, 0u64);
    ordered(
        threads,
        next,
        || (),
        |_, j| match j {
            Job::Block(b) => {
                let crc = b.crc;
                invert(b).map(|d| (Some(d), crc))
            }
            Job::End(crc) => Ok((None, crc)),
        },
        |r| {
            match r? {
                (Some(d), crc) => {
                    combined = combined.rotate_left(1) ^ crc;
                    made += d.len() as u64;
                    dst.write_all(&d).map_err(Error::Write)?;
                }
                (None, crc) if crc != combined => return Err(Error::Data("data integrity error (stream CRC)".into())),
                _ => combined = 0,
            }
            Ok(())
        },
    )?;
    Ok((input.total, made, garbage))
}

/// Decompress all streams; other data after them is ignored.
pub fn decompress(src: &[u8]) -> R<Vec<u8>> {
    let (out, r) = in_memory(src, decompress_stream);
    r.map(|_| out).map_err(|e| format!("bzip2: {e}"))
}

// ------------------------------------------------------------ bit writer

struct BitWriter {
    out: Vec<u8>,
    buf: u64,
    cnt: u32,
}

impl BitWriter {
    fn new() -> Self {
        BitWriter { out: Vec::new(), buf: 0, cnt: 0 }
    }
    #[inline(always)]
    fn put(&mut self, n: u32, v: u32) {
        debug_assert!(n <= 32);
        self.buf |= (v as u64 & ((1u64 << n) - 1)) << (64 - self.cnt - n);
        self.cnt += n;
        while self.cnt >= 8 {
            self.out.push((self.buf >> 56) as u8);
            self.buf <<= 8;
            self.cnt -= 8;
        }
    }
    fn bits(&self) -> usize {
        self.out.len() * 8 + self.cnt as usize
    }
    /// Append `nbits` bits of `src` (MSB-first).
    fn append(&mut self, src: &[u8], nbits: usize) {
        let full = nbits / 8;
        for &b in &src[..full] {
            self.put(8, b as u32);
        }
        let rem = (nbits % 8) as u32;
        if rem > 0 {
            self.put(rem, (src[full] >> (8 - rem)) as u32);
        }
    }
    fn finish(mut self) -> (Vec<u8>, usize) {
        let n = self.bits();
        if self.cnt > 0 {
            self.out.push((self.buf >> 56) as u8);
        }
        (self.out, n)
    }
}

// ------------------------------------------------------------ suffix sorting

/// SA-IS suffix array of `s` (which must end with a unique smallest symbol
/// 0); symbols are below `k`.
fn sais(s: &[u32], k: usize) -> Vec<u32> {
    let n = s.len();
    const E: u32 = u32::MAX;
    if n == 1 {
        return vec![0];
    }
    // S-type: true.
    let mut t = vec![false; n];
    t[n - 1] = true;
    for i in (0..n - 1).rev() {
        t[i] = s[i] < s[i + 1] || (s[i] == s[i + 1] && t[i + 1]);
    }
    let is_lms = |i: usize| i > 0 && t[i] && !t[i - 1];
    let mut bkt = vec![0u32; k];
    for &c in s {
        bkt[c as usize] += 1;
    }
    let ends = |bkt: &[u32]| {
        let mut e = vec![0u32; bkt.len()];
        let mut sum = 0;
        for (i, &b) in bkt.iter().enumerate() {
            sum += b;
            e[i] = sum;
        }
        e
    };
    let starts = |bkt: &[u32]| {
        let mut st = vec![0u32; bkt.len()];
        let mut sum = 0;
        for (i, &b) in bkt.iter().enumerate() {
            st[i] = sum;
            sum += b;
        }
        st
    };
    let induce = |sa: &mut [u32]| {
        let mut st = starts(&bkt);
        for i in 0..n {
            let j = sa[i];
            if j != E && j > 0 && !t[j as usize - 1] {
                let c = s[j as usize - 1] as usize;
                sa[st[c] as usize] = j - 1;
                st[c] += 1;
            }
        }
        let mut en = ends(&bkt);
        for i in (0..n).rev() {
            let j = sa[i];
            if j != E && j > 0 && t[j as usize - 1] {
                let c = s[j as usize - 1] as usize;
                en[c] -= 1;
                sa[en[c] as usize] = j - 1;
            }
        }
    };
    let mut sa = vec![E; n];
    let mut en = ends(&bkt);
    for i in (1..n).rev() {
        if is_lms(i) {
            let c = s[i] as usize;
            en[c] -= 1;
            sa[en[c] as usize] = i as u32;
        }
    }
    induce(&mut sa);
    // Sorted LMS substrings, named.
    let mut n1 = 0;
    for i in 0..n {
        let p = sa[i] as usize;
        if is_lms(p) {
            sa[n1] = p as u32;
            n1 += 1;
        }
    }
    for x in sa[n1..].iter_mut() {
        *x = E;
    }
    let lms_eq = |a: usize, b: usize| -> bool {
        if a == n - 1 || b == n - 1 {
            return a == b;
        }
        let mut i = 0;
        loop {
            let ae = i > 0 && is_lms(a + i);
            let be = i > 0 && is_lms(b + i);
            if ae && be {
                return true;
            }
            if ae != be || s[a + i] != s[b + i] || t[a + i] != t[b + i] {
                return false;
            }
            i += 1;
        }
    };
    let mut name = 0u32;
    let mut prev = usize::MAX;
    for i in 0..n1 {
        let p = sa[i] as usize;
        if prev == usize::MAX || !lms_eq(prev, p) {
            name += 1;
            prev = p;
        }
        sa[n1 + p / 2] = name - 1;
    }
    let mut s1 = Vec::with_capacity(n1);
    for &x in &sa[n1..] {
        if x != E {
            s1.push(x);
        }
    }
    let sa1 = if (name as usize) < n1 {
        sais(&s1, name as usize)
    } else {
        let mut v = vec![0u32; n1];
        for (i, &c) in s1.iter().enumerate() {
            v[c as usize] = i as u32;
        }
        v
    };
    let mut p1 = Vec::with_capacity(n1);
    for i in 1..n {
        if is_lms(i) {
            p1.push(i as u32);
        }
    }
    for x in sa.iter_mut() {
        *x = E;
    }
    let mut en = ends(&bkt);
    for i in (0..n1).rev() {
        let j = p1[sa1[i] as usize] as usize;
        let c = s[j] as usize;
        en[c] -= 1;
        sa[en[c] as usize] = j as u32;
    }
    induce(&mut sa);
    sa
}

/// BWT of the cyclic rotations of `b`: (last column, row of the original).
fn bwt(b: &[u8]) -> (Vec<u8>, usize) {
    let n = b.len();
    // Rotations sort like suffixes of b+b (a 0 sentinel after symbols 1..256).
    let mut s: Vec<u32> = Vec::with_capacity(2 * n + 1);
    s.extend(b.iter().map(|&c| c as u32 + 1));
    s.extend(b.iter().map(|&c| c as u32 + 1));
    s.push(0);
    let sa = sais(&s, 257);
    let mut last = Vec::with_capacity(n);
    let mut orig = 0;
    for &p in &sa {
        let p = p as usize;
        if p < n {
            if p == 0 {
                orig = last.len();
            }
            last.push(b[(p + n - 1) % n]);
        }
    }
    (last, orig)
}

// ------------------------------------------------------------ Huffman

/// Code lengths for `freq` limited to `max_len` (bzip2's approach: halve
/// frequencies until the tree is shallow enough).
fn code_lengths(freq: &[u32], max_len: u32) -> Vec<u8> {
    let n = freq.len();
    let mut w: Vec<u64> = freq.iter().map(|&f| f.max(1) as u64).collect();
    loop {
        // Huffman tree with a binary heap.
        let mut heap: std::collections::BinaryHeap<std::cmp::Reverse<(u64, usize)>> = std::collections::BinaryHeap::new();
        let mut parent = vec![usize::MAX; 2 * n];
        for (i, &x) in w.iter().enumerate() {
            heap.push(std::cmp::Reverse((x, i)));
        }
        let mut next = n;
        while heap.len() > 1 {
            let std::cmp::Reverse((a, ia)) = heap.pop().unwrap();
            let std::cmp::Reverse((b, ib)) = heap.pop().unwrap();
            parent[ia] = next;
            parent[ib] = next;
            heap.push(std::cmp::Reverse((a + b, next)));
            next += 1;
        }
        let mut lens = vec![0u8; n];
        let mut too_long = false;
        for (i, l) in lens.iter_mut().enumerate() {
            let mut d = 0;
            let mut j = i;
            while parent[j] != usize::MAX {
                j = parent[j];
                d += 1;
            }
            let d = d.max(1);
            if d > max_len {
                too_long = true;
            }
            *l = d as u8;
        }
        if !too_long {
            return lens;
        }
        for x in w.iter_mut() {
            *x = 1 + *x / 2;
        }
    }
}

fn assign_codes(lens: &[u8]) -> Vec<u32> {
    let min = *lens.iter().min().unwrap();
    let max = *lens.iter().max().unwrap();
    let mut codes = vec![0u32; lens.len()];
    let mut v = 0u32;
    for l in min..=max {
        for (i, &x) in lens.iter().enumerate() {
            if x == l {
                codes[i] = v;
                v += 1;
            }
        }
        v <<= 1;
    }
    codes
}

// ------------------------------------------------------------ encoding

/// Apply RLE1 from `data[start..]` into `out` until it would pass `max`.
/// Returns the input bytes consumed.
fn rle1(data: &[u8], start: usize, max: usize, out: &mut Vec<u8>, ended: bool) -> usize {
    let mut i = start;
    while i < data.len() {
        let b = data[i];
        let mut r = 1;
        while r < 255 && i + r < data.len() && data[i + r] == b {
            r += 1;
        }
        // With more to come, a run at the end may be longer.
        if !ended && r < 255 && i + r == data.len() {
            break;
        }
        let emit = if r < 4 { r } else { 5 };
        if out.len() + emit > max {
            break;
        }
        if r < 4 {
            out.extend(std::iter::repeat_n(b, r));
        } else {
            out.extend_from_slice(&[b, b, b, b, (r - 4) as u8]);
        }
        i += r;
    }
    i - start
}

/// One compressed block (its bits) for the original bytes `orig`, whose
/// RLE1 form is `block`.
fn compress_block(orig: &[u8], block: &[u8]) -> (Vec<u8>, usize, u32) {
    let crc = block_crc(orig);
    let (last, orig_ptr) = bwt(block);
    // Symbols in use.
    let mut in_use = [false; 256];
    for &b in block {
        in_use[b as usize] = true;
    }
    let mut seq = [0u8; 256];
    let mut n_in_use = 0usize;
    for i in 0..256 {
        if in_use[i] {
            seq[i] = n_in_use as u8;
            n_in_use += 1;
        }
    }
    let alpha = n_in_use + 2;
    let eob = (n_in_use + 1) as u16;
    // MTF + RLE2.
    let mut mtfv: Vec<u16> = Vec::with_capacity(last.len() + 1);
    let mut freq = vec![0u32; alpha];
    let mut yy: Vec<u8> = (0..n_in_use).map(|i| i as u8).collect();
    let mut zpend = 0u32;
    let flush = |zpend: &mut u32, mtfv: &mut Vec<u16>, freq: &mut Vec<u32>| {
        if *zpend > 0 {
            *zpend -= 1;
            loop {
                let s = (*zpend & 1) as u16;
                mtfv.push(s);
                freq[s as usize] += 1;
                if *zpend < 2 {
                    break;
                }
                *zpend = (*zpend - 2) / 2;
            }
            *zpend = 0;
        }
    };
    for &c in &last {
        let ll = seq[c as usize];
        if yy[0] == ll {
            zpend += 1;
            continue;
        }
        flush(&mut zpend, &mut mtfv, &mut freq);
        let j = yy.iter().position(|&x| x == ll).unwrap();
        yy.copy_within(0..j, 1);
        yy[0] = ll;
        let s = (j + 1) as u16;
        mtfv.push(s);
        freq[s as usize] += 1;
    }
    flush(&mut zpend, &mut mtfv, &mut freq);
    mtfv.push(eob);
    freq[eob as usize] += 1;
    let n_mtf = mtfv.len();
    // Initial tables: split the alphabet into ranges of similar frequency.
    let n_groups = match n_mtf {
        0..200 => 2,
        200..600 => 3,
        600..1200 => 4,
        1200..2400 => 5,
        _ => 6,
    };
    let mut len = vec![vec![15u8; alpha]; n_groups];
    {
        let mut n_part = n_groups;
        let mut rem = n_mtf as u32;
        let mut gs = 0usize;
        while n_part > 0 {
            let t_freq = rem / n_part as u32;
            let mut ge = gs as isize - 1;
            let mut a_freq = 0u32;
            while a_freq < t_freq && ge < alpha as isize - 1 {
                ge += 1;
                a_freq += freq[ge as usize];
            }
            if ge > gs as isize && n_part != n_groups && n_part != 1 && (n_groups - n_part) % 2 == 1 {
                a_freq -= freq[ge as usize];
                ge -= 1;
            }
            for v in 0..alpha {
                len[n_part - 1][v] = if v >= gs && (v as isize) <= ge { 0 } else { 15 };
            }
            n_part -= 1;
            gs = (ge + 1) as usize;
            rem -= a_freq;
        }
    }
    // Refine: assign groups of 50 to the cheapest table, rebuild tables.
    let mut selectors: Vec<u8> = Vec::new();
    for _ in 0..4 {
        selectors.clear();
        let mut rfreq = vec![vec![0u32; alpha]; n_groups];
        let mut gs = 0;
        while gs < n_mtf {
            let ge = (gs + GROUP_SIZE).min(n_mtf);
            let mut best = 0;
            let mut best_cost = u32::MAX;
            for t in 0..n_groups {
                let c: u32 = mtfv[gs..ge].iter().map(|&s| len[t][s as usize] as u32).sum();
                if c < best_cost {
                    best_cost = c;
                    best = t;
                }
            }
            selectors.push(best as u8);
            for &s in &mtfv[gs..ge] {
                rfreq[best][s as usize] += 1;
            }
            gs = ge;
        }
        for t in 0..n_groups {
            len[t] = code_lengths(&rfreq[t], 17);
        }
    }
    let codes: Vec<Vec<u32>> = len.iter().map(|l| assign_codes(l)).collect();
    // Write the block.
    let mut w = BitWriter::new();
    w.put(24, (BLOCK_MAGIC >> 24) as u32);
    w.put(24, (BLOCK_MAGIC & 0xFF_FFFF) as u32);
    w.put(32, crc);
    w.put(1, 0);
    w.put(24, orig_ptr as u32);
    let mut used16 = 0u32;
    for i in 0..16 {
        if in_use[i * 16..i * 16 + 16].iter().any(|&x| x) {
            used16 |= 0x8000 >> i;
        }
    }
    w.put(16, used16);
    for i in 0..16 {
        if used16 & (0x8000 >> i) != 0 {
            let mut m = 0u32;
            for j in 0..16 {
                if in_use[i * 16 + j] {
                    m |= 0x8000 >> j;
                }
            }
            w.put(16, m);
        }
    }
    w.put(3, n_groups as u32);
    w.put(15, selectors.len() as u32);
    let mut mtf_g: Vec<u8> = (0..n_groups as u8).collect();
    for &s in &selectors {
        let j = mtf_g.iter().position(|&x| x == s).unwrap();
        mtf_g.copy_within(0..j, 1);
        mtf_g[0] = s;
        for _ in 0..j {
            w.put(1, 1);
        }
        w.put(1, 0);
    }
    for l in &len {
        let mut cur = l[0] as i32;
        w.put(5, cur as u32);
        for &x in l.iter() {
            let x = x as i32;
            while cur < x {
                w.put(2, 2);
                cur += 1;
            }
            while cur > x {
                w.put(2, 3);
                cur -= 1;
            }
            w.put(1, 0);
        }
    }
    for (g, chunk) in mtfv.chunks(GROUP_SIZE).enumerate() {
        let t = selectors[g] as usize;
        for &s in chunk {
            w.put(len[t][s as usize] as u32, codes[t][s as usize]);
        }
    }
    let (bytes, nbits) = w.finish();
    (bytes, nbits, crc)
}

/// Compress in pieces (level 1-9 = block size in 100k). Returns the sizes
/// before and after.
pub fn compress_stream(src: &mut dyn BufRead, dst: &mut dyn Write, level: u32, threads: usize) -> Result<(u64, u64), Error> {
    let level = level.clamp(1, 9);
    let max = level as usize * 100_000 - 19;
    let mut w = BitWriter::new();
    for b in [b'B', b'Z', b'h', b'0' + level as u8] {
        w.put(8, b as u32);
    }
    let mut input = Input::new(src);
    let next = || -> Result<Option<(Vec<u8>, Vec<u8>)>, Error> {
        let mut block = Vec::with_capacity(max);
        let (mut used, mut want) = (0, max + 255);
        loop {
            let data = input.need(want)?;
            let ended = data.len() < want;
            used += rle1(data, used, max, &mut block, ended);
            // Full, or at the end; else the last run may go on.
            if ended || data.len() - used >= 255 {
                break;
            }
            want = data.len() + max;
        }
        if used == 0 {
            return Ok(None);
        }
        let orig = input.buf[input.pos..input.pos + used].to_vec();
        input.pos += used;
        Ok(Some((orig, block)))
    };
    let (mut combined, mut all, mut made) = (0u32, 0u64, 0u64);
    ordered(
        threads,
        next,
        || (),
        |_, (orig, block)| (compress_block(&orig, &block), orig.len()),
        |((bytes, nbits, crc), n)| {
            w.append(&bytes, nbits);
            combined = combined.rotate_left(1) ^ crc;
            all += n as u64;
            made += w.out.len() as u64;
            dst.write_all(&w.out).map_err(Error::Write)?;
            w.out.clear();
            Ok(())
        },
    )?;
    w.put(24, (END_MAGIC >> 24) as u32);
    w.put(24, (END_MAGIC & 0xFF_FFFF) as u32);
    w.put(32, combined);
    let tail = w.finish().0;
    dst.write_all(&tail).map_err(Error::Write)?;
    Ok((all, made + tail.len() as u64))
}

/// Compress `data` (level 1-9 = block size in 100k) using all cores.
pub fn compress(data: &[u8], level: u32) -> R<Vec<u8>> {
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let (out, r) = in_memory(data, |r, w| compress_stream(r, w, level, threads));
    r.map(|_| out)
}
