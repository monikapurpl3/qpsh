//! DEFLATE (RFC 1951) compression and decompression, and CRC-32.
//!
//! The compressor follows zlib's design: 3-byte hash chains over a 32 KiB
//! window, lazy matching from level 4 up, and per block the cheapest of
//! dynamic Huffman, fixed Huffman or stored encoding.

use crate::stream::{fill, Error, PIECE};
use std::io::BufRead;
use std::sync::OnceLock;

// ------------------------------------------------------------ CRC-32

fn crc_tables() -> &'static [[u32; 256]; 8] {
    static T: OnceLock<Box<[[u32; 256]; 8]>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Box::new([[0u32; 256]; 8]);
        for i in 0..256u32 {
            let mut c = i;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            t[0][i as usize] = c;
        }
        for i in 0..256 {
            for k in 1..8 {
                let p = t[k - 1][i];
                t[k][i] = (p >> 8) ^ t[0][(p & 0xff) as usize];
            }
        }
        t
    })
}

/// Continue a CRC-32 (start with 0).
pub fn crc32_update(crc: u32, data: &[u8]) -> u32 {
    #[cfg(target_arch = "x86_64")]
    if data.len() >= 64 && is_x86_feature_detected!("pclmulqdq") && is_x86_feature_detected!("sse4.1") {
        let n = data.len() & !15;
        // SAFETY: the processor has the instructions; at least 64 bytes, a multiple of 16.
        let c = unsafe { crc32_fold(!crc, &data[..n]) };
        return crc32_table(!c, &data[n..]);
    }
    crc32_table(crc, data)
}

/// 64 bytes at a time with carry-less multiplication: Intel's "Fast CRC
/// Computation for Generic Polynomials Using PCLMULQDQ Instruction", with
/// the constants for this polynomial (bit-reflected).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "pclmulqdq,sse4.1")]
unsafe fn crc32_fold(crc: u32, data: &[u8]) -> u32 {
    use std::arch::x86_64::*;
    // SAFETY: every load is of 16 bytes in `data`.
    unsafe {
        let at = |i: usize| _mm_loadu_si128(data.as_ptr().add(i) as *const __m128i);
        let fold = |x: __m128i, k: __m128i, y: __m128i| _mm_xor_si128(_mm_xor_si128(_mm_clmulepi64_si128(x, k, 0x00), _mm_clmulepi64_si128(x, k, 0x11)), y);
        let mut x = [_mm_xor_si128(at(0), _mm_cvtsi32_si128(crc as i32)), at(16), at(32), at(48)];
        let k = _mm_set_epi64x(0x01_c6e4_1596, 0x01_5444_2bd4);
        let mut i = 64;
        while i + 64 <= data.len() {
            x = [fold(x[0], k, at(i)), fold(x[1], k, at(i + 16)), fold(x[2], k, at(i + 32)), fold(x[3], k, at(i + 48))];
            i += 64;
        }
        let k = _mm_set_epi64x(0x00_ccaa_009e, 0x01_7519_97d0);
        let mut x = fold(fold(fold(x[0], k, x[1]), k, x[2]), k, x[3]);
        while i < data.len() {
            x = fold(x, k, at(i));
            i += 16;
        }
        // 128 bits to 64, to 32 (Barrett).
        let low = _mm_setr_epi32(!0, 0, !0, 0);
        x = _mm_xor_si128(_mm_srli_si128(x, 8), _mm_clmulepi64_si128(x, k, 0x10));
        x = _mm_xor_si128(_mm_srli_si128(x, 4), _mm_clmulepi64_si128(_mm_and_si128(x, low), _mm_set_epi64x(0, 0x01_63cd_6124), 0x00));
        let p = _mm_set_epi64x(0x01_f701_1641, 0x01_db71_0641);
        let q = _mm_and_si128(_mm_clmulepi64_si128(_mm_and_si128(x, low), p, 0x10), low);
        _mm_extract_epi32(_mm_xor_si128(x, _mm_clmulepi64_si128(q, p, 0x00)), 1) as u32
    }
}

/// The CRC of two pieces from the CRCs of each, for second pieces of one
/// length (zlib's crc32_combine).
pub struct CrcJoin([u32; 32]);

impl CrcJoin {
    pub fn new(len: usize) -> CrcJoin {
        let times = |m: &[u32; 32], v: u32| (0..32).filter(|b| v >> b & 1 != 0).fold(0, |a, b| a ^ m[b as usize]);
        let square = |m: &[u32; 32]| -> [u32; 32] { std::array::from_fn(|i| times(m, m[i])) };
        // One zero bit, then a byte of them, then what `len` needs.
        let mut bit: [u32; 32] = std::array::from_fn(|i| if i == 0 { 0xEDB8_8320 } else { 1 << (i - 1) });
        for _ in 0..3 {
            bit = square(&bit);
        }
        let mut all: [u32; 32] = std::array::from_fn(|i| 1 << i);
        let mut n = len;
        while n > 0 {
            if n & 1 != 0 {
                all = std::array::from_fn(|i| times(&bit, all[i]));
            }
            bit = square(&bit);
            n >>= 1;
        }
        CrcJoin(all)
    }
    pub fn join(&self, a: u32, b: u32) -> u32 {
        (0..32).filter(|i| a >> i & 1 != 0).fold(b, |c, i| c ^ self.0[i as usize])
    }
}

