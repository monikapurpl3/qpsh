//! Zstandard compression (RFC 8878): frames with content size and XXH64
//! checksum, 128 KiB blocks (compressed, raw or RLE), Huffman-coded
//! literals, sequences FSE-coded with the predefined distributions, and
//! repeat offsets; hash-chain lazy matching whose depth grows with the
//! level.

use crate::zstd::{LL_BASE, LL_BITS, LL_DEFAULT, ML_BASE, ML_BITS, ML_DEFAULT, OF_DEFAULT};

const MAGIC: u32 = 0xFD2F_B528;
const BLOCK_MAX: usize = 128 << 10;
const MIN_MATCH: usize = 3;

// ------------------------------------------------------------ XXH64

const P1: u64 = 0x9E37_79B1_85EB_CA87;
const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const P3: u64 = 0x1656_67B1_9E37_79F9;
const P4: u64 = 0x85EB_CA77_C2B2_AE63;
const P5: u64 = 0x27D4_EB2F_1656_67C5;

fn xxh_round(acc: u64, v: u64) -> u64 {
    acc.wrapping_add(v.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1)
}

fn xxh_merge(acc: u64, v: u64) -> u64 {
    (acc ^ xxh_round(0, v)).wrapping_mul(P1).wrapping_add(P4)
}

/// XXH64 with seed 0 (zstd's content checksum uses the low 32 bits).
pub fn xxh64(d: &[u8]) -> u64 {
    let rd = |i: usize| u64::from_le_bytes(d[i..i + 8].try_into().unwrap());
    let mut i = 0;
    let mut h = if d.len() >= 32 {
        let (mut v1, mut v2, mut v3, mut v4) = (P1.wrapping_add(P2), P2, 0u64, 0u64.wrapping_sub(P1));
        while i + 32 <= d.len() {
            v1 = xxh_round(v1, rd(i));
            v2 = xxh_round(v2, rd(i + 8));
            v3 = xxh_round(v3, rd(i + 16));
            v4 = xxh_round(v4, rd(i + 24));
            i += 32;
        }
        let mut h = v1.rotate_left(1).wrapping_add(v2.rotate_left(7)).wrapping_add(v3.rotate_left(12)).wrapping_add(v4.rotate_left(18));
        h = xxh_merge(h, v1);
        h = xxh_merge(h, v2);
        h = xxh_merge(h, v3);
        xxh_merge(h, v4)
    } else {
        P5
    };
    h = h.wrapping_add(d.len() as u64);
    while i + 8 <= d.len() {
        h ^= xxh_round(0, rd(i));
        h = h.rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
        i += 8;
    }
    if i + 4 <= d.len() {
        h ^= (u32::from_le_bytes(d[i..i + 4].try_into().unwrap()) as u64).wrapping_mul(P1);
        h = h.rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
        i += 4;
    }
    while i < d.len() {
        h ^= (d[i] as u64).wrapping_mul(P5);
        h = h.rotate_left(11).wrapping_mul(P1);
        i += 1;
    }
    h ^= h >> 33;
    h = h.wrapping_mul(P2);
    h ^= h >> 29;
    h = h.wrapping_mul(P3);
    h ^ (h >> 32)
}

// ------------------------------------------------------------ bit writer