fn crc32_table(crc: u32, data: &[u8]) -> u32 {
    let t = crc_tables();
    let mut c = !crc;
    let mut chunks = data.chunks_exact(8);
    for ch in &mut chunks {
        let a = c ^ u32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]);
        let b = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]);
        c = t[7][(a & 0xff) as usize]
            ^ t[6][((a >> 8) & 0xff) as usize]
            ^ t[5][((a >> 16) & 0xff) as usize]
            ^ t[4][(a >> 24) as usize]
            ^ t[3][(b & 0xff) as usize]
            ^ t[2][((b >> 8) & 0xff) as usize]
            ^ t[1][((b >> 16) & 0xff) as usize]
            ^ t[0][(b >> 24) as usize];
    }
    for &x in chunks.remainder() {
        c = t[0][((c ^ x as u32) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

pub fn crc32(data: &[u8]) -> u32 {
    crc32_update(0, data)
}

// ------------------------------------------------------------ tables

const LEN_BASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u16; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const DIST_EXTRA: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
const CL_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

fn fixed_lit_lengths() -> [u8; 288] {
    let mut l = [0u8; 288];
    for (i, x) in l.iter_mut().enumerate() {
        *x = match i {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    l
}

// ------------------------------------------------------------ inflate

struct Huff {
    /// FAST_BITS-bit table: (symbol << 4) | length; 0 = use the slow path.
    fast: Vec<u16>,
    counts: [u16; 16],
    symbols: Vec<u16>,
}

const FAST_BITS: u32 = 11;

impl Huff {
    fn new(lengths: &[u8]) -> Result<Huff, String> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        // Over-subscribed codes are invalid; incomplete ones are allowed.
        let mut left: i32 = 1;
        for len in 1..16 {
            left <<= 1;
            left -= counts[len] as i32;
            if left < 0 {
                return Err("inflate: over-subscribed Huffman code".into());
            }
        }
        let mut offs = [0u16; 16];
        for len in 1..15 {
            offs[len + 1] = offs[len] + counts[len];
        }
        let mut symbols = vec![0u16; lengths.len()];
        for (s, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbols[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        // Fast table from canonical codes (bit-reversed: LSB-first stream).
        let mut fast = vec![0u16; 1 << FAST_BITS];
        let mut code: u32 = 0;
        let mut next = [0u32; 16];
        for len in 1..16 {
            code = (code + counts[len - 1] as u32) << 1;
            next[len] = code;
        }
        for (s, &l) in lengths.iter().enumerate() {
            let l = l as u32;
            if l == 0 || l > FAST_BITS {
                continue;
            }
            let c = next[l as usize];
            next[l as usize] += 1;
            let rev = c.reverse_bits() >> (32 - l);
            let mut i = rev;
            while i < (1 << FAST_BITS) {
                fast[i as usize] = ((s as u16) << 4) | l as u16;
                i += 1 << l;
            }
        }
        Ok(Huff { fast, counts, symbols })
    }
}

struct Bits<'a> {
    b: &'a [u8],
    pos: usize,
    buf: u64,
    cnt: u32,
    /// Bits that were "read" past the end (zeros).
    over: u32,
}

impl Bits<'_> {
    #[inline(always)]
    fn refill(&mut self) {
        if self.pos + 8 <= self.b.len() {
            // One unaligned load; bits above the new count are the next
            // bytes and get OR-ed in again identically on the next refill.
            let v = u64::from_le_bytes(self.b[self.pos..self.pos + 8].try_into().unwrap());
            self.buf |= v << self.cnt;
            let bytes = (63 - self.cnt) / 8;
            self.pos += bytes as usize;
            self.cnt += bytes * 8;
            return;
        }
        while self.cnt <= 56 {
            if self.pos < self.b.len() {
                self.buf |= (self.b[self.pos] as u64) << self.cnt;
                self.pos += 1;
            } else {
                self.over += 8;
            }
            self.cnt += 8;
        }
    }
    #[inline]
    fn get(&mut self, n: u32) -> Result<u32, String> {
        if n == 0 {
            return Ok(0);
        }
        if self.cnt < n {
            self.refill();
        }
        let v = (self.buf & ((1u64 << n) - 1)) as u32;
        self.buf >>= n;
        self.cnt -= n;
        if self.over > self.cnt {
            return Err("inflate: unexpected end of data".into());
        }
        Ok(v)
    }
    #[inline]
    fn decode(&mut self, h: &Huff) -> Result<u16, String> {
        if self.cnt < 15 {
            self.refill();
        }
        let e = h.fast[(self.buf & ((1 << FAST_BITS) - 1)) as usize];
        if e != 0 {
            let l = (e & 15) as u32;
            self.buf >>= l;
            self.cnt -= l;
            if self.over > self.cnt {
                return Err("inflate: unexpected end of data".into());
            }
            return Ok(e >> 4);
        }
        // Slow path (codes longer than FAST_BITS), as in zlib's puff.
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= self.get(1)? as i32;
            let count = h.counts[len] as i32;
            if code - first < count {
                return Ok(h.symbols[(index + code - first) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("inflate: invalid Huffman code".into())
    }
    /// Drop to a byte boundary; returns the byte position in the input.
    fn align(&mut self) -> usize {
        let drop = self.cnt % 8;
        self.buf >>= drop;
        self.cnt -= drop;
        // Bytes still buffered go back to the input.
        let buffered = (self.cnt / 8) as usize;
        let real = buffered.saturating_sub((self.over / 8) as usize);
        self.buf = 0;
        self.cnt = 0;
        self.over = 0;
        self.pos -= real;
        self.pos
    }
}

/// The tables for one block's codes.
fn dynamic(br: &mut Bits) -> Result<(Huff, Huff), String> {
    let hlit = br.get(5)? as usize + 257;
    let hdist = br.get(5)? as usize + 1;
    let hclen = br.get(4)? as usize + 4;
    if hlit > 286 || hdist > 30 {
        return Err("inflate: bad code counts".into());
    }
    let mut cl = [0u8; 19];
    for &i in CL_ORDER.iter().take(hclen) {
        cl[i] = br.get(3)? as u8;
    }
    let clh = Huff::new(&cl)?;
    let mut lens = vec![0u8; hlit + hdist];
    let mut i = 0;
    while i < lens.len() {
        let sym = br.decode(&clh)?;
        let (val, rep) = match sym {
            0..=15 => (sym as u8, 1),
            16 => {
                if i == 0 {
                    return Err("inflate: repeat with no previous length".into());
                }
                (lens[i - 1], 3 + br.get(2)? as usize)
            }
            17 => (0, 3 + br.get(3)? as usize),
            18 => (0, 11 + br.get(7)? as usize),
            _ => return Err("inflate: bad code length symbol".into()),
        };
        if i + rep > lens.len() {
            return Err("inflate: too many code lengths".into());
        }
        lens[i..i + rep].fill(val);
        i += rep;
    }
    if lens[256] == 0 {
        return Err("inflate: no end-of-block code".into());
    }
    Ok((Huff::new(&lens[..hlit])?, Huff::new(&lens[hlit..])?))
}

/// Compressed input in pieces, for [`Inflate`] and what frames it.
pub struct Input<'a> {
    src: &'a mut dyn BufRead,
    pub buf: Vec<u8>,
    /// The next byte in `buf`.
    pub pos: usize,
    /// Bytes read in all.
    pub total: u64,
}

impl<'a> Input<'a> {
    pub fn new(src: &'a mut dyn BufRead) -> Input<'a> {
        Input { src, buf: Vec::new(), pos: 0, total: 0 }
    }
    /// Have `want` bytes from `pos` on, or all that are left.
    pub fn need(&mut self, want: usize) -> Result<&[u8], Error> {
        let have = self.buf.len() - self.pos;
        if have < want {
            // (A bit reader is up to 8 bytes ahead, and goes back at the end.)
            let gone = self.pos.saturating_sub(8);
            self.buf.drain(..gone);
            self.pos -= gone;
            fill(self.src, &mut self.buf, self.pos + want.max(PIECE)).map_err(Error::Read)?;
            self.total += (self.buf.len() - self.pos - have) as u64;
        }
        Ok(&self.buf[self.pos..])
    }
}

/// Decompress a raw DEFLATE stream in pieces: `out` gets the data. The
/// input is then at the byte after the stream.
pub fn inflate_stream(input: &mut Input, out: &mut dyn FnMut(&[u8]) -> Result<(), Error>) -> Result<(), Error> {
    // More than a stored block or a header takes.
    const AHEAD: usize = 70_000;
    let fixed = (Huff::new(&fixed_lit_lengths())?, Huff::new(&[5u8; 30])?);
    let mut data: Vec<u8> = Vec::with_capacity(WSIZE + PIECE + 600);
    // What of `data` is passed on; the window before that stays.
    let mut done = 0;
    let (mut buf, mut cnt) = (0u64, 0u32);
    // The tables of the block it is in, and whether that is the last one.
    let mut codes_of: Option<Option<(Huff, Huff)>> = None;
    let mut last = false;
    loop {
        input.need(AHEAD)?;
        let end = input.buf.len();
        let all = end - input.pos < AHEAD;
        let mut br = Bits { b: &input.buf, pos: input.pos, buf, cnt, over: 0 };
        // Stop where a symbol could need what isn't read yet.
        let limit = if all { usize::MAX } else { end - 64 };
        let r = (|| -> Result<bool, String> {
            while data.len() < WSIZE + PIECE && br.pos < limit {
                let tables = match &codes_of {
                    Some(t) => t.as_ref().unwrap_or(&fixed),
                    None => {
                        if last {
                            return Ok(true);
                        }
                        if !all && end - br.pos < AHEAD {
                            break;
                        }
                        last = br.get(1)? == 1;
                        match br.get(2)? {
                            0 => {
                                stored(&mut br, &mut data)?;
                                continue;
                            }
                            1 => codes_of = Some(None),
                            2 => codes_of = Some(Some(dynamic(&mut br)?)),
                            _ => return Err("inflate: invalid block type".into()),
                        }
                        continue;
                    }
                };
                if codes(&mut br, &mut data, &tables.0, &tables.1, limit, WSIZE + PIECE)? {
                    codes_of = None;
                }
            }
            Ok(last && codes_of.is_none())
        })();
        let finished = matches!(r, Ok(true));
        if finished {
            br.align();
        }
        (input.pos, buf, cnt) = (br.pos, br.buf, br.cnt);
        out(&data[done..])?;
        if finished {
            return Ok(());
        }
        r?;
        if data.len() > WSIZE {
            let keep = data.len() - WSIZE;
            data.copy_within(keep.., 0);
            data.truncate(WSIZE);
        }
        done = data.len();
        if crate::interrupted() {
            return Err(Error::Data("interrupted".into()));
        }
    }
}

fn stored(br: &mut Bits, out: &mut Vec<u8>) -> Result<(), String> {
    let p = br.align();
    let data = br.b;
    if p + 4 > data.len() {
        return Err("inflate: truncated stored block (unexpected end)".into());
    }
    let len = u16::from_le_bytes([data[p], data[p + 1]]) as usize;
    let nlen = u16::from_le_bytes([data[p + 2], data[p + 3]]) as usize;
    if len != !nlen & 0xffff {
        return Err("inflate: stored block length mismatch".into());
    }
    if p + 4 + len > data.len() {
        return Err("inflate: truncated stored block (unexpected end)".into());
    }
    out.extend_from_slice(&data[p + 4..p + 4 + len]);
    br.pos = p + 4 + len;
    Ok(())
}

/// Decompress a raw DEFLATE stream. Returns the data and how many input
/// bytes the stream used (a gzip trailer follows it).
pub fn inflate(data: &[u8]) -> Result<(Vec<u8>, usize), String> {
    inflate_with_capacity(data, data.len().saturating_mul(3))
}

/// [`inflate`] with the expected output size (gzip stores it).
pub fn inflate_with_capacity(data: &[u8], expected: usize) -> Result<(Vec<u8>, usize), String> {
    let mut out: Vec<u8> = Vec::with_capacity(expected.min(1 << 32) + 300);
    let mut br = Bits { b: data, pos: 0, buf: 0, cnt: 0, over: 0 };
    let fixed = (Huff::new(&fixed_lit_lengths())?, Huff::new(&[5u8; 30])?);
    loop {
        let last = br.get(1)? == 1;
        match br.get(2)? {
            0 => stored(&mut br, &mut out)?,
            1 => drop(codes(&mut br, &mut out, &fixed.0, &fixed.1, usize::MAX, usize::MAX)?),
            2 => {
                let (lh, dh) = dynamic(&mut br)?;
                codes(&mut br, &mut out, &lh, &dh, usize::MAX, usize::MAX)?;
            }
            _ => return Err("inflate: invalid block type".into()),
        }
        if last {
            break;
        }
    }
    let used = br.align();
    Ok((out, used))
}

/// One block's symbols; false when it stopped at a limit of the input or
/// the output instead of the block's end.
fn codes(br: &mut Bits, out: &mut Vec<u8>, lit: &Huff, dist: &Huff, in_limit: usize, out_limit: usize) -> Result<bool, String> {
    loop {
        if br.pos >= in_limit || out.len() >= out_limit {
            return Ok(false);
        }
        // Room for a whole match plus an 8-byte over-copy.
        if out.capacity() - out.len() < 258 + 16 {
            out.reserve(out.len().max(1 << 16));
        }
        let sym = br.decode(lit)? as usize;
        if sym < 256 {
            // SAFETY: capacity was ensured above.
            unsafe {
                let l = out.len();
                *out.as_mut_ptr().add(l) = sym as u8;
                out.set_len(l + 1);
            }
            continue;
        }
        if sym == 256 {
            return Ok(true);
        }
        let li = sym - 257;
        if li >= 29 {
            return Err("inflate: bad length code".into());
        }
        let len = LEN_BASE[li] as usize + br.get(LEN_EXTRA[li] as u32)? as usize;
        let di = br.decode(dist)? as usize;
        if di >= 30 {
            return Err("inflate: bad distance code".into());
        }
        let d = DIST_BASE[di] as usize + br.get(DIST_EXTRA[di] as u32)? as usize;
        if d > out.len() {
            return Err("inflate: distance too far back".into());
        }
        // SAFETY: d <= out.len() was checked; capacity covers len + 8 bytes
        // of over-copy past the end (beyond len, later overwritten).
        unsafe {
            let l = out.len();
            let dst = out.as_mut_ptr().add(l);
            let src = dst.sub(d);
            if d >= 8 {
                // 8 bytes at a time: each read is at least 8 bytes behind
                // the write, so it only sees finished output.
                let mut k = 0;
                while k < len {
                    (dst.add(k) as *mut u64).write_unaligned((src.add(k) as *const u64).read_unaligned());
                    k += 8;
                }
            } else {
                for k in 0..len {
                    *dst.add(k) = *src.add(k);
                }
            }
            out.set_len(l + len);
        }
    }
}

// ------------------------------------------------------------ deflate

struct BitWriter {
    out: Vec<u8>,
    buf: u64,
    cnt: u32,
}

impl BitWriter {
    #[inline(always)]
    fn put(&mut self, v: u32, n: u32) {
        self.buf |= (v as u64) << self.cnt;
        self.cnt += n;
        if self.cnt >= 32 {
            self.out.extend_from_slice(&(self.buf as u32).to_le_bytes());
            self.buf >>= 32;
            self.cnt -= 32;
        }
    }
    fn align(&mut self) {
        while self.cnt > 0 {
            self.out.push(self.buf as u8);
            self.buf >>= 8;
            self.cnt = self.cnt.saturating_sub(8);
        }
        self.buf = 0;
    }
}

/// Code lengths for `freqs`, at most `max_bits` long (zlib's approach:
/// Huffman, then redistribute overflowing lengths).
fn code_lengths(freqs: &[u32], max_bits: u32) -> Vec<u8> {
    let n = freqs.len();
    let mut lens = vec![0u8; n];
    let mut syms: Vec<usize> = (0..n).filter(|&i| freqs[i] > 0).collect();
    if syms.is_empty() {
        return lens;
    }
    if syms.len() == 1 {
        lens[syms[0]] = 1;
        return lens;
    }
    syms.sort_by_key(|&s| (freqs[s], s));
    // Two-queue Huffman: leaves sorted, internal nodes created in order.
    let m = syms.len();
    let mut weight: Vec<u64> = syms.iter().map(|&s| freqs[s] as u64).collect();
    let mut parent: Vec<usize> = vec![usize::MAX; 2 * m - 1];
    weight.reserve(m - 1);
    let (mut li, mut ni) = (0usize, m);
    let take = |weight: &Vec<u64>, li: &mut usize, ni: &mut usize, end: usize| -> usize {
        if *li < m && (*ni >= end || weight[*li] <= weight[*ni]) {
            *li += 1;
            *li - 1
        } else {
            *ni += 1;
            *ni - 1
        }
    };
    for k in m..2 * m - 1 {
        let a = take(&weight, &mut li, &mut ni, k);
        let b = take(&weight, &mut li, &mut ni, k);
        weight.push(weight[a] + weight[b]);
        parent[a] = k;
        parent[b] = k;
    }
    let mut depth = vec![0u32; 2 * m - 1];
    for k in (0..2 * m - 2).rev() {
        depth[k] = depth[parent[k]] + 1;
    }
    // Count lengths, clamping to max_bits, then bring the Kraft sum back
    // to at most 1 (each step moves a leaf down and frees a max-length slot).
    let mx = max_bits as usize;
    let mut bl_count = vec![0u32; mx + 1];
    for &d in depth.iter().take(m) {
        bl_count[(d as usize).min(mx)] += 1;
    }
    let mut excess: i64 = (1..=mx).map(|b| (bl_count[b] as i64) << (mx - b)).sum::<i64>() - (1i64 << mx);
    while excess > 0 {
        let mut bits = mx - 1;
        while bl_count[bits] == 0 {
            bits -= 1;
        }
        bl_count[bits] -= 1;
        bl_count[bits + 1] += 2;
        bl_count[mx] -= 1;
        excess -= 1;
    }
    // Longest codes go to the least frequent symbols (syms is ascending).
    let mut idx = 0;
    for bits in (1..=max_bits as usize).rev() {
        for _ in 0..bl_count[bits] {
            lens[syms[idx]] = bits as u8;
            idx += 1;
        }
    }
    lens
}

/// Canonical codes, bit-reversed for LSB-first output.
fn codes_for(lens: &[u8]) -> Vec<u16> {
    let mut count = [0u32; 16];
    for &l in lens {
        count[l as usize] += 1;
    }
    count[0] = 0;
    let mut next = [0u32; 16];
    let mut code = 0u32;
    for b in 1..16 {
        code = (code + count[b - 1]) << 1;
        next[b] = code;
    }
    lens.iter()
        .map(|&l| {
            if l == 0 {
                return 0;
            }
            let c = next[l as usize];
            next[l as usize] += 1;
            (c.reverse_bits() >> (32 - l as u32)) as u16
        })
        .collect()
}

struct CodeTables {
    len: [u8; 259],
    dist: [u8; 512],
}

fn tables() -> &'static CodeTables {
    static T: OnceLock<CodeTables> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = CodeTables { len: [0; 259], dist: [0; 512] };
        for (l, slot) in t.len.iter_mut().enumerate().skip(3) {
            let mut i = 28;
            while LEN_BASE[i] as usize > l {
                i -= 1;
            }
            *slot = i as u8;
        }
        // zlib's layout: distances 1..=256 directly, larger ones by (d-1)>>7.
        let code = |d: usize| {
            let mut i = 29;
            while DIST_BASE[i] as usize > d {
                i -= 1;
            }
            i as u8
        };
        for d in 1..=256 {
            t.dist[d - 1] = code(d);
        }
        for k in 2..256 {
            t.dist[256 + k] = code((k << 7) + 1);
        }
        t
    })
}

#[inline(always)]
fn len_code(len: usize) -> usize {
    tables().len[len] as usize
}

#[inline(always)]
fn dist_code(d: usize) -> usize {
    let t = tables();
    if d <= 256 { t.dist[d - 1] as usize } else { t.dist[256 + ((d - 1) >> 7)] as usize }
}

/// A literal (dist == 0) or a match.
#[derive(Clone, Copy)]
struct Sym {
    len: u16,
    dist: u16,
}

/// Run-length encode code lengths with codes 16/17/18.
fn rle_lengths(lens: &[u8]) -> Vec<(u8, u8)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lens.len() {
        let l = lens[i];
        let mut run = 1;
        while i + run < lens.len() && lens[i + run] == l {
            run += 1;
        }
        if l == 0 && run >= 3 {
            let mut r = run;
            while r >= 3 {
                if r >= 11 {
                    let k = r.min(138);
                    out.push((18, (k - 11) as u8));
                    r -= k;
                } else {
                    let k = r.min(10);
                    out.push((17, (k - 3) as u8));
                    r -= k;
                }
            }
            for _ in 0..r {
                out.push((0, 0));
            }
        } else if l != 0 && run >= 4 {
            out.push((l, 0));
            let mut r = run - 1;
            while r >= 3 {
                let k = r.min(6);
                out.push((16, (k - 3) as u8));
                r -= k;
            }
            for _ in 0..r {
                out.push((l, 0));
            }
        } else {
            for _ in 0..run {
                out.push((l, 0));
            }
        }
        i += run;
    }
    out
}

fn write_block(w: &mut BitWriter, syms: &[Sym], raw: &[u8], last: bool) {
    let mut lf = vec![0u32; 286];
    let mut df = vec![0u32; 30];
    let mut extra_bits: u64 = 0;
    for s in syms {
        if s.dist == 0 {
            lf[s.len as usize] += 1;
        } else {
            let lc = len_code(s.len as usize);
            let dc = dist_code(s.dist as usize);
            lf[257 + lc] += 1;
            df[dc] += 1;
            extra_bits += LEN_EXTRA[lc] as u64 + DIST_EXTRA[dc] as u64;
        }
    }
    lf[256] = 1;
    // At least two distance codes keep every inflater happy (as zlib does).
    let used_d = df.iter().filter(|&&f| f > 0).count();
    if used_d < 2 {
        if df[0] == 0 {
            df[0] = 1;
        } else {
            df[1] = 1;
        }
    }
    let ll = code_lengths(&lf, 15);
    let dl = code_lengths(&df, 15);
    let hlit = (257..=286).rev().find(|&n| ll[n - 1] != 0).unwrap_or(257).max(257);
    let hdist = (1..=30).rev().find(|&n| dl[n - 1] != 0).unwrap_or(1).max(1);
    let mut all = ll[..hlit].to_vec();
    all.extend_from_slice(&dl[..hdist]);
    let rle = rle_lengths(&all);
    let mut cf = vec![0u32; 19];
    for &(c, _) in &rle {
        cf[c as usize] += 1;
    }
    let cl = code_lengths(&cf, 7);
    let hclen = (4..=19).rev().find(|&n| cl[CL_ORDER[n - 1]] != 0).unwrap_or(4);

    // Costs in bits.
    let cost = |litl: &[u8], distl: &[u8]| -> u64 {
        let mut c = extra_bits;
        for (i, &f) in lf.iter().enumerate() {
            c += f as u64 * litl[i] as u64;
        }
        for (i, &f) in df.iter().enumerate() {
            if f > 0 && distl.len() > i {
                c += f as u64 * distl[i] as u64;
            }
        }
        c
    };
    let mut dyn_cost = 3 + 14 + 3 * hclen as u64 + cost(&ll, &dl);
    for &(c, _) in &rle {
        dyn_cost += cl[c as usize] as u64 + match c {
            16 => 2,
            17 => 3,
            18 => 7,
            _ => 0,
        };
    }
    let fixed_l = fixed_lit_lengths();
    let fixed_cost = 3 + cost(&fixed_l[..286], &[5u8; 30]);
    let stored_cost = (raw.len() as u64 + 5 * raw.len().div_ceil(65535).max(1) as u64) * 8 + 8;

    let bfinal = last as u32;
    if stored_cost <= dyn_cost && stored_cost <= fixed_cost {
        write_stored(w, raw, last);
        return;
    }
    let (lcodes, dcodes, llens, dlens): (Vec<u16>, Vec<u16>, Vec<u8>, Vec<u8>);
    if fixed_cost < dyn_cost {
        w.put(bfinal, 1);
        w.put(1, 2);
        llens = fixed_l.to_vec();
        dlens = vec![5u8; 30];
    } else {
        w.put(bfinal, 1);
        w.put(2, 2);
        w.put((hlit - 257) as u32, 5);
        w.put((hdist - 1) as u32, 5);
        w.put((hclen - 4) as u32, 4);
        let ccodes = codes_for(&cl);
        for &i in CL_ORDER.iter().take(hclen) {
            w.put(cl[i] as u32, 3);
        }
        for &(c, e) in &rle {
            w.put(ccodes[c as usize] as u32, cl[c as usize] as u32);
            match c {
                16 => w.put(e as u32, 2),
                17 => w.put(e as u32, 3),
                18 => w.put(e as u32, 7),
                _ => {}
            }
        }
        llens = ll;
        dlens = dl;
    }
    lcodes = codes_for(&llens);
    dcodes = codes_for(&dlens);
    for s in syms {
        if s.dist == 0 {
            w.put(lcodes[s.len as usize] as u32, llens[s.len as usize] as u32);
        } else {
            let lc = len_code(s.len as usize);
            w.put(lcodes[257 + lc] as u32, llens[257 + lc] as u32);
            w.put((s.len - LEN_BASE[lc]) as u32, LEN_EXTRA[lc] as u32);
            let dc = dist_code(s.dist as usize);
            w.put(dcodes[dc] as u32, dlens[dc] as u32);
            w.put((s.dist - DIST_BASE[dc]) as u32, DIST_EXTRA[dc] as u32);
        }
    }
    w.put(lcodes[256] as u32, llens[256] as u32);
}

fn write_stored(w: &mut BitWriter, raw: &[u8], last: bool) {
    let chunks: Vec<&[u8]> = if raw.is_empty() { vec![raw] } else { raw.chunks(65535).collect() };
    let n = chunks.len();
    for (i, ch) in chunks.into_iter().enumerate() {
        w.put(u32::from(last && i + 1 == n), 1);
        w.put(0, 2);
        w.align();
        let len = ch.len() as u16;
        w.out.extend_from_slice(&len.to_le_bytes());
        w.out.extend_from_slice(&(!len).to_le_bytes());
        w.out.extend_from_slice(ch);
    }
}

/// (good_length, max_lazy, nice_length, max_chain), as in zlib.
const LEVELS: [(usize, usize, usize, usize); 10] = [
    (0, 0, 0, 0),
    (4, 4, 8, 4),
    (4, 5, 16, 8),
    (4, 6, 32, 32),
    (4, 4, 16, 16),
    (8, 16, 32, 32),
    (8, 16, 128, 128),
    (8, 32, 128, 256),
    (32, 128, 258, 1024),
    (32, 258, 258, 4096),
];

const WSIZE: usize = 32768;
const WMASK: usize = WSIZE - 1;
const HBITS: u32 = 15;
const NIL: u32 = u32::MAX;
/// zlib's MAX_DIST: the window minus the lookahead it keeps.
const MAX_DIST: usize = WSIZE - 262;
/// Readable bytes past the end, so the match loop needs no bounds checks.
const PAD: usize = 272;

#[inline(always)]
fn rd64(b: &[u8], i: usize) -> u64 {
    debug_assert!(i + 8 <= b.len());
    // SAFETY: callers keep i + 8 within the padded buffer.
    unsafe { std::ptr::read_unaligned(b.as_ptr().add(i) as *const u64) }
}

#[inline(always)]
fn rd16(b: &[u8], i: usize) -> u16 {
    debug_assert!(i + 2 <= b.len());
    // SAFETY: as above.
    unsafe { std::ptr::read_unaligned(b.as_ptr().add(i) as *const u16) }
}

#[inline(always)]
fn hash3(b: &[u8], i: usize) -> usize {
    let v = rd64(b, i) as u32 & 0x00ff_ffff;
    (v.wrapping_mul(0x9E37_79B1) >> (32 - HBITS)) as usize
}

struct Matcher<'a> {
    b: &'a [u8], // padded input
    n: usize,    // real length
    head: Vec<u32>,
    prev: Vec<u32>,
    good: usize,
    nice: usize,
    max_chain: usize,
}

impl Matcher<'_> {
    #[inline(always)]
    fn insert(&mut self, i: usize) -> u32 {
        let h = hash3(self.b, i);
        let old = self.head[h];
        self.prev[i & WMASK] = old;
        self.head[h] = i as u32;
        old
    }

    /// Longest match at `i` starting from chain entry `cand`, better than
    /// `prev_len`. Returns (length, distance) or (0, 0).
    #[inline(always)]
    fn longest(&self, i: usize, mut cand: u32, prev_len: usize) -> (usize, usize) {
        let b = self.b;
        let maxlen = (self.n - i).min(258);
        if prev_len >= maxlen || maxlen < 3 {
            return (0, 0);
        }
        let mut chain = if prev_len >= self.good { self.max_chain >> 2 } else { self.max_chain };
        let nice = self.nice.min(maxlen);
        let limit = i.saturating_sub(MAX_DIST);
        let mut best = prev_len.max(2);
        let mut best_d = 0;
        let start16 = rd16(b, i);
        let mut end16 = rd16(b, i + best - 1);
        while cand != NIL {
            let c = cand as usize;
            if c <= limit && limit > 0 || c >= i {
                break;
            }
            // Cheap rejection: the two bytes around the current best end,
            // then the first two (as zlib's scan_end / scan_start).
            if rd16(b, c + best - 1) == end16 && rd16(b, c) == start16 {
                let mut l = 2;
                loop {
                    let x = rd64(b, c + l) ^ rd64(b, i + l);
                    if x != 0 {
                        l += (x.trailing_zeros() / 8) as usize;
                        break;
                    }
                    l += 8;
                    if l >= maxlen {
                        break;
                    }
                }
                let l = l.min(maxlen);
                if l > best {
                    best = l;
                    best_d = i - c;
                    if l >= nice {
                        break;
                    }
                    end16 = rd16(b, i + best - 1);
                }
            }
            chain -= 1;
            if chain == 0 {
                break;
            }
            let next = self.prev[c & WMASK];
            // A slot overwritten by a newer position ends the chain.
            if next != NIL && next as usize >= c {
                break;
            }
            cand = next;
        }
        if best_d == 0 { (0, 0) } else { (best, best_d) }
    }
}

/// Compress `data` to a raw DEFLATE stream; `level` 0 (stored) to 9.
pub fn deflate(data: &[u8], level: u32) -> Vec<u8> {
    let level = level.min(9) as usize;
    if level == 0 || data.len() < 4 {
        let mut w = BitWriter { out: Vec::with_capacity(data.len() + 64), buf: 0, cnt: 0 };
        if level == 0 {
            write_stored(&mut w, data, true);
        } else {
            let syms: Vec<Sym> = data.iter().map(|&b| Sym { len: b as u16, dist: 0 }).collect();
            write_block(&mut w, &syms, data, true);
        }
        w.align();
        return w.out;
    }
    let padded = pad(data);
    let mut tabs = (vec![NIL; 1 << HBITS], vec![NIL; WSIZE]);
    compress_chunk(&padded, 0, data.len(), level, true, &mut tabs)
}

/// Chunk size for parallel compression (as pigz).
pub const CHUNK: usize = 128 * 1024;

/// Like [`deflate`], but compresses 128 KiB chunks on `threads` threads,
/// each primed with the 32 KiB before it (pigz's method). The output is
/// one valid stream and doesn't depend on the number of threads.
pub fn deflate_parallel(data: &[u8], level: u32, threads: usize) -> Vec<u8> {
    let level9 = level.min(9) as usize;
    // Chunk whenever the input is large, even on one thread, so the
    // output is the same for any thread count.
    if level9 == 0 || data.len() < 2 * CHUNK {
        return deflate(data, level);
    }
    let threads = threads.max(1);
    let padded = pad(data);
    let n = data.len();
    let chunks = n.div_ceil(CHUNK);
    let results: Vec<std::sync::Mutex<Vec<u8>>> = (0..chunks).map(|_| std::sync::Mutex::new(Vec::new())).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|sc| {
        for _ in 0..threads.min(chunks) {
            sc.spawn(|| {
                let mut tabs = (vec![NIL; 1 << HBITS], vec![NIL; WSIZE]);
                loop {
                    let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if k >= chunks {
                        break;
                    }
                    let (start, end) = (k * CHUNK, ((k + 1) * CHUNK).min(n));
                    let out = compress_chunk(&padded, start, end, level9, k + 1 == chunks, &mut tabs);
                    *results[k].lock().unwrap() = out;
                }
            });
        }
    });
    let total: usize = results.iter().map(|r| r.lock().unwrap().len()).sum();
    let mut out = Vec::with_capacity(total);
    for r in results {
        out.extend_from_slice(&r.into_inner().unwrap());
    }
    out
}