/// Backward bitstream writer: bits accumulate upward; the decoder reads
/// from the end (after the final 1 marker bit).
struct BitOut {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitOut {
    fn new() -> Self {
        BitOut { out: Vec::new(), acc: 0, n: 0 }
    }
    #[inline(always)]
    fn add(&mut self, v: u64, nb: u32) {
        if nb == 0 {
            return;
        }
        self.acc |= (v & ((1u64 << nb) - 1)) << self.n;
        self.n += nb;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }
    fn close(mut self) -> Vec<u8> {
        self.add(1, 1);
        if self.n > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

// ------------------------------------------------------------ FSE encoding

struct CTable {
    log: u32,
    state: Vec<u16>,
    delta_nb: Vec<u32>,
    delta_find: Vec<i32>,
}

impl CTable {
    /// zstd's FSE_buildCTable for normalized counts (-1 = low probability).
    fn build(norm: &[i16], log: u32) -> CTable {
        let size = 1usize << log;
        let mask = size - 1;
        let step = (size >> 1) + (size >> 3) + 3;
        let n = norm.len();
        let mut cumul = vec![0u32; n + 1];
        let mut table_sym = vec![0u8; size];
        let mut high = size - 1;
        for s in 0..n {
            if norm[s] == -1 {
                cumul[s + 1] = cumul[s] + 1;
                table_sym[high] = s as u8;
                high = high.wrapping_sub(1);
            } else {
                cumul[s + 1] = cumul[s] + norm[s].max(0) as u32;
            }
        }
        let mut pos = 0usize;
        for s in 0..n {
            for _ in 0..norm[s].max(0) {
                table_sym[pos] = s as u8;
                pos = (pos + step) & mask;
                while pos > high {
                    pos = (pos + step) & mask;
                }
            }
        }
        let mut state = vec![0u16; size];
        let mut c = cumul.clone();
        for u in 0..size {
            let s = table_sym[u] as usize;
            state[c[s] as usize] = (size + u) as u16;
            c[s] += 1;
        }
        let mut delta_nb = vec![0u32; n];
        let mut delta_find = vec![0i32; n];
        let mut total = 0i32;
        for s in 0..n {
            match norm[s] {
                0 => delta_nb[s] = ((log + 1) << 16) - (1 << log),
                -1 | 1 => {
                    delta_nb[s] = (log << 16) - (1 << log);
                    delta_find[s] = total - 1;
                    total += 1;
                }
                k => {
                    let k = k as u32;
                    let max_bits_out = log - (31 - (k - 1).leading_zeros());
                    let min_state_plus = k << max_bits_out;
                    delta_nb[s] = (max_bits_out << 16).wrapping_sub(min_state_plus);
                    delta_find[s] = total - k as i32;
                    total += k as i32;
                }
            }
        }
        CTable { log, state, delta_nb, delta_find }
    }

    fn init(&self, sym: usize) -> u32 {
        let nb = (self.delta_nb[sym] + (1 << 15)) >> 16;
        let v = (nb << 16).wrapping_sub(self.delta_nb[sym]);
        self.state[((v >> nb) as i32 + self.delta_find[sym]) as usize] as u32
    }

    #[inline(always)]
    fn encode(&self, w: &mut BitOut, st: &mut u32, sym: usize) {
        let nb = (*st + self.delta_nb[sym]) >> 16;
        w.add(*st as u64, nb);
        *st = self.state[((*st >> nb) as i32 + self.delta_find[sym]) as usize] as u32;
    }

    fn flush(&self, w: &mut BitOut, st: u32) {
        w.add(st as u64, self.log);
    }
}

/// Normalized counts summing to `1 << log`; every present symbol gets at
/// least 1.
fn normalize(count: &[u32], log: u32) -> Vec<i16> {
    let total: u64 = count.iter().map(|&c| c as u64).sum();
    let size = 1i64 << log;
    let mut norm = vec![0i16; count.len()];
    let mut sum = 0i64;
    let mut largest = 0usize;
    for (s, &c) in count.iter().enumerate() {
        if c == 0 {
            continue;
        }
        let v = ((c as u64 * size as u64 + total / 2) / total).max(1) as i64;
        norm[s] = v as i16;
        sum += v;
        if v > norm[largest] as i64 {
            largest = s;
        }
    }
    let diff = size - sum;
    if norm[largest] as i64 + diff >= 1 {
        norm[largest] += diff as i16;
    } else {
        let mut d = -diff;
        while d > 0 {
            for x in norm.iter_mut() {
                if *x > 1 && d > 0 {
                    *x -= 1;
                    d -= 1;
                }
            }
        }
    }
    norm
}

/// The table description (RFC 8878 4.1.1), as zstd's FSE_writeNCount.
fn write_ncount(norm: &[i16], log: u32) -> Vec<u8> {
    struct W {
        out: Vec<u8>,
        acc: u64,
        n: u32,
    }
    impl W {
        fn put(&mut self, v: u64, nb: u32) {
            self.acc |= v << self.n;
            self.n += nb;
            while self.n >= 8 {
                self.out.push(self.acc as u8);
                self.acc >>= 8;
                self.n -= 8;
            }
        }
    }
    let mut w = W { out: Vec::new(), acc: 0, n: 0 };
    w.put((log - 5) as u64, 4);
    let size = 1i32 << log;
    let mut remaining = size + 1;
    let mut threshold = size;
    let mut nb_bits = log + 1;
    let mut symbol = 0usize;
    let mut prev0 = false;
    let alpha = norm.iter().rposition(|&x| x != 0).map(|i| i + 1).unwrap_or(0);
    while symbol < alpha && remaining > 1 {
        if prev0 {
            let mut start = symbol;
            while symbol < alpha && norm[symbol] == 0 {
                symbol += 1;
            }
            while symbol >= start + 24 {
                start += 24;
                w.put(0xFFFF, 16);
            }
            while symbol >= start + 3 {
                start += 3;
                w.put(3, 2);
            }
            w.put((symbol - start) as u64, 2);
        }
        let c = norm[symbol] as i32;
        symbol += 1;
        let max = (2 * threshold - 1) - remaining;
        remaining -= c.abs();
        let mut v = c + 1;
        if v >= threshold {
            v += max;
        }
        w.put(v as u64, if v < max { nb_bits - 1 } else { nb_bits });
        prev0 = v == 1;
        while remaining < threshold {
            nb_bits -= 1;
            threshold >>= 1;
        }
    }
    if w.n > 0 {
        w.out.push(w.acc as u8);
    }
    w.out
}

/// Estimated bits to code `count` with `norm` at `log`.
fn fse_cost(count: &[u32], norm: &[i16], log: u32) -> f64 {
    let mut bits = 0.0;
    for (s, &c) in count.iter().enumerate() {
        if c == 0 {
            continue;
        }
        let n = norm.get(s).copied().unwrap_or(0);
        if n == 0 {
            return f64::INFINITY;
        }
        let p = if n < 0 { 1.0 } else { n as f64 };
        bits += c as f64 * (log as f64 - p.log2());
    }
    bits
}

/// The table for one of LL/ML/OF: predefined or fitted to this block.
/// Returns (mode, description, table).
fn choose_table(count: &[u32], default: &[i16], default_log: u32, max_log: u32, n: usize) -> (u8, Vec<u8>, CTable) {
    let pre = fse_cost(count, default, default_log);
    let present = count.iter().filter(|&&c| c > 0).count().max(2);
    let mut log = (usize::BITS - n.leading_zeros()).clamp(5, max_log);
    while (1usize << log) < present * 2 && log < max_log {
        log += 1;
    }
    let maxs = count.iter().rposition(|&c| c > 0).unwrap_or(0);
    let norm = normalize(&count[..=maxs], log);
    let desc = write_ncount(&norm, log);
    let custom = fse_cost(count, &norm, log) + desc.len() as f64 * 8.0;
    if custom + 16.0 < pre {
        (2, desc, CTable::build(&norm, log))
    } else {
        (0, Vec::new(), CTable::build(default, default_log))
    }
}

fn code_of(base: &[u32], v: u32) -> usize {
    base.partition_point(|&b| b <= v) - 1
}

// ------------------------------------------------------------ Huffman

fn huff_lengths(freq: &[u32], max_len: u32) -> Vec<u8> {
    let n = freq.len();
    let used: Vec<usize> = (0..n).filter(|&i| freq[i] > 0).collect();
    let mut w: Vec<u64> = used.iter().map(|&i| freq[i] as u64).collect();
    let m = used.len();
    let mut lens = vec![0u8; n];
    loop {
        let mut heap: std::collections::BinaryHeap<std::cmp::Reverse<(u64, usize)>> = w.iter().enumerate().map(|(i, &x)| std::cmp::Reverse((x, i))).collect();
        let mut parent = vec![usize::MAX; 2 * m];
        let mut next = m;
        while heap.len() > 1 {
            let std::cmp::Reverse((a, ia)) = heap.pop().unwrap();
            let std::cmp::Reverse((b, ib)) = heap.pop().unwrap();
            parent[ia] = next;
            parent[ib] = next;
            heap.push(std::cmp::Reverse((a + b, next)));
            next += 1;
        }
        let mut ok = true;
        for (k, &sym) in used.iter().enumerate() {
            let mut d = 0;
            let mut j = k;
            while parent[j] != usize::MAX {
                j = parent[j];
                d += 1;
            }
            if d > max_len {
                ok = false;
            }
            lens[sym] = d.max(1) as u8;
        }
        if ok {
            return lens;
        }
        for x in w.iter_mut() {
            *x = 1 + *x / 2;
        }
    }
}

/// Huffman-compress literals: (tree description + streams, 4 streams?).
/// None when not worth it or not representable (direct weights only).
fn huff_literals(lit: &[u8]) -> Option<(Vec<u8>, bool)> {
    if lit.len() < 32 {
        return None;
    }
    let mut freq = [0u32; 256];
    for &b in lit {
        freq[b as usize] += 1;
    }
    let max_sym = (0..256).rev().find(|&i| freq[i] > 0)?;
    if freq.iter().filter(|&&f| f > 0).count() < 2 {
        return None;
    }
    let lens = huff_lengths(&freq[..=max_sym], 11);
    let max_bits = *lens.iter().max().unwrap() as u32;
    // Weights (the last symbol's is implied): FSE-compressed, or direct
    // 4-bit when that is smaller and possible.
    let w: Vec<u8> = lens[..max_sym].iter().map(|&l| if l == 0 { 0 } else { (max_bits + 1 - l as u32) as u8 }).collect();
    let fse = fse_weights(&w);
    let direct = (max_sym <= 128).then(|| {
        let mut d = vec![(127 + max_sym) as u8];
        for pair in w.chunks(2) {
            d.push((pair[0] << 4) | pair.get(1).copied().unwrap_or(0));
        }
        d
    });
    let desc = match (fse, direct) {
        (Some(f), Some(d)) => {
            if f.len() < d.len() {
                f
            } else {
                d
            }
        }
        (Some(f), None) => f,
        (None, Some(d)) => d,
        (None, None) => return None,
    };
    // Codes as the decoder lays out its table: longest codes first, then
    // by symbol.
    let mut count = [0u32; 13];
    for &l in &lens {
        count[l as usize] += 1;
    }
    let mut cursor = [0u32; 13];
    let mut idx = 0u32;
    for nb in (1..=max_bits as usize).rev() {
        cursor[nb] = idx;
        idx += count[nb] << (max_bits as usize - nb);
    }
    let mut codes = vec![0u32; max_sym + 1];
    for s in 0..=max_sym {
        let nb = lens[s] as usize;
        if nb > 0 {
            codes[s] = cursor[nb] >> (max_bits as usize - nb);
            cursor[nb] += 1 << (max_bits as usize - nb);
        }
    }
    let stream = |seg: &[u8]| -> Vec<u8> {
        let mut w = BitOut::new();
        for &b in seg.iter().rev() {
            w.add(codes[b as usize] as u64, lens[b as usize] as u32);
        }
        w.close()
    };
    let four = lit.len() > 1023;
    let mut out = desc;
    if four {
        let seg = lit.len().div_ceil(4);
        let parts: Vec<Vec<u8>> = (0..4).map(|k| stream(&lit[(k * seg).min(lit.len())..((k + 1) * seg).min(lit.len())])).collect();
        for p in &parts[..3] {
            if p.len() > 0xFFFF {
                return None;
            }
            out.extend_from_slice(&(p.len() as u16).to_le_bytes());
        }
        for p in &parts {
            out.extend_from_slice(p);
        }
    } else {
        out.extend_from_slice(&stream(lit));
    }
    Some((out, four))
}

/// Huffman weights compressed with FSE (two interleaved states, as zstd's
/// HUF_compressWeights): header byte (size < 128), table, bitstream.
fn fse_weights(w: &[u8]) -> Option<Vec<u8>> {
    if w.len() < 2 {
        return None;
    }
    let mut count = [0u32; 13];
    for &x in w {
        count[x as usize] += 1;
    }
    let maxs = (0..13).rev().find(|&i| count[i] > 0)?;
    let log = 6u32.min((usize::BITS - w.len().leading_zeros()).max(5));
    let norm = normalize(&count[..=maxs], log);
    let t = CTable::build(&norm, log);
    let mut body = write_ncount(&norm, log);
    let n = w.len();
    let mut bw = BitOut::new();
    // Even positions go to state 1, odd to state 2; the last two start them.
    let (last_even, last_odd) = if n % 2 == 1 { (n - 1, n - 2) } else { (n - 2, n - 1) };
    let mut s1 = t.init(w[last_even] as usize);
    let mut s2 = t.init(w[last_odd] as usize);
    for i in (0..last_even.min(last_odd)).rev() {
        if i % 2 == 0 {
            t.encode(&mut bw, &mut s1, w[i] as usize);
        } else {
            t.encode(&mut bw, &mut s2, w[i] as usize);
        }
    }
    t.flush(&mut bw, s2);
    t.flush(&mut bw, s1);
    body.extend_from_slice(&bw.close());
    if body.len() >= 128 {
        return None;
    }
    let mut out = vec![body.len() as u8];
    out.extend_from_slice(&body);
    Some(out)
}

fn literals_section(lit: &[u8], out: &mut Vec<u8>) {
    let raw_header = |out: &mut Vec<u8>, ty: u32, n: usize| {
        if n <= 31 {
            out.push((ty | (n as u32) << 3) as u8);
        } else if n <= 4095 {
            let v = ty | (1 << 2) | (n as u32) << 4;
            out.extend_from_slice(&v.to_le_bytes()[..2]);
        } else {
            let v = ty | (3 << 2) | (n as u32) << 4;
            out.extend_from_slice(&v.to_le_bytes()[..3]);
        }
    };
    if !lit.is_empty() && lit.iter().all(|&b| b == lit[0]) && lit.len() > 2 {
        raw_header(out, 1, lit.len());
        out.push(lit[0]);
        return;
    }
    if let Some((comp, four)) = huff_literals(lit) {
        let (regen, c) = (lit.len() as u64, comp.len() as u64);
        let header_len = if !four || (regen < 1024 && c < 1024) { 3 } else if regen < 16384 && c < 16384 { 4 } else { 5 };
        if (comp.len() + header_len) < lit.len() && c < (1 << 18) {
            let sf: u64 = if !four { 0 } else { (header_len - 2) as u64 };
            let sf = if four && header_len == 3 { 1 } else { sf };
            let v: u64 = match header_len {
                3 => 2 | sf << 2 | regen << 4 | c << 14,
                4 => 2 | sf << 2 | regen << 4 | c << 18,
                _ => 2 | sf << 2 | regen << 4 | c << 22,
            };
            out.extend_from_slice(&v.to_le_bytes()[..header_len]);
            out.extend_from_slice(&comp);
            return;
        }
    }
    raw_header(out, 0, lit.len());
    out.extend_from_slice(lit);
}

// ------------------------------------------------------------ matching

struct Seq {
    lit: u32,
    ml: u32,
    off_base: u32,
}

struct Matcher {
    head: Vec<u32>,
    prev: Vec<u32>,
    mask: usize,
    bits: u32,
    depth: u32,
    window: usize,
    lazy: bool,
}

const EMPTY: u32 = u32::MAX;

impl Matcher {
    fn new(len: usize, window: usize, depth: u32, lazy: bool) -> Matcher {
        let w = window.min(len.max(1)).next_power_of_two();
        let bits = (w.max(1 << 14).trailing_zeros()).clamp(14, 20);
        Matcher { head: vec![EMPTY; 1 << bits], prev: vec![EMPTY; w], mask: w - 1, bits, depth, window, lazy }
    }
    #[inline(always)]
    fn hash(&self, d: &[u8], p: usize) -> usize {
        let v = u32::from_le_bytes([d[p], d[p + 1], d[p + 2], d[p + 3]]);
        (v.wrapping_mul(0x9E37_79B1) >> (32 - self.bits)) as usize
    }
    #[inline(always)]
    fn insert(&mut self, d: &[u8], p: usize) {
        if p + 4 <= d.len() {
            let h = self.hash(d, p);
            self.prev[p & self.mask] = self.head[h];
            self.head[h] = p as u32;
        }
    }
    /// Longest match at `p` not reaching past `end`; inserts `p`.
    fn find(&mut self, d: &[u8], p: usize, end: usize) -> (usize, usize) {
        if p + 4 > end {
            return (0, 0);
        }
        let h = self.hash(d, p);
        let mut cand = self.head[h];
        self.prev[p & self.mask] = cand;
        self.head[h] = p as u32;
        let limit = p.saturating_sub(self.window);
        let max = end - p;
        let (mut best, mut dist) = (0usize, 0usize);
        let mut depth = self.depth;
        while cand != EMPTY && depth > 0 {
            let c = cand as usize;
            if c < limit || c >= p {
                break;
            }
            if best < max && d[c + best] == d[p + best] {
                let mut l = 0;
                while l + 8 <= max {
                    let x = u64::from_le_bytes(d[c + l..c + l + 8].try_into().unwrap());
                    let y = u64::from_le_bytes(d[p + l..p + l + 8].try_into().unwrap());
                    if x != y {
                        l += ((x ^ y).trailing_zeros() / 8) as usize;
                        break;
                    }
                    l += 8;
                }
                if l + 8 > max {
                    while l < max && d[c + l] == d[p + l] {
                        l += 1;
                    }
                }
                if l > best {
                    best = l;
                    dist = p - c;
                    if l >= 256 {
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
        if best < MIN_MATCH { (0, 0) } else { (best, dist) }
    }
}

// ------------------------------------------------------------ blocks

struct Settings {
    window_log: u32,
    depth: u32,
    lazy: bool,
}

fn settings(level: i32) -> Settings {
    let (window_log, depth, lazy) = match level.clamp(1, 22) {
        1 => (19u32, 1u32, false),
        2 => (20, 1, false),
        3 => (21, 4, true),
        4 => (21, 6, true),
        5..=6 => (21, 8, true),
        7..=9 => (22, 16, true),
        10..=14 => (22, 48, true),
        15..=17 => (23, 96, true),
        _ => (23, 192, true),
    };
    Settings { window_log, depth, lazy }
}

/// Blocks of one job: (block type, body, block size field).
fn encode_job(data: &[u8], range: std::ops::Range<usize>, st: &Settings, first: bool) -> Vec<(u32, Vec<u8>, usize)> {
    let window = 1usize << st.window_log;
    let pre = range.start.saturating_sub(window);
    let mut m = Matcher::new(range.end - pre, window, st.depth, st.lazy);
    // The window before the job, so its matches can reach back.
    for q in pre..range.start {
        m.insert(data, q);
    }
    // A later job does not know the repeat offsets the decoder will have:
    // it uses none until it has sent a new offset.
    let mut reps: [u32; 3] = if first { [1, 4, 8] } else { [u32::MAX; 3] };
    let mut blocks = Vec::new();
    let mut start = range.start;
    while start < range.end {
        let end = (start + BLOCK_MAX).min(range.end);
        let raw_len = end - start;
        match encode_block(data, start, end, &mut m, &mut reps) {
            Some(b) if b.len() < raw_len => blocks.push((2, b, 0)),
            _ => {
                if data[start..end].iter().all(|&x| x == data[start]) {
                    blocks.push((1, vec![data[start]], raw_len));
                } else {
                    blocks.push((0, data[start..end].to_vec(), raw_len));
                }
            }
        }
        start = end;
    }
    blocks
}

/// Compress `data` at `level` (1-19; 20-22 act as 19), on all cores for
/// large inputs (one frame).
pub fn compress(data: &[u8], level: i32) -> Vec<u8> {
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    compress_threads(data, level, threads)
}

pub fn compress_threads(data: &[u8], level: i32, threads: usize) -> Vec<u8> {
    let st = settings(level);
    let mut out = Vec::with_capacity(data.len() / 2 + 32);
    out.extend_from_slice(&MAGIC.to_le_bytes());
    // Frame header: content size and checksum; a window descriptor
    // unless the whole input fits the window (single segment, as zstd).
    let n = data.len() as u64;
    let single = n <= 1u64 << st.window_log;
    let fcs_flag: u8 = if single && n < 256 { 0 } else if n < 65536 + 256 { 1 } else if n <= u32::MAX as u64 { 2 } else { 3 };
    out.push(fcs_flag << 6 | (single as u8) << 5 | 1 << 2);
    if !single {
        out.push(((st.window_log - 10) << 3) as u8);
    }
    match fcs_flag {
        0 => out.push(n as u8),
        1 => out.extend_from_slice(&((n - 256) as u16).to_le_bytes()),
        2 => out.extend_from_slice(&(n as u32).to_le_bytes()),
        _ => out.extend_from_slice(&n.to_le_bytes()),
    }
    if data.is_empty() {
        // One empty raw block marked last.
        out.extend_from_slice(&[1, 0, 0]);
        out.extend_from_slice(&(xxh64(data) as u32).to_le_bytes());
        return out;
    }
    let job = (4usize << st.window_log).max(1 << 20);
    let ranges: Vec<std::ops::Range<usize>> = if threads > 1 && data.len() > job { (0..data.len()).step_by(job).map(|s| s..(s + job).min(data.len())).collect() } else { vec![0..data.len()] };
    let n = ranges.len();
    let results: Vec<Vec<(u32, Vec<u8>, usize)>> = if n > 1 {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let slots: Vec<std::sync::Mutex<Option<Vec<(u32, Vec<u8>, usize)>>>> = (0..n).map(|_| std::sync::Mutex::new(None)).collect();
        std::thread::scope(|sc| {
            for _ in 0..threads.min(n) {
                sc.spawn(|| loop {
                    let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if k >= n || qcore::interrupted() {
                        break;
                    }
                    let r = encode_job(data, ranges[k].clone(), &st, k == 0);
                    *slots[k].lock().unwrap() = Some(r);
                });
            }
        });
        slots.into_iter().map(|s| s.into_inner().unwrap().unwrap_or_default()).collect()
    } else {
        vec![encode_job(data, ranges[0].clone(), &st, true)]
    };
    let total: usize = results.iter().map(|r| r.len()).sum();
    let mut k = 0;
    for blocks in results {
        for (ty, body, size) in blocks {
            k += 1;
            let last = k == total;
            let size = if ty == 2 { body.len() } else { size };
            let h = (last as u32) | (ty << 1) | ((size as u32) << 3);
            out.extend_from_slice(&h.to_le_bytes()[..3]);
            out.extend_from_slice(&body);
        }
    }
    out.extend_from_slice(&(xxh64(data) as u32).to_le_bytes());
    out
}

#[allow(clippy::too_many_arguments)]
fn encode_block(d: &[u8], start: usize, end: usize, m: &mut Matcher, reps: &mut [u32; 3]) -> Option<Vec<u8>> {
    let saved = *reps;
    let mut seqs: Vec<Seq> = Vec::new();
    let mut lits: Vec<u8> = Vec::new();
    let mut anchor = start;
    let mut p = start;
    // A match already found (and `p` inserted) by the lazy look-ahead.
    let mut ahead: Option<(usize, usize)> = None;
    while p + 4 <= end {
        let (mut len, mut dist) = match ahead.take() {
            Some(x) => x,
            None => m.find(d, p, end),
        };
        // Repeat offset 1 (encoded as 1 only after literals).
        let r0 = reps[0] as usize;
        if p > anchor && reps[0] != u32::MAX && r0 <= p {
            let c = p - r0;
            let mut rl = 0;
            while p + rl < end && d[c + rl] == d[p + rl] {
                rl += 1;
            }
            if rl >= MIN_MATCH && rl + 1 >= len {
                len = rl;
                dist = r0;
            }
        }
        if len < MIN_MATCH {
            p += 1;
            continue;
        }
        let mut next_inserted = false;
        if m.lazy && p + 5 <= end {
            let nx = m.find(d, p + 1, end);
            next_inserted = true;
            if nx.0 > len + 1 || (nx.0 > len && nx.1 < dist) {
                // A better match one byte later: this byte is a literal.
                ahead = Some(nx);
                p += 1;
                continue;
            }
        }
        let lit_len = p - anchor;
        lits.extend_from_slice(&d[anchor..p]);
        let off_base = if lit_len > 0 && reps[0] != u32::MAX && dist == reps[0] as usize {
            1
        } else {
            reps[2] = reps[1];
            reps[1] = reps[0];
            reps[0] = dist as u32;
            dist as u32 + 3
        };
        seqs.push(Seq { lit: lit_len as u32, ml: len as u32, off_base });
        for q in (if next_inserted { p + 2 } else { p + 1 })..p + len {
            m.insert(d, q);
        }
        p += len;
        anchor = p;
    }
    // The tail goes into the chains for later blocks.
    for q in (if ahead.is_some() { p + 1 } else { p })..end {
        m.insert(d, q);
    }
    lits.extend_from_slice(&d[anchor..end]);
    let mut out = Vec::new();
    literals_section(&lits, &mut out);
    let n = seqs.len();
    if n < 128 {
        out.push(n as u8);
    } else if n < 0x7F00 {
        out.push(((n >> 8) + 128) as u8);
        out.push(n as u8);
    } else {
        out.push(0xFF);
        out.extend_from_slice(&((n - 0x7F00) as u16).to_le_bytes());
    }
    if n > 0 {
        let codes: Vec<(usize, usize, usize)> = seqs.iter().map(|s| (code_of(&LL_BASE, s.lit), code_of(&ML_BASE, s.ml), (31 - s.off_base.leading_zeros()) as usize)).collect();
        let (mut cl, mut cm, mut co) = (vec![0u32; 36], vec![0u32; 53], vec![0u32; 32]);
        for &(a, b, c) in &codes {
            cl[a] += 1;
            cm[b] += 1;
            co[c] += 1;
        }
        let (ml_mode, ml_desc, ml_t) = choose_table(&cm, &ML_DEFAULT, 6, 9, n);
        let (ll_mode, ll_desc, ll_t) = choose_table(&cl, &LL_DEFAULT, 6, 9, n);
        let (of_mode, of_desc, of_t) = choose_table(&co, &OF_DEFAULT, 5, 8, n);
        let (ll_t, ml_t, of_t) = (&ll_t, &ml_t, &of_t);
        out.push((ll_mode << 6) | (of_mode << 4) | (ml_mode << 2));
        out.extend_from_slice(&ll_desc);
        out.extend_from_slice(&of_desc);
        out.extend_from_slice(&ml_desc);
        let mut w = BitOut::new();
        let (llc, mlc, ofc) = codes[n - 1];
        let mut st_ml = ml_t.init(mlc);
        let mut st_of = of_t.init(ofc);
        let mut st_ll = ll_t.init(llc);
        let extra = |w: &mut BitOut, s: &Seq, (llc, mlc, ofc): (usize, usize, usize)| {
            w.add((s.lit - LL_BASE[llc]) as u64, LL_BITS[llc] as u32);
            w.add((s.ml - ML_BASE[mlc]) as u64, ML_BITS[mlc] as u32);
            w.add((s.off_base - (1 << ofc)) as u64, ofc as u32);
        };
        extra(&mut w, &seqs[n - 1], codes[n - 1]);
        for k in (0..n - 1).rev() {
            let (llc, mlc, ofc) = codes[k];
            of_t.encode(&mut w, &mut st_of, ofc);
            ml_t.encode(&mut w, &mut st_ml, mlc);
            ll_t.encode(&mut w, &mut st_ll, llc);
            extra(&mut w, &seqs[k], codes[k]);
        }
        ml_t.flush(&mut w, st_ml);
        of_t.flush(&mut w, st_of);
        ll_t.flush(&mut w, st_ll);
        out.extend_from_slice(&w.close());
    }
    if out.len() >= end - start {
        // Stored instead: the decoder never sees these sequences.
        *reps = saved;
        return None;
    }
    Some(out)
}