/// A chunk of a longer stream, with the up to 32 KiB before it, as
/// [`deflate_parallel`] makes them.
pub struct Chunk {
    /// The dictionary and the data, then room to read past the end.
    pub data: Vec<u8>,
    pub start: usize,
    pub last: bool,
}

/// What a thread needs to compress chunks.
pub struct Tables(Vec<u32>, Vec<u32>);

impl Tables {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Tables {
        Tables(vec![NIL; 1 << HBITS], vec![NIL; WSIZE])
    }
}

/// Cut `src` (whose first bytes are in `have`) into chunks.
pub struct Chunks<'a> {
    pub src: &'a mut dyn BufRead,
    pub have: Vec<u8>,
    pub dict: Vec<u8>,
    pub ended: bool,
}

impl Chunks<'_> {
    pub fn next(&mut self) -> Result<Option<Chunk>, Error> {
        if self.ended {
            return Ok(None);
        }
        // One byte more tells whether it is the last one.
        fill(self.src, &mut self.have, CHUNK + 1).map_err(Error::Read)?;
        let n = self.have.len().min(CHUNK);
        self.ended = self.have.len() <= CHUNK;
        let mut data = Vec::with_capacity(self.dict.len() + n + PAD);
        data.extend_from_slice(&self.dict);
        data.extend_from_slice(&self.have[..n]);
        let start = self.dict.len();
        self.dict.clear();
        self.dict.extend_from_slice(&data[data.len().saturating_sub(WSIZE)..]);
        self.have.drain(..n);
        data.resize(data.len() + PAD, 0);
        Ok(Some(Chunk { data, start, last: self.ended }))
    }
}

/// The chunk's part of the stream, its CRC-32 and its length.
pub fn deflate_chunk(t: &mut Tables, c: Chunk, level: u32) -> (Vec<u8>, u32, usize) {
    let end = c.data.len() - PAD;
    let mut tabs = (std::mem::take(&mut t.0), std::mem::take(&mut t.1));
    let out = compress_chunk(&c.data, c.start, end, level.clamp(1, 9) as usize, c.last, &mut tabs);
    (t.0, t.1) = tabs;
    (out, crc32(&c.data[c.start..end]), end - c.start)
}

fn pad(data: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(data.len() + PAD);
    p.extend_from_slice(data);
    p.resize(data.len() + PAD, 0);
    p
}

/// Compress padded[start..end] (positions before `start` serve as the
/// dictionary). Non-final chunks end with an empty stored block so the
/// output is byte-aligned and chunks concatenate.
fn compress_chunk(padded: &[u8], start: usize, end: usize, level: usize, last: bool, tabs: &mut (Vec<u32>, Vec<u32>)) -> Vec<u8> {
    let (good, max_lazy, nice, max_chain) = LEVELS[level];
    let mut w = BitWriter { out: Vec::with_capacity((end - start) / 2 + 64), buf: 0, cnt: 0 };
    tabs.0.fill(NIL);
    tabs.1.fill(NIL);
    let mut m = Matcher { b: padded, n: end, head: std::mem::take(&mut tabs.0), prev: std::mem::take(&mut tabs.1), good, nice, max_chain };
    // Positions from end-2 on can't start a 3-byte match: don't hash them.
    let hash_end = end.saturating_sub(2);
    for k in start.saturating_sub(WSIZE)..start {
        m.insert(k);
    }
    let mut syms: Vec<Sym> = Vec::with_capacity(16384);
    let mut block_start = start;
    let flush = |w: &mut BitWriter, syms: &mut Vec<Sym>, block_start: &mut usize, upto: usize, last: bool| {
        write_block(w, syms, &padded[*block_start..upto], last);
        syms.clear();
        *block_start = upto;
    };
    let mut i = start;
    if level < 4 {
        // Greedy (zlib's deflate_fast).
        while i < end {
            let mut l = 0;
            let mut d = 0;
            if i < hash_end {
                let cand = m.insert(i);
                if cand != NIL {
                    (l, d) = m.longest(i, cand, 0);
                }
            }
            if l >= 3 {
                syms.push(Sym { len: l as u16, dist: d as u16 });
                if l <= max_lazy {
                    for k in i + 1..(i + l).min(hash_end) {
                        m.insert(k);
                    }
                }
                i += l;
            } else {
                syms.push(Sym { len: padded[i] as u16, dist: 0 });
                i += 1;
            }
            if syms.len() >= 16383 {
                flush(&mut w, &mut syms, &mut block_start, i, false);
            }
        }
    } else {
        // Lazy (zlib's deflate_slow): keep the previous match, take the longer.
        let (mut prev_len, mut prev_dist) = (0usize, 0usize);
        let mut have_prev = false; // a literal at i-1 is pending
        while i < end {
            let (mut cur_len, mut cur_dist) = (0, 0);
            if i < hash_end {
                let cand = m.insert(i);
                if cand != NIL && prev_len < max_lazy {
                    (cur_len, cur_dist) = m.longest(i, cand, prev_len);
                    if cur_len == 3 && cur_dist > 4096 {
                        cur_len = 0;
                    }
                }
            }
            if have_prev && prev_len >= 3 && cur_len <= prev_len {
                syms.push(Sym { len: prev_len as u16, dist: prev_dist as u16 });
                let e = i - 1 + prev_len;
                for k in i + 1..e.min(hash_end) {
                    m.insert(k);
                }
                i = e;
                have_prev = false;
                prev_len = 0;
                prev_dist = 0;
            } else {
                if have_prev {
                    syms.push(Sym { len: padded[i - 1] as u16, dist: 0 });
                }
                have_prev = true;
                prev_len = cur_len;
                prev_dist = cur_dist;
                i += 1;
            }
            if syms.len() >= 16383 {
                let upto = if have_prev { i - 1 } else { i };
                flush(&mut w, &mut syms, &mut block_start, upto, false);
            }
        }
        if have_prev {
            syms.push(Sym { len: padded[end - 1] as u16, dist: 0 });
        }
    }
    flush(&mut w, &mut syms, &mut block_start, end, last);
    if !last {
        // Sync flush: an empty stored block ends on a byte boundary.
        write_stored(&mut w, &[], false);
    }
    w.align();
    tabs.0 = m.head;
    tabs.1 = m.prev;
    w.out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(data: &[u8]) {
        for level in [0, 1, 3, 4, 6, 9] {
            let c = deflate(data, level);
            let (d, used) = inflate(&c).unwrap_or_else(|e| panic!("level {level}: {e}"));
            assert_eq!(d, data, "level {level}");
            assert_eq!(used, c.len(), "level {level}");
        }
    }

    #[test]
    fn parallel_matches_reference() {
        let text: Vec<u8> = (0..1_000_000u32).map(|i| b"lorem ipsum dolor sit amet, consectetur "[(i as usize * 7 + i as usize / 1000) % 40]).collect();
        for level in [1, 6, 9] {
            let p = deflate_parallel(&text, level, 8);
            assert_eq!(inflate(&p).unwrap().0, text, "level {level}");
            // Independent of the thread count.
            assert_eq!(p, deflate_parallel(&text, level, 3));
        }
    }

    #[test]
    fn crc() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32_update(crc32(b"1234"), b"56789"), 0xCBF4_3926);
    }

    #[test]
    fn roundtrips() {
        roundtrip(b"");
        roundtrip(b"a");
        roundtrip(b"abcabcabcabcabcabcabc hello hello hello");
        let mut x: u64 = 1;
        let rnd: Vec<u8> = (0..200_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x & 0xff) as u8
            })
            .collect();
        roundtrip(&rnd);
        let text: Vec<u8> = (0..300_000).map(|i| b"the quick brown fox jumps over the lazy dog\n"[i % 44]).collect();
        roundtrip(&text);
        let skew: Vec<u8> = (0..100_000).map(|i| if i % 97 == 0 { (i % 251) as u8 } else { b'a' }).collect();
        roundtrip(&skew);
    }
}
