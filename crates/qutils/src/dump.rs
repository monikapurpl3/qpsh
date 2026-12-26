//! Encoding and dump applets: base64 base32 od hexdump xxd strings.

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};

use crate::cat::open_in;
use crate::common::*;
use qcore::stream::Error;
use qcore::Ctx;

pub const APPLETS: &[(&str, Applet)] = &[
    ("base64", base64),
    ("base32", base32),
    ("od", od),
    ("hexdump", hexdump),
    ("xxd", xxd),
    ("strings", strings),
];

use HasArg::{No, Opt, Req};

fn read_some(r: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match r.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            x => return x,
        }
    }
}

/// Outcome of a streaming pass.
enum Fail {
    R(io::Error),
    W(io::Error),
    Int,
    Invalid,
}

impl From<Error> for Fail {
    fn from(e: Error) -> Fail {
        match e {
            Error::Read(e) => Fail::R(e),
            Error::Write(e) => Fail::W(e),
            Error::Data(_) => Fail::Int,
        }
    }
}

// ===========================================================================
// base64 / base32
// ===========================================================================

struct Codec {
    name: &'static str,
    alpha: &'static [u8],
    in_grp: usize,
    out_grp: usize,
    bits: u32,
}

const B64: Codec = Codec {
    name: "base64",
    alpha: b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/",
    in_grp: 3,
    out_grp: 4,
    bits: 6,
};

const B32: Codec = Codec { name: "base32", alpha: b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567", in_grp: 5, out_grp: 8, bits: 5 };

impl Codec {
    fn encode_group(&self, inp: &[u8], out: &mut Vec<u8>) {
        let mut v: u64 = 0;
        for i in 0..self.in_grp {
            v = (v << 8) | *inp.get(i).unwrap_or(&0) as u64;
        }
        let total_bits = self.in_grp as u32 * 8;
        let used = (inp.len() * 8).div_ceil(self.bits as usize);
        let mask = (1u64 << self.bits) - 1;
        for k in 0..self.out_grp {
            if k < used {
                let shift = total_bits - self.bits * (k as u32 + 1);
                out.push(self.alpha[((v >> shift) & mask) as usize]);
            } else {
                out.push(b'=');
            }
        }
    }

    fn table(&self) -> [u8; 256] {
        let mut t = [0xFFu8; 256];
        for (i, &c) in self.alpha.iter().enumerate() {
            t[c as usize] = i as u8;
        }
        t
    }
}

/// Two base64 characters for every 12 bits.
static B64_PAIRS: [[u8; 2]; 4096] = {
    let mut t = [[0; 2]; 4096];
    let mut i = 0;
    while i < 4096 {
        t[i] = [B64.alpha[i >> 6], B64.alpha[i & 63]];
        i += 1;
    }
    t
};

/// The 24 bytes from `p` + 4 on as 32 characters at `o`.
///
/// # Safety
/// 32 bytes can be read at `p`, and written at `o`.
#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
#[inline(always)]
unsafe fn b64_wide(p: *const u8, o: *mut u8) {
    use std::arch::x86_64::*;
    // SAFETY: AVX2 is there; the rest is the caller's.
    unsafe {
        // Each group of three as b a c b, for the shifts by multiplication.
        let order = _mm256_setr_epi8(5, 4, 6, 5, 8, 7, 9, 8, 11, 10, 12, 11, 14, 13, 15, 14, 1, 0, 2, 1, 4, 3, 5, 4, 7, 6, 8, 7, 10, 9, 11, 10);
        // From a value to its letter: what to add, by kind.
        let add = _mm256_broadcastsi128_si256(_mm_setr_epi8(65, 71, -4, -4, -4, -4, -4, -4, -4, -4, -4, -4, -19, -16, 0, 0));
        let v = _mm256_shuffle_epi8(_mm256_loadu_si256(p as *const __m256i), order);
        let hi = _mm256_mulhi_epu16(_mm256_and_si256(v, _mm256_set1_epi32(0x0fc0_fc00)), _mm256_set1_epi32(0x0400_0040));
        let lo = _mm256_mullo_epi16(_mm256_and_si256(v, _mm256_set1_epi32(0x003f_03f0)), _mm256_set1_epi32(0x0100_0010));
        let six = _mm256_or_si256(hi, lo);
        let kind = _mm256_sub_epi8(_mm256_subs_epu8(six, _mm256_set1_epi8(51)), _mm256_cmpgt_epi8(six, _mm256_set1_epi8(25)));
        _mm256_storeu_si256(o as *mut __m256i, _mm256_add_epi8(six, _mm256_shuffle_epi8(add, kind)));
    }
}

/// Whole lines of `line` bytes, a multiple of 3, with their newlines; how many
/// bytes were done. The first four bytes of `inp` are left out: every step
/// reads four bytes before its own. (`line` 0: no lines.)
#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
fn b64_encode_wide(inp: &[u8], line: usize, out: &mut Vec<u8>) -> usize {
    let whole = if line == 0 { 24 } else { line };
    // The last step of a line does too much, which the next line overwrites.
    let steps = whole.div_ceil(24);
    let mut at = 4;
    let (chars, end) = (whole / 3 * 4, usize::from(line > 0));
    out.reserve(inp.len() / whole * (chars + end) + steps * 32 + 32);
    while at + steps * 24 + 4 <= inp.len() && out.capacity() - out.len() > steps * 32 {
        // SAFETY: the loop's condition: the last step reads up to
        // at + steps * 24 + 4 and writes 32 bytes, for which there is room.
        unsafe {
            let o = out.as_mut_ptr().add(out.len());
            for i in 0..steps {
                b64_wide(inp.as_ptr().add(at - 4 + i * 24), o.add(i * 32));
            }
            if line > 0 {
                *o.add(chars) = b'\n';
            }
            out.set_len(out.len() + chars + end);
        }
        at += whole;
    }
    at - 4
}

/// 32 characters at a time while all are base64's, as far as `out` has room;
/// how many were read.
#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
fn b64_decode_wide(inp: &[u8], out: &mut Vec<u8>) -> usize {
    use std::arch::x86_64::*;
    let mut done = 0;
    // SAFETY: AVX2 is there; the loop's condition keeps reads within `inp` and
    // writes within the room of `out`, whose length counts what was written.
    unsafe {
        let lut = |a: __m128i| _mm256_broadcastsi128_si256(a);
        // A character is wrong if its two halves have a bit in common here.
        let low = lut(_mm_setr_epi8(0x15, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x13, 0x1a, 0x1b, 0x1b, 0x1b, 0x1a));
        let high = lut(_mm_setr_epi8(0x10, 0x10, 0x01, 0x02, 0x04, 0x08, 0x04, 0x08, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10));
        let add = lut(_mm_setr_epi8(0, 16, 19, 4, -65, -65, -71, -71, 0, 0, 0, 0, 0, 0, 0, 0));
        let bytes = lut(_mm_setr_epi8(2, 1, 0, 6, 5, 4, 10, 9, 8, 14, 13, 12, -1, -1, -1, -1));
        let slash = _mm256_set1_epi8(b'/' as i8);
        while done + 32 <= inp.len() && out.capacity() - out.len() >= 32 {
            let v = _mm256_loadu_si256(inp.as_ptr().add(done) as *const __m256i);
            let upper = _mm256_and_si256(_mm256_srli_epi32(v, 4), slash);
            let (a, b) = (_mm256_shuffle_epi8(low, _mm256_and_si256(v, slash)), _mm256_shuffle_epi8(high, upper));
            if _mm256_testz_si256(a, b) == 0 {
                break;
            }
            let six = _mm256_add_epi8(v, _mm256_shuffle_epi8(add, _mm256_add_epi8(_mm256_cmpeq_epi8(v, slash), upper)));
            let twelve = _mm256_maddubs_epi16(six, _mm256_set1_epi32(0x0140_0140));
            let whole = _mm256_shuffle_epi8(_mm256_madd_epi16(twelve, _mm256_set1_epi32(0x0001_1000)), bytes);
            let whole = _mm256_permutevar8x32_epi32(whole, _mm256_setr_epi32(0, 1, 2, 4, 5, 6, -1, -1));
            _mm256_storeu_si256(out.as_mut_ptr().add(out.len()) as *mut __m256i, whole);
            out.set_len(out.len() + 24);
            done += 32;
        }
    }
    done
}

/// Whole groups of three bytes.
fn b64_groups(inp: &[u8], out: &mut Vec<u8>) {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    if inp.len() > 100 {
        b64_groups(&inp[..6], out);
        let n = 6 + b64_encode_wide(&inp[2..], 0, out);
        return b64_groups(&inp[n..], out);
    }
    let at = out.len();
    out.resize(at + inp.len() / 3 * 4, 0);
    let out = &mut out[at..];
    let (mut a, mut b) = (inp.chunks_exact(6), out.chunks_exact_mut(8));
    for (g, o) in (&mut a).zip(&mut b) {
        let v = u64::from_be_bytes([0, 0, g[0], g[1], g[2], g[3], g[4], g[5]]) as usize;
        o[..2].copy_from_slice(&B64_PAIRS[v >> 36]);
        o[2..4].copy_from_slice(&B64_PAIRS[v >> 24 & 4095]);
        o[4..6].copy_from_slice(&B64_PAIRS[v >> 12 & 4095]);
        o[6..].copy_from_slice(&B64_PAIRS[v & 4095]);
    }
    if let (&[x, y, z], o) = (a.remainder(), b.into_remainder()) {
        let v = (x as usize) << 16 | (y as usize) << 8 | z as usize;
        o[..2].copy_from_slice(&B64_PAIRS[v >> 12]);
        o[2..].copy_from_slice(&B64_PAIRS[v & 4095]);
    }
}

fn codec_encode(c: &Codec, src: &mut (dyn Read + Send), out: &mut dyn Write, wrap: usize) -> Result<(), Fail> {
    let mut col = 0usize;
    // Encode whole groups, or at the end what is left.
    let mut encode = |data: &[u8], out: &mut dyn Write| -> io::Result<()> {
        let mut enc: Vec<u8> = Vec::with_capacity(data.len() / c.in_grp * c.out_grp * 78 / 76 + 100);
        let mut data = data;
        if c.bits == 6 && wrap > 0 && wrap % 4 == 0 && col == 0 {
            // Whole lines.
            let line = wrap / 4 * 3;
            #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
            if data.len() > 2 * line {
                // The first one is left to the others' way: before a line,
                // four bytes are read.
                b64_groups(&data[..line], &mut enc);
                enc.push(b'\n');
                let from = line.saturating_sub(4);
                if line >= 4 {
                    data = &data[line + b64_encode_wide(&data[from..], line, &mut enc)..];
                } else {
                    data = &data[line..];
                }
            }
            let lines = data.chunks_exact(line);
            let rest = lines.remainder();
            for l in lines {
                b64_groups(l, &mut enc);
                enc.push(b'\n');
            }
            data = rest;
        }
        let mut chars = Vec::with_capacity(data.len() / c.in_grp * c.out_grp + c.out_grp);
        let whole = if c.bits == 6 { data.len() / 3 * 3 } else { 0 };
        b64_groups(&data[..whole], &mut chars);
        for g in data[whole..].chunks(c.in_grp) {
            c.encode_group(g, &mut chars);
        }
        if wrap == 0 {
            enc.extend_from_slice(&chars);
        } else {
            let mut s = &chars[..];
            while !s.is_empty() {
                let take = (wrap - col).min(s.len());
                enc.extend_from_slice(&s[..take]);
                col += take;
                s = &s[take..];
                if col == wrap {
                    enc.push(b'\n');
                    col = 0;
                }
            }
        }
        out.write_all(&enc)
    };
    // Lines (or groups) that aren't whole wait for the next piece.
    let unit = if c.bits == 6 && wrap % 4 == 0 && (1..1 << 16).contains(&wrap) { wrap / 4 * 3 } else { c.in_grp };
    let mut left: Vec<u8> = Vec::new();
    let r = qcore::stream::pieces(src, &mut |b| {
        let mut b = b;
        if !left.is_empty() {
            let n = b.len().min(unit - left.len());
            left.extend_from_slice(&b[..n]);
            b = &b[n..];
            if left.len() < unit {
                return Ok(());
            }
            encode(&left, out).map_err(Error::Write)?;
            left.clear();
        }
        let n = b.len() / unit * unit;
        if n > 0 {
            encode(&b[..n], out).map_err(Error::Write)?;
        }
        left.extend_from_slice(&b[n..]);
        Ok(())
    });
    r.map_err(Fail::from)?;
    encode(&left, out).map_err(Fail::W)?;
    if wrap > 0 && col > 0 {
        out.write_all(b"\n").map_err(Fail::W)?;
    }
    Ok(())
}

fn codec_decode(c: &Codec, src: &mut dyn Read, out: &mut dyn Write, ignore_garbage: bool) -> Result<(), Fail> {
    let table = c.table();
    let mut buf = vec![0u8; BUF];
    let mut grp: u64 = 0;
    let mut ng = 0usize; // chars in current group
    let mut pad = 0usize; // '=' seen in current group
    let mut dec: Vec<u8> = Vec::with_capacity(BUF);
    let flush_group = |grp: u64, nchars: usize, dec: &mut Vec<u8>| -> bool {
        // Number of whole bytes encoded by nchars characters.
        let nbytes = nchars * c.bits as usize / 8;
        if nbytes == 0 {
            return nchars == 0;
        }
        let total_bits = c.out_grp as u32 * c.bits;
        let v = grp << (c.bits * (c.out_grp - nchars) as u32);
        for k in 0..nbytes {
            dec.push((v >> (total_bits - 8 * (k as u32 + 1))) as u8);
        }
        true
    };
    loop {
        if qcore::interrupted() {
            return Err(Fail::Int);
        }
        let n = read_some(src, &mut buf).map_err(Fail::R)?;
        if n == 0 {
            break;
        }
        dec.clear();
        let mut at = 0;
        while at < n {
            // Whole groups of base64.
            if c.bits == 6 && ng == 0 && pad == 0 {
                #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
                {
                    at += b64_decode_wide(&buf[at..n], &mut dec);
                }
                while let Some(&[p, q, r, s]) = buf[at..n].first_chunk::<4>() {
                    let (p, q, r, s) = (table[p as usize], table[q as usize], table[r as usize], table[s as usize]);
                    if p | q | r | s > 63 {
                        break;
                    }
                    let v = (p as u32) << 18 | (q as u32) << 12 | (r as u32) << 6 | s as u32;
                    dec.extend_from_slice(&v.to_be_bytes()[1..]);
                    at += 4;
                }
                if at == n {
                    break;
                }
            }
            let b = buf[at];
            at += 1;
            if b == b'\n' || b == b'\r' {
                continue;
            }
            if b == b'=' {
                if ng == 0 && pad == 0 {
                    if ignore_garbage {
                        continue;
                    }
                    out.write_all(&dec).map_err(Fail::W)?;
                    return Err(Fail::Invalid);
                }
                pad += 1;
                if ng + pad == c.out_grp {
                    if !flush_group(grp, ng, &mut dec) {
                        out.write_all(&dec).map_err(Fail::W)?;
                        return Err(Fail::Invalid);
                    }
                    grp = 0;
                    ng = 0;
                    pad = 0;
                }
                continue;
            }
            let v = table[b as usize];
            if v == 0xFF || pad > 0 {
                if ignore_garbage && v == 0xFF {
                    continue;
                }
                out.write_all(&dec).map_err(Fail::W)?;
                return Err(Fail::Invalid);
            }
            grp = (grp << c.bits) | v as u64;
            ng += 1;
            if ng == c.out_grp {
                flush_group(grp, ng, &mut dec);
                grp = 0;
                ng = 0;
            }
        }
        out.write_all(&dec).map_err(Fail::W)?;
    }
    if ng > 0 || pad > 0 {
        dec.clear();
        flush_group(grp, ng, &mut dec);
        out.write_all(&dec).map_err(Fail::W)?;
        return Err(Fail::Invalid);
    }
    Ok(())
}

fn codec_main(args: &[String], ctx: &mut Ctx, c: &Codec) -> i32 {
    const LONG: &[LongOpt] = &[lo("decode", No, 'd'), lo("ignore-garbage", No, 'i'), lo("wrap", Req, 'w')];
    let prog = c.name;
    let mut decode = false;
    let mut ign = false;
    let mut wrap = 76usize;
    let mut g = Getopt::new(args, "diw:", LONG);
    while let Some(r) = g.next() {
        match r {
            Err(e) => {
                usage_err(ctx.stderr, prog, e);
                return 1;
            }
            Ok((ch, v)) => match ch {
                'd' => decode = true,
                'i' => ign = true,
                'w' => {
                    let s = v.unwrap_or_default();
                    match s.parse::<usize>() {
                        Ok(n) => wrap = n,
                        Err(_) => {
                            err(ctx.stderr, prog, format!("invalid wrap size: {}", squote(&s)));
                            return 1;
                        }
                    }
                }
                HELP => {
                    let u = format!(
                        "Usage: {prog} [OPTION]... [FILE]\n{} encode or decode FILE, or standard input, to standard output.\n\n  -d, --decode          decode data\n  -i, --ignore-garbage  when decoding, ignore non-alphabet characters\n  -w, --wrap=COLS       wrap encoded lines after COLS character (default 76).\n                          Use 0 to disable line wrapping\n",
                        if c.bits == 6 { "Base64" } else { "Base32" }
                    );
                    return help(ctx.stdout, &u);
                }
                VERSION_OPT => return version(ctx.stdout, prog),
                _ => {}
            },
        }
    }
    let ops = g.operands();
    if ops.len() > 1 {
        usage_err(ctx.stderr, prog, format!("extra operand {}", squote(&ops[1])));
        return 1;
    }
    let name = ops.first().cloned().unwrap_or_else(|| "-".into());
    let size = ctx.out_buffer(BUF);
    let mut src = match open_in(&mut *ctx.stdin, ctx.cwd, &name) {
        Ok(s) => s,
        Err(e) => {
            file_err(ctx.stderr, prog, &name, &e);
            return 1;
        }
    };
    let mut out = BufWriter::with_capacity(size, &mut *ctx.stdout);
    let r = if decode { codec_decode(c, &mut src, &mut out, ign) } else { codec_encode(c, &mut src, &mut out, wrap) };
    let fl = out.flush();
    match r {
        Ok(()) => match fl {
            Ok(()) => 0,
            Err(e) => write_failed(ctx.stderr, prog, &e),
        },
        Err(Fail::R(e)) => {
            file_err(ctx.stderr, prog, &name, &e);
            1
        }
        Err(Fail::W(e)) => write_failed(ctx.stderr, prog, &e),
        Err(Fail::Int) => 130,
        Err(Fail::Invalid) => {
            err(ctx.stderr, prog, "invalid input");
            1
        }
    }
}

pub fn base64(args: &[String], ctx: &mut Ctx) -> i32 {
    codec_main(args, ctx, &B64)
}

pub fn base32(args: &[String], ctx: &mut Ctx) -> i32 {
    codec_main(args, ctx, &B32)
}

// ===========================================================================
// Shared dump driver
// ===========================================================================

/// A streaming formatter fed with consecutive input bytes.
trait Sink {
    fn feed(&mut self, data: &[u8], out: &mut dyn Write) -> io::Result<()>;
    fn finish(&mut self, out: &mut dyn Write) -> io::Result<()>;
}

/// Feed all inputs (concatenated) through `sink`, honouring skip/limit.
fn drive(prog: &str, files: &[String], ctx: &mut Ctx, mut skip: u64, mut limit: Option<u64>, sink: &mut dyn Sink) -> i32 {
    let mut files = files.to_vec();
    if files.is_empty() {
        files.push("-".into());
    }
    let mut status = 0;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    let mut buf = vec![0u8; BUF];
    'files: for f in &files {
        if limit == Some(0) {
            break;
        }
        let mut src = match open_in(&mut *ctx.stdin, ctx.cwd, f) {
            Ok(s) => s,
            Err(e) => {
                file_err(ctx.stderr, prog, f, &e);
                status = 1;
                continue;
            }
        };
        if skip > 0 {
            if let Input::File(fh) = &mut src {
                if let Ok(m) = fh.metadata() {
                    if m.is_file() {
                        let s = skip.min(m.len());
                        if fh.seek(SeekFrom::Start(s)).is_ok() {
                            skip -= s;
                        }
                    }
                }
            }
        }
        loop {
            if qcore::interrupted() {
                let _ = out.flush();
                return 130;
            }
            let want = match limit {
                Some(l) => (l + skip).min(buf.len() as u64) as usize,
                None => buf.len(),
            };
            if want == 0 {
                break 'files;
            }
            let n = match read_some(&mut src, &mut buf[..want]) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    file_err(ctx.stderr, prog, f, &e);
                    status = 1;
                    break;
                }
            };
            let mut d = &buf[..n];
            if skip > 0 {
                let s = (skip as usize).min(d.len());
                skip -= s as u64;
                d = &d[s..];
            }
            if let Some(l) = limit.as_mut() {
                let take = (*l as usize).min(d.len());
                d = &d[..take];
                *l -= take as u64;
            }
            if !d.is_empty() {
                if let Err(e) = sink.feed(d, &mut out) {
                    return write_failed(ctx.stderr, prog, &e);
                }
            }
            if limit == Some(0) {
                break 'files;
            }
        }
    }
    if skip > 0 {
        let _ = out.flush();
        err(ctx.stderr, prog, "cannot skip past end of combined input");
        return 1;
    }
    if let Err(e) = sink.finish(&mut out).and_then(|_| out.flush()) {
        return write_failed(ctx.stderr, prog, &e);
    }
    status
}

// ===========================================================================
// od
// ===========================================================================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Named,
    Char,
    Signed,
    Unsigned,
    Octal,
    Hex,
    Float,
}

#[derive(Clone, Debug)]
struct Spec {
    kind: Kind,
    size: usize,
    width: usize,
    z: bool,
    pad: usize,
}

fn spec_width(kind: Kind, size: usize) -> usize {
    match (kind, size) {
        (Kind::Named | Kind::Char, _) => 3,
        (Kind::Signed, 1) => 4,
        (Kind::Signed, 2) => 6,
        (Kind::Signed, 4) => 11,
        (Kind::Signed, _) => 20,
        (Kind::Unsigned, 1) => 3,
        (Kind::Unsigned, 2) => 5,
        (Kind::Unsigned, 4) => 10,
        (Kind::Unsigned, _) => 20,
        (Kind::Octal, 1) => 3,
        (Kind::Octal, 2) => 6,
        (Kind::Octal, 4) => 11,
        (Kind::Octal, _) => 22,
        (Kind::Hex, s) => 2 * s,
        (Kind::Float, 4) => 15,
        (Kind::Float, _) => 24,
    }
}

/// Parse a `-t` TYPE string (possibly several concatenated types).
fn parse_types(s: &str) -> Result<Vec<Spec>, String> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut v = Vec::new();
    let bad = || format!("invalid type string {}", squote(s));
    while i < b.len() {
        let kind = match b[i] {
            b'a' => Kind::Named,
            b'c' => Kind::Char,
            b'd' => Kind::Signed,
            b'u' => Kind::Unsigned,
            b'o' => Kind::Octal,
            b'x' => Kind::Hex,
            b'f' => Kind::Float,
            _ => return Err(bad()),
        };
        i += 1;
        let mut size = match kind {
            Kind::Named | Kind::Char => 1,
            Kind::Float => 8,
            _ => 4,
        };
        if matches!(kind, Kind::Signed | Kind::Unsigned | Kind::Octal | Kind::Hex | Kind::Float) && i < b.len() {
            let c = b[i];
            if c.is_ascii_digit() {
                let st = i;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                size = s[st..i].parse().map_err(|_| bad())?;
            } else {
                let named = match (kind, c) {
                    (Kind::Float, b'F') => Some(4),
                    (Kind::Float, b'D') => Some(8),
                    (Kind::Float, b'L') => Some(8),
                    (Kind::Float, _) => None,
                    (_, b'C') => Some(1),
                    (_, b'S') => Some(2),
                    (_, b'I') => Some(4),
                    (_, b'L') => Some(8),
                    _ => None,
                };
                if let Some(n) = named {
                    size = n;
                    i += 1;
                }
            }
        }
        let ok = match kind {
            Kind::Float => size == 4 || size == 8,
            Kind::Named | Kind::Char => true,
            _ => matches!(size, 1 | 2 | 4 | 8),
        };
        if !ok {
            return Err(format!("invalid type string {};\nthis system doesn't provide a {size}-byte {} type", squote(s), if kind == Kind::Float { "floating point" } else { "integral" }));
        }
        let mut z = false;
        if i < b.len() && b[i] == b'z' {
            z = true;
            i += 1;
        }
        v.push(Spec { kind, size, width: spec_width(kind, size), z, pad: 0 });
    }
    if v.is_empty() {
        return Err(bad());
    }
    Ok(v)
}

/// C `%.{prec}g` formatting.
pub(crate) fn fmt_g(x: f64, prec: usize) -> String {
    if x.is_nan() {
        return if x.is_sign_negative() { "-nan".into() } else { "nan".into() };
    }
    if x.is_infinite() {
        return if x < 0.0 { "-inf".into() } else { "inf".into() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let prec = prec.max(1);
    let e = format!("{:.*e}", prec - 1, x);
    let (mant, exp) = e.split_once('e').unwrap_or((&e, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let strip = |s: &str| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s.to_string()
        }
    };
    if exp < -4 || exp >= prec as i32 {
        let m = strip(mant);
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{m}e{sign}{:02}", exp.abs())
    } else {
        let decimals = (prec as i32 - 1 - exp).max(0) as usize;
        strip(&format!("{x:.decimals$}"))
    }
}

fn fmt_f32(x: f32) -> String {
    let start = if x != 0.0 && x.abs() < f32::MIN_POSITIVE { 1 } else { 6 };
    for p in start..=9 {
        let s = fmt_g(x as f64, p);
        if s.parse::<f32>().map(|y| y == x || (y.is_nan() && x.is_nan())).unwrap_or(false) {
            return s;
        }
    }
    fmt_g(x as f64, 9)
}

fn fmt_f64(x: f64) -> String {
    let start = if x != 0.0 && x.abs() < f64::MIN_POSITIVE { 1 } else { 15 };
    for p in start..=17 {
        let s = fmt_g(x, p);
        if s.parse::<f64>().map(|y| y == x || (y.is_nan() && x.is_nan())).unwrap_or(false) {
            return s;
        }
    }
    fmt_g(x, 17)
}

const NAMED: [&str; 33] = [
    "nul", "soh", "stx", "etx", "eot", "enq", "ack", "bel", "bs", "ht", "nl", "vt", "ff", "cr", "so", "si", "dle", "dc1", "dc2",
    "dc3", "dc4", "nak", "syn", "etb", "can", "em", "sub", "esc", "fs", "gs", "rs", "us", "sp",
];

struct Od {
    specs: Vec<Spec>,
    bpl: usize,
    addr_base: Option<u32>,
    addr_width: usize,
    verbose: bool,
    big_endian: bool,
    block: Vec<u8>,
    offset: u64,
    prev: Option<Vec<u8>>,
    in_dup: bool,
    line: String,
}

impl Od {
    fn fmt_addr(&self, a: u64, s: &mut String) {
        match self.addr_base {
            Some(8) => s.push_str(&format!("{a:07o}")),
            Some(10) => s.push_str(&format!("{a:07}")),
            Some(16) => s.push_str(&format!("{a:06x}")),
            _ => {}
        }
    }

    fn value(&self, d: &[u8], size: usize) -> u64 {
        let mut v: u64 = 0;
        if self.big_endian {
            for &b in &d[..size] {
                v = (v << 8) | b as u64;
            }
        } else {
            for &b in d[..size].iter().rev() {
                v = (v << 8) | b as u64;
            }
        }
        v
    }

    fn field(&self, spec: &Spec, d: &[u8]) -> String {
        let v = self.value(d, spec.size);
        match spec.kind {
            Kind::Octal => format!("{:0w$o}", v, w = spec.width),
            Kind::Hex => format!("{:0w$x}", v, w = spec.width),
            Kind::Unsigned => v.to_string(),
            Kind::Signed => {
                let bits = spec.size * 8;
                let sv = if bits == 64 { v as i64 } else { ((v << (64 - bits)) as i64) >> (64 - bits) };
                sv.to_string()
            }
            Kind::Float => {
                if spec.size == 4 {
                    fmt_f32(f32::from_bits(v as u32))
                } else {
                    fmt_f64(f64::from_bits(v))
                }
            }
            Kind::Char => {
                let b = d[0];
                match b {
                    0 => "\\0".into(),
                    7 => "\\a".into(),
                    8 => "\\b".into(),
                    9 => "\\t".into(),
                    10 => "\\n".into(),
                    11 => "\\v".into(),
                    12 => "\\f".into(),
                    13 => "\\r".into(),
                    32..=126 => (b as char).to_string(),
                    _ => format!("{b:03o}"),
                }
            }
            Kind::Named => {
                let b = d[0] & 0x7f;
                match b {
                    0..=32 => NAMED[b as usize].into(),
                    127 => "del".into(),
                    _ => (b as char).to_string(),
                }
            }
        }
    }

    /// Print one block (n valid bytes; block zero-padded to bpl).
    fn print_block(&mut self, data: &[u8], out: &mut dyn Write) -> io::Result<()> {
        let n = data.len();
        let mut blk = data.to_vec();
        blk.resize(self.bpl, 0);
        let mut s = std::mem::take(&mut self.line);
        for (si, spec) in self.specs.iter().enumerate() {
            s.clear();
            if si == 0 {
                self.fmt_addr(self.offset, &mut s);
            } else if self.addr_base.is_some() {
                s.extend(std::iter::repeat_n(' ', self.addr_width));
            }
            let fields = self.bpl / spec.size;
            let blank = (self.bpl - n) / spec.size;
            let mut pad_rem = spec.pad;
            let mut i = fields;
            while i > blank {
                let next_pad = spec.pad * (i - 1) / fields;
                let w = pad_rem - next_pad + spec.width;
                let idx = fields - i;
                let f = self.field(spec, &blk[idx * spec.size..]);
                for _ in f.len()..w {
                    s.push(' ');
                }
                s.push_str(&f);
                pad_rem = next_pad;
                i -= 1;
            }
            if spec.z {
                let padw = spec.width * blank + spec.pad * blank / fields;
                s.extend(std::iter::repeat_n(' ', padw));
                s.push_str("  >");
                for &b in data {
                    s.push(if (32..127).contains(&b) { b as char } else { '.' });
                }
                s.push('<');
            }
            s.push('\n');
            out.write_all(s.as_bytes())?;
        }
        self.line = s;
        Ok(())
    }

    fn line_full(&mut self, blk: &[u8], out: &mut dyn Write) -> io::Result<()> {
        if !self.verbose && self.prev.as_deref() == Some(blk) {
            if !self.in_dup {
                out.write_all(b"*\n")?;
                self.in_dup = true;
            }
        } else {
            self.in_dup = false;
            self.print_block(blk, out)?;
            let prev = self.prev.get_or_insert_default();
            prev.clear();
            prev.extend_from_slice(blk);
        }
        self.offset += self.bpl as u64;
        Ok(())
    }
}

impl Sink for Od {
    fn feed(&mut self, data: &[u8], out: &mut dyn Write) -> io::Result<()> {
        let mut left = std::mem::take(&mut self.block);
        in_lines(&mut left, data, self.bpl, |blk| self.line_full(blk, out))?;
        self.block = left;
        Ok(())
    }
    fn finish(&mut self, out: &mut dyn Write) -> io::Result<()> {
        if !self.block.is_empty() {
            let blk = std::mem::take(&mut self.block);
            self.print_block(&blk, out)?;
            self.offset += blk.len() as u64;
        }
        if self.addr_base.is_some() {
            let mut s = String::new();
            self.fmt_addr(self.offset, &mut s);
            s.push('\n');
            out.write_all(s.as_bytes())?;
        }
        Ok(())
    }
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 { a } else { gcd(b, a % b) }
}

const OD_USAGE: &str = "Usage: od [OPTION]... [FILE]...
Write an unambiguous representation, octal bytes by default,
of FILE to standard output.

  -A, --address-radix=RADIX   output format for file offsets; RADIX is one
                                of [doxn], for Decimal, Octal, Hex or None
      --endian={big|little}   swap input bytes according the specified order
  -j, --skip-bytes=BYTES      skip BYTES input bytes first
  -N, --read-bytes=BYTES      limit dump to BYTES input bytes
  -S BYTES, --strings[=BYTES]  (not supported)
  -t, --format=TYPE           select output format or formats
  -v, --output-duplicates     do not use * to mark line suppression
  -w[BYTES], --width[=BYTES]  output BYTES bytes per output line;
                                32 is implied when BYTES is not specified

Traditional format specifications may be intermixed; they accumulate:
  -a   same as -t a,  select named characters, ignoring high-order bit
  -b   same as -t o1, select octal bytes
  -c   same as -t c,  select printable characters or backslash escapes
  -d   same as -t u2, select unsigned decimal 2-byte units
  -f   same as -t fF, select floats
  -i   same as -t dI, select decimal ints
  -l   same as -t dL, select decimal longs
  -o   same as -t o2, select octal 2-byte units
  -s   same as -t d2, select decimal 2-byte units
  -x   same as -t x2, select hexadecimal 2-byte units
";

pub fn od(args: &[String], ctx: &mut Ctx) -> i32 {
    const ENDIAN: char = '\u{E001}';
    const TRAD: char = '\u{E002}';
    const LONG: &[LongOpt] = &[
        lo("address-radix", Req, 'A'),
        lo("endian", Req, ENDIAN),
        lo("skip-bytes", Req, 'j'),
        lo("read-bytes", Req, 'N'),
        lo("format", Req, 't'),
        lo("output-duplicates", No, 'v'),
        lo("width", Opt, 'w'),
        lo("strings", Opt, 'S'),
        lo("traditional", No, TRAD),
    ];
    let mut specs: Vec<Spec> = Vec::new();
    let mut addr_base = Some(8u32);
    let mut skip = 0u64;
    let mut limit = None;
    let mut verbose = false;
    let mut width: Option<usize> = None;
    let mut big = false;
    let mut g = Getopt::new(args, "A:j:N:t:vw::S:abcdDefFhHiIlLoOsxX", LONG);
    while let Some(r) = g.next() {
        let (c, v) = match r {
            Err(e) => {
                usage_err(ctx.stderr, "od", e);
                return 1;
            }
            Ok(x) => x,
        };
        let trad = match c {
            'a' => Some("a"),
            'b' => Some("o1"),
            'c' => Some("c"),
            'd' => Some("u2"),
            'D' => Some("u4"),
            'e' | 'F' => Some("fD"),
            'f' => Some("fF"),
            'h' | 'x' => Some("x2"),
            'H' | 'X' => Some("x4"),
            'i' => Some("dI"),
            'I' | 'L' | 'l' => Some("dL"),
            'o' => Some("o2"),
            'O' => Some("o4"),
            's' => Some("d2"),
            _ => None,
        };
        if let Some(t) = trad {
            if let Ok(mut s) = parse_types(t) {
                specs.append(&mut s);
            }
            continue;
        }
        let v = v.unwrap_or_default();
        match c {
            'A' => {
                addr_base = match v.as_str() {
                    "d" => Some(10),
                    "o" => Some(8),
                    "x" => Some(16),
                    "n" => None,
                    _ => {
                        err(ctx.stderr, "od", format!("invalid output address radix '{v}'; it must be one character from [doxn]"));
                        return 1;
                    }
                }
            }
            'j' | 'N' => match parse_size(&v) {
                Some(n) => {
                    if c == 'j' {
                        skip = n
                    } else {
                        limit = Some(n)
                    }
                }
                None => {
                    err(ctx.stderr, "od", format!("invalid {} argument {}", if c == 'j' { "skip" } else { "limit" }, squote(&v)));
                    return 1;
                }
            },
            't' => match parse_types(&v) {
                Ok(mut s) => specs.append(&mut s),
                Err(e) => {
                    err(ctx.stderr, "od", e);
                    return 1;
                }
            },
            'v' => verbose = true,
            'w' => {
                if v.is_empty() {
                    width = Some(32);
                } else {
                    match v.parse::<usize>() {
                        Ok(n) if n > 0 => width = Some(n),
                        _ => {
                            err(ctx.stderr, "od", format!("invalid -w argument {}", squote(&v)));
                            return 1;
                        }
                    }
                }
            }
            'S' => {
                err(ctx.stderr, "od", "-S/--strings is not supported; use strings");
                return 1;
            }
            ENDIAN => match v.as_str() {
                "big" => big = true,
                "little" => big = false,
                _ => {
                    err(ctx.stderr, "od", format!("invalid argument {} for '--endian'", squote(&v)));
                    return 1;
                }
            },
            TRAD => {}
            HELP => return help(ctx.stdout, OD_USAGE),
            VERSION_OPT => return version(ctx.stdout, "od"),
            _ => {}
        }
    }
    let mut files = g.operands();
    // Traditional `od FILE +OFFSET` offset operand.
    if files.len() == 2 && files[1].starts_with('+') {
        let o = files[1][1..].trim_end_matches('.');
        let parsed = if files[1].ends_with('.') { o.parse::<u64>().ok() } else { u64::from_str_radix(o, 8).ok() };
        if let Some(n) = parsed {
            skip = n;
            files.pop();
        }
    }
    if specs.is_empty() {
        specs = parse_types("o2").unwrap_or_default();
    }
    let lcm = specs.iter().fold(1usize, |l, s| l / gcd(l, s.size) * s.size);
    let mut bpl = width.unwrap_or(16);
    if bpl % lcm != 0 {
        err(ctx.stderr, "od", format!("warning: invalid width {bpl}; using {lcm} instead"));
        bpl = lcm;
    }
    let wpb = specs.iter().map(|s| (s.width + 1) * (bpl / s.size)).max().unwrap_or(0);
    for s in specs.iter_mut() {
        s.pad = wpb - s.width * (bpl / s.size);
    }
    let addr_width = match addr_base {
        Some(16) => 6,
        Some(_) => 7,
        None => 0,
    };
    let mut sink = Od {
        specs,
        bpl,
        addr_base,
        addr_width,
        verbose,
        big_endian: big,
        block: Vec::new(),
        offset: skip,
        prev: None,
        in_dup: false,
        line: String::new(),
    };
    drive("od", &files, ctx, skip, limit, &mut sink)
}

// ===========================================================================
// hexdump
// ===========================================================================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HdFmt {
    Default,
    Canonical,
    OctalBytes,
    Chars,
    Dec2,
    Oct2,
    Hex2,
}

/// Hex digits, two per byte. (`format!` for each byte took most of the
/// time of a dump.)
fn push_hex(s: &mut String, bytes: &[u8], upper: bool) {
    let digits: &[u8; 16] = if upper { b"0123456789ABCDEF" } else { b"0123456789abcdef" };
    for b in bytes {
        s.push(digits[usize::from(b >> 4)] as char);
        s.push(digits[usize::from(b & 15)] as char);
    }
}

/// Hand `data`, after what was left over last time, to `line` in pieces of
/// `size` bytes; what remains stays in `left`.
fn in_lines(left: &mut Vec<u8>, data: &[u8], size: usize, mut line: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
    let mut buf = std::mem::take(left);
    buf.extend_from_slice(data);
    let mut lines = buf.chunks_exact(size);
    (&mut lines).try_for_each(&mut line)?;
    *left = lines.remainder().to_vec();
    Ok(())
}

struct Hexdump {
    fmts: Vec<HdFmt>,
    verbose: bool,
    block: Vec<u8>,
    offset: u64,
    total: u64,
    prev: Option<Vec<u8>>,
    in_dup: bool,
}

fn hd_char(b: u8) -> String {
    match b {
        0 => "\\0".into(),
        7 => "\\a".into(),
        8 => "\\b".into(),
        9 => "\\t".into(),
        10 => "\\n".into(),
        11 => "\\v".into(),
        12 => "\\f".into(),
        13 => "\\r".into(),
        32..=126 => (b as char).to_string(),
        _ => format!("{b:03o}"),
    }
}

impl Hexdump {
    fn print_block(&self, d: &[u8], out: &mut dyn Write) -> io::Result<()> {
        let mut s = String::with_capacity(96);
        for f in &self.fmts {
            s.clear();
            match f {
                HdFmt::Canonical => {
                    s.push_str(&format!("{:08x}  ", self.offset));
                    for i in 0..16 {
                        match d.get(i) {
                            Some(&b) => {
                                push_hex(&mut s, &[b], false);
                                s.push(' ');
                            }
                            None => s.push_str("   "),
                        }
                        if i == 7 {
                            s.push(' ');
                        }
                    }
                    s.push_str(" |");
                    for &b in d {
                        s.push(if (32..127).contains(&b) { b as char } else { '.' });
                    }
                    s.push('|');
                }
                HdFmt::OctalBytes | HdFmt::Chars => {
                    s.push_str(&format!("{:07x}", self.offset));
                    for &b in d {
                        if *f == HdFmt::OctalBytes {
                            s.push_str(&format!(" {b:03o}"));
                        } else {
                            s.push_str(&format!(" {:>3}", hd_char(b)));
                        }
                    }
                    // (A short last line is as wide as the others.)
                    s.extend(std::iter::repeat_n(' ', 4 * (16 - d.len())));
                }
                HdFmt::Default | HdFmt::Dec2 | HdFmt::Oct2 | HdFmt::Hex2 => {
                    s.push_str(&format!("{:07x}", self.offset));
                    for pair in d.chunks(2) {
                        let v = pair[0] as u16 | (*pair.get(1).unwrap_or(&0) as u16) << 8;
                        match f {
                            HdFmt::Default | HdFmt::Hex2 => {
                                s.push_str(if *f == HdFmt::Default { " " } else { "    " });
                                push_hex(&mut s, &v.to_be_bytes(), false);
                            }
                            HdFmt::Dec2 => s.push_str(&format!("   {v:05}")),
                            _ => s.push_str(&format!("  {v:06o}")),
                        }
                    }
                    let width = if *f == HdFmt::Default { 5 } else { 8 };
                    s.extend(std::iter::repeat_n(' ', width * (8 - d.len().div_ceil(2))));
                }
            }
            s.push('\n');
            out.write_all(s.as_bytes())?;
        }
        Ok(())
    }
}

impl Sink for Hexdump {
    fn feed(&mut self, data: &[u8], out: &mut dyn Write) -> io::Result<()> {
        self.total += data.len() as u64;
        let mut left = std::mem::take(&mut self.block);
        in_lines(&mut left, data, 16, |blk| {
            if !self.verbose && self.prev.as_deref() == Some(blk) {
                if !self.in_dup {
                    out.write_all(b"*\n")?;
                    self.in_dup = true;
                }
            } else {
                self.in_dup = false;
                self.print_block(blk, out)?;
                let prev = self.prev.get_or_insert_default();
                prev.clear();
                prev.extend_from_slice(blk);
            }
            self.offset += 16;
            Ok(())
        })?;
        self.block = left;
        Ok(())
    }
    fn finish(&mut self, out: &mut dyn Write) -> io::Result<()> {
        if !self.block.is_empty() {
            let blk = std::mem::take(&mut self.block);
            self.print_block(&blk, out)?;
            self.offset += blk.len() as u64;
        }
        if self.total > 0 {
            let s = if self.fmts.contains(&HdFmt::Canonical) {
                format!("{:08x}\n", self.offset)
            } else {
                format!("{:07x}\n", self.offset)
            };
            out.write_all(s.as_bytes())?;
        }
        Ok(())
    }
}

const HEXDUMP_USAGE: &str = "Usage: hexdump [options] <file>...
Display file contents in hexadecimal, decimal, octal, or ascii.

  -b   one-byte octal display
  -c   one-byte character display
  -C   canonical hex+ASCII display
  -d   two-byte decimal display
  -o   two-byte octal display
  -x   two-byte hexadecimal display
  -n LENGTH   interpret only length bytes of input
  -s OFFSET   skip offset bytes from the beginning
  -v          display without squeezing similar lines
";

pub fn hexdump(args: &[String], ctx: &mut Ctx) -> i32 {
    const LONG: &[LongOpt] = &[
        lo("one-byte-octal", No, 'b'),
        lo("one-byte-char", No, 'c'),
        lo("canonical", No, 'C'),
        lo("two-bytes-decimal", No, 'd'),
        lo("two-bytes-octal", No, 'o'),
        lo("two-bytes-hex", No, 'x'),
        lo("length", Req, 'n'),
        lo("skip", Req, 's'),
        lo("no-squeezing", No, 'v'),
        lo("format", Req, 'e'),
        lo("format-file", Req, 'f'),
    ];
    let mut fmts = Vec::new();
    let mut skip = 0u64;
    let mut limit = None;
    let mut verbose = false;
    let mut g = Getopt::new(args, "bcCdoxn:s:ve:f:L::", LONG);
    while let Some(r) = g.next() {
        let (c, v) = match r {
            Err(e) => {
                usage_err(ctx.stderr, "hexdump", e);
                return 1;
            }
            Ok(x) => x,
        };
        match c {
            'b' => fmts.push(HdFmt::OctalBytes),
            'c' => fmts.push(HdFmt::Chars),
            'C' => fmts.push(HdFmt::Canonical),
            'd' => fmts.push(HdFmt::Dec2),
            'o' => fmts.push(HdFmt::Oct2),
            'x' => fmts.push(HdFmt::Hex2),
            'v' => verbose = true,
            'L' => {}
            'n' | 's' => {
                let s = v.unwrap_or_default();
                match parse_size(&s) {
                    Some(n) => {
                        if c == 'n' {
                            limit = Some(n)
                        } else {
                            skip = n
                        }
                    }
                    None => {
                        err(ctx.stderr, "hexdump", format!("invalid {}: '{s}'", if c == 'n' { "length" } else { "offset" }));
                        return 1;
                    }
                }
            }
            'e' | 'f' => {
                err(ctx.stderr, "hexdump", "custom format strings (-e/-f) are not supported");
                return 1;
            }
            HELP => return help(ctx.stdout, HEXDUMP_USAGE),
            VERSION_OPT => return version(ctx.stdout, "hexdump"),
            _ => {}
        }
    }
    if fmts.is_empty() {
        fmts.push(HdFmt::Default);
    }
    let files = g.operands();
    let mut sink = Hexdump { fmts, verbose, block: Vec::new(), offset: skip, total: 0, prev: None, in_dup: false };
    drive("hexdump", &files, ctx, skip, limit, &mut sink)
}

// ===========================================================================
// xxd
// ===========================================================================

const XXD_USAGE: &str = "Usage:
       xxd [options] [infile [outfile]]
    or
       xxd -r [-s [-]offset] [-c cols] [-ps] [infile [outfile]]
Options:
    -a          toggle autoskip: A single '*' replaces nul-lines. Default off.
    -b          binary digit dump. Default hex.
    -C          capitalize variable names in C include file style (-i).
    -c cols     format <cols> octets per line. Default 16 (-i: 12, -ps: 30).
    -E          show characters in EBCDIC (not supported).
    -e          little-endian dump.
    -g bytes    number of octets per group in normal output. Default 2 (-e: 4).
    -i          output in C include file style.
    -l len      stop after <len> octets.
    -n name     set the variable name used in C include output (-i).
    -o off      add <off> to the displayed file position.
    -p          output in postscript plain hexdump style.
    -r          reverse operation: convert (or patch) hexdump into binary.
    -s [+][-]seek  start at <seek> bytes abs. (or +: rel.) infile offset.
    -u          use upper case hex letters.
";

#[derive(Clone, Copy, PartialEq, Eq)]
enum XMode {
    Normal,
    Bits,
    Plain,
    Include,
}

struct Xxd {
    mode: XMode,
    cols: usize,
    group: usize,
    little: bool,
    upper: bool,
    autoskip: bool,
    disp_off: u64,
    offset: u64,
    block: Vec<u8>,
    total: u64,
    /// -a: how many lines of zeros in a row, and the second and last.
    zeros: u64,
    second: String,
    last: String,
    first_inc: bool,
}

impl Xxd {
    fn line(&mut self, d: &[u8], s: &mut String) {
        match self.mode {
            XMode::Plain => {
                push_hex(s, d, self.upper);
                s.push('\n');
            }
            XMode::Include => {
                if !self.first_inc {
                    s.push_str(",\n");
                }
                self.first_inc = false;
                s.push_str("  ");
                for (i, &b) in d.iter().enumerate() {
                    s.push_str(match (i, self.upper) {
                        (0, false) => "0x",
                        (0, true) => "0X",
                        (_, false) => ", 0x",
                        (_, true) => ", 0X",
                    });
                    push_hex(s, &[b], self.upper);
                }
            }
            XMode::Normal | XMode::Bits => {
                let addr = self.offset + self.disp_off;
                s.push_str(&format!("{addr:08x}:"));
                let g = if self.group == 0 { self.cols } else { self.group };
                let per = if self.mode == XMode::Bits { 8 } else { 2 };
                let mut i = 0;
                while i < self.cols {
                    s.push(' ');
                    let gend = (i + g).min(self.cols);
                    if self.little && self.mode == XMode::Normal {
                        // Bytes of the group in reverse order, right-aligned.
                        for k in (i..gend).rev() {
                            match d.get(k) {
                                Some(&b) => push_hex(s, &[b], self.upper),
                                None => s.push_str("  "),
                            }
                        }
                    } else {
                        for k in i..gend {
                            match d.get(k) {
                                Some(&b) => {
                                    if per == 8 {
                                        s.push_str(&format!("{b:08b}"));
                                    } else {
                                        push_hex(s, &[b], self.upper);
                                    }
                                }
                                None => s.extend(std::iter::repeat_n(' ', per)),
                            }
                        }
                    }
                    i = gend;
                }
                s.push_str("  ");
                for &b in d {
                    s.push(if (32..127).contains(&b) { b as char } else { '.' });
                }
                s.push('\n');
            }
        }
    }

    /// Print a line; with -a, like xxd: of a run of zero lines the first
    /// and then `*` (or the second, if there are just two).
    fn emit(&mut self, blk: &[u8], out: &mut dyn Write) -> io::Result<()> {
        let zero = self.autoskip && blk.len() == self.cols && matches!(self.mode, XMode::Normal | XMode::Bits) && blk.iter().all(|&b| b == 0);
        let mut s = std::mem::take(&mut self.last);
        s.clear();
        self.line(blk, &mut s);
        self.offset += blk.len() as u64;
        if !zero {
            self.end_zeros(out)?;
            self.zeros = 0;
        }
        if !zero || self.zeros == 0 {
            out.write_all(s.as_bytes())?;
        }
        if zero {
            self.zeros += 1;
            if self.zeros == 2 {
                self.second.clone_from(&s);
            }
        }
        self.last = s;
        Ok(())
    }

    fn end_zeros(&self, out: &mut dyn Write) -> io::Result<()> {
        match self.zeros {
            0 | 1 => Ok(()),
            2 => out.write_all(self.second.as_bytes()),
            _ => out.write_all(b"*\n"),
        }
    }
}

impl Sink for Xxd {
    fn feed(&mut self, data: &[u8], out: &mut dyn Write) -> io::Result<()> {
        self.total += data.len() as u64;
        let mut left = std::mem::take(&mut self.block);
        in_lines(&mut left, data, self.cols, |blk| self.emit(blk, out))?;
        self.block = left;
        Ok(())
    }
    fn finish(&mut self, out: &mut dyn Write) -> io::Result<()> {
        if !self.block.is_empty() {
            let blk = std::mem::take(&mut self.block);
            self.emit(&blk, out)?;
        } else if self.zeros > 1 {
            // Zeros up to the end: the last line shows where that is.
            self.zeros -= 1;
            self.end_zeros(out)?;
            out.write_all(self.last.as_bytes())?;
        }
        if self.mode == XMode::Include && !self.first_inc {
            out.write_all(b"\n")?;
        }
        Ok(())
    }
}

fn xxd_reverse(data: &[u8], plain: bool, out: &mut Vec<u8>) {
    let hexv = |c: u8| -> Option<u8> { (c as char).to_digit(16).map(|v| v as u8) };
    if plain {
        let mut hi: Option<u8> = None;
        for &c in data {
            if let Some(v) = hexv(c) {
                match hi {
                    None => hi = Some(v),
                    Some(h) => {
                        out.push(h << 4 | v);
                        hi = None;
                    }
                }
            }
        }
        return;
    }
    let mut pos: usize = 0;
    for line in data.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let Some(colon) = line.iter().position(|&b| b == b':') else { continue };
        let addr_s = String::from_utf8_lossy(&line[..colon]);
        let Ok(addr) = usize::from_str_radix(addr_s.trim(), 16) else { continue };
        if addr > pos {
            if out.len() < addr {
                out.resize(addr, 0);
            }
            pos = addr;
        } else {
            pos = addr;
        }
        let rest = &line[colon + 1..];
        let mut i = 0;
        let mut spaces = 0;
        let mut hi: Option<u8> = None;
        while i < rest.len() {
            let c = rest[i];
            if c == b' ' {
                spaces += 1;
                if spaces >= 2 && hi.is_none() && i > 1 {
                    // Two spaces end the hex area (ascii column follows).
                    let after_hex = rest[..i].iter().any(|b| b.is_ascii_hexdigit());
                    if after_hex {
                        break;
                    }
                }
                i += 1;
                continue;
            }
            spaces = 0;
            match hexv(c) {
                Some(v) => match hi {
                    None => hi = Some(v),
                    Some(h) => {
                        let b = h << 4 | v;
                        if pos < out.len() {
                            out[pos] = b;
                        } else {
                            out.push(b);
                        }
                        pos += 1;
                        hi = None;
                    }
                },
                None => break,
            }
            i += 1;
        }
    }
}

fn xxd_c_name(path: &str, cap: bool) -> String {
    let mut s: String = path.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    if s.starts_with(|c: char| c.is_ascii_digit()) {
        s.insert_str(0, "__");
    }
    if cap { s.to_ascii_uppercase() } else { s }
}

pub fn xxd(args: &[String], ctx: &mut Ctx) -> i32 {
    // xxd accepts single-dash long names.
    let mut norm: Vec<String> = Vec::with_capacity(args.len());
    for (i, a) in args.iter().enumerate() {
        let m = if i == 0 {
            None
        } else {
            match a.as_str() {
                "-ps" | "-postscript" | "-plain" => Some("-p"),
                "-include" => Some("-i"),
                "-revert" => Some("-r"),
                "-cols" => Some("-c"),
                "-groupsize" => Some("-g"),
                "-len" => Some("-l"),
                "-seek" => Some("-s"),
                "-bits" => Some("-b"),
                "-autoskip" => Some("-a"),
                "-uppercase" => Some("-u"),
                "-capitalize" => Some("-C"),
                "-name" => Some("-n"),
                "-help" | "-h" => Some("--help"),
                "-version" | "-v" => Some("--version"),
                _ => None,
            }
        };
        norm.push(m.map(|s| s.to_string()).unwrap_or_else(|| a.clone()));
    }
    let mut mode = XMode::Normal;
    let mut cols: Option<usize> = None;
    let mut group: Option<usize> = None;
    let mut little = false;
    let mut upper = false;
    let mut autoskip = false;
    let mut cap = false;
    let mut reverse = false;
    let mut len: Option<u64> = None;
    let mut seek: Option<String> = None;
    let mut disp_off = 0u64;
    let mut name: Option<String> = None;
    let mut g = Getopt::new(&norm, "abCc:Eeg:il:n:o:prs:ud", &[]);
    g.numbers_are_operands = false;
    while let Some(r) = g.next() {
        let (c, v) = match r {
            Err(e) => {
                usage_err(ctx.stderr, "xxd", e);
                return 1;
            }
            Ok(x) => x,
        };
        let num = |s: &str| -> Option<u64> {
            let s = s.trim();
            if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                u64::from_str_radix(h, 16).ok()
            } else {
                parse_size(s)
            }
        };
        match c {
            'a' => autoskip = !autoskip,
            'b' => mode = XMode::Bits,
            'C' => cap = true,
            'E' | 'd' => {}
            'e' => little = true,
            'i' => mode = XMode::Include,
            'p' => mode = XMode::Plain,
            'r' => reverse = true,
            'u' => upper = true,
            'c' | 'g' | 'l' | 'o' => {
                let s = v.unwrap_or_default();
                let Some(n) = num(&s) else {
                    err(ctx.stderr, "xxd", format!("invalid number: {s}"));
                    return 2;
                };
                match c {
                    'c' => {
                        if n == 0 || n > 256 {
                            err(ctx.stderr, "xxd", "invalid number of columns (max. 256).");
                            return 2;
                        }
                        cols = Some(n as usize)
                    }
                    'g' => group = Some(n as usize),
                    'l' => len = Some(n),
                    _ => disp_off = n,
                }
            }
            's' => seek = v,
            'n' => name = v,
            HELP => return help(ctx.stdout, XXD_USAGE),
            VERSION_OPT => {
                let _ = writeln!(ctx.stdout, "xxd (qpsh coreutils) {VERSION}");
                return 0;
            }
            _ => {}
        }
    }
    let ops = g.operands();
    if ops.len() > 2 {
        usage_err(ctx.stderr, "xxd", format!("extra operand {}", squote(&ops[2])));
        return 1;
    }
    let infile = ops.first().cloned().unwrap_or_else(|| "-".into());
    let outfile = ops.get(1).cloned();

    if reverse {
        let data = match crate::cat::read_in(&mut *ctx.stdin, ctx.cwd, &infile) {
            Ok(d) => d,
            Err(e) => {
                err(ctx.stderr, "xxd", format!("{infile}: {}", qcore::strerror(&e)));
                return 2;
            }
        };
        let mut bin = Vec::with_capacity(data.len() / 2);
        xxd_reverse(&data, mode == XMode::Plain, &mut bin);
        return write_xxd_out(ctx, outfile.as_deref(), &bin);
    }

    let cols = cols.unwrap_or(match mode {
        XMode::Plain => 30,
        XMode::Include => 12,
        XMode::Bits => 6,
        XMode::Normal => 16,
    });
    let group = group.unwrap_or(match mode {
        XMode::Bits => 1,
        _ => {
            if little {
                4
            } else {
                2
            }
        }
    });
    // Seek handling.
    let mut skip = 0u64;
    if let Some(s) = &seek {
        let t = s.trim_start_matches('+');
        if let Some(back) = t.strip_prefix('-') {
            let n = parse_size(back).unwrap_or(0);
            match std::fs::metadata(qcore::resolve(ctx.cwd, &infile)) {
                Ok(m) if infile != "-" => skip = m.len().saturating_sub(n),
                _ => {
                    err(ctx.stderr, "xxd", "sorry, cannot seek.");
                    return 4;
                }
            }
        } else {
            match parse_size(t).or_else(|| t.strip_prefix("0x").and_then(|h| u64::from_str_radix(h, 16).ok())) {
                Some(n) => skip = n,
                None => {
                    err(ctx.stderr, "xxd", format!("invalid seek: {s}"));
                    return 2;
                }
            }
        }
    }
    let mut sink = Xxd {
        mode,
        cols,
        group,
        little,
        upper,
        autoskip,
        disp_off,
        offset: skip,
        block: Vec::new(),
        total: 0,
        zeros: 0,
        second: String::new(),
        last: String::new(),
        first_inc: true,
    };
    let cname = name.unwrap_or_else(|| xxd_c_name(&infile, cap));
    let include_hdr = mode == XMode::Include && infile != "-";
    if let Some(of) = outfile {
        // Render to memory, then write the output file.
        let mut buf: Vec<u8> = Vec::new();
        let code = {
            let mut sub = Ctx {
                stdin: &mut *ctx.stdin,
                stdout: &mut buf,
                stderr: &mut *ctx.stderr,
                cwd: ctx.cwd,
                env: ctx.env,
                stdout_tty: false,
                stdin_tty: ctx.stdin_tty,
                host: ctx.host,
            };
            xxd_run(&mut sub, &infile, skip, len, &mut sink, include_hdr, &cname, cap)
        };
        if code != 0 {
            return code;
        }
        return match std::fs::write(qcore::resolve(ctx.cwd, &of), &buf) {
            Ok(()) => 0,
            Err(e) => {
                err(ctx.stderr, "xxd", format!("{of}: {}", qcore::strerror(&e)));
                3
            }
        };
    }
    xxd_run(ctx, &infile, skip, len, &mut sink, include_hdr, &cname, cap)
}

#[allow(clippy::too_many_arguments)]
fn xxd_run(ctx: &mut Ctx, infile: &str, skip: u64, len: Option<u64>, sink: &mut Xxd, include_hdr: bool, cname: &str, cap: bool) -> i32 {
    if include_hdr {
        if let Err(e) = write!(ctx.stdout, "unsigned char {cname}[] = {{\n") {
            return write_failed(ctx.stderr, "xxd", &e);
        }
    }
    let files = vec![infile.to_string()];
    let code = drive("xxd", &files, ctx, skip, len, sink);
    if code != 0 {
        return if code == 1 { 2 } else { code };
    }
    if include_hdr {
        let lenname = if cap { format!("{cname}_LEN") } else { format!("{cname}_len") };
        if let Err(e) = write!(ctx.stdout, "}};\nunsigned int {lenname} = {};\n", sink.total) {
            return write_failed(ctx.stderr, "xxd", &e);
        }
    }
    let _ = ctx.stdout.flush();
    0
}

fn write_xxd_out(ctx: &mut Ctx, outfile: Option<&str>, data: &[u8]) -> i32 {
    match outfile {
        None => {
            if let Err(e) = ctx.stdout.write_all(data).and_then(|_| ctx.stdout.flush()) {
                return write_failed(ctx.stderr, "xxd", &e);
            }
            0
        }
        Some(of) => {
            let p = qcore::resolve(ctx.cwd, of);
            let r = (|| -> io::Result<()> {
                let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(&p)?;
                f.write_all(data)?;
                let pos = f.stream_position()?;
                let len = f.metadata()?.len();
                if len > pos {
                    // xxd -r patches in place; keep tail beyond written data.
                }
                Ok(())
            })();
            match r {
                Ok(()) => 0,
                Err(e) => {
                    err(ctx.stderr, "xxd", format!("{of}: {}", qcore::strerror(&e)));
                    3
                }
            }
        }
    }
}

// ===========================================================================
// strings
// ===========================================================================

const STRINGS_USAGE: &str = "Usage: strings [option(s)] [file(s)]
 Display printable strings in [file(s)] (stdin by default)
  -a - --all                Scan the entire file (default)
  -f --print-file-name      Print the name of the file before each string
  -n <number>               Locate & print any sequence of at least <number>
    --bytes=<number>          displayable characters.  (The default is 4).
  -t --radix={o,d,x}        Print the location of the string in base 8, 10 or 16
  -w --include-all-whitespace Include all whitespace as valid string characters
  -e --encoding={s}         Select character size and endianness (only s)
";

pub fn strings(args: &[String], ctx: &mut Ctx) -> i32 {
    const LONG: &[LongOpt] = &[
        lo("all", No, 'a'),
        lo("print-file-name", No, 'f'),
        lo("bytes", Req, 'n'),
        lo("radix", Req, 't'),
        lo("include-all-whitespace", No, 'w'),
        lo("encoding", Req, 'e'),
    ];
    // Legacy `-NUM`.
    let mut norm = Vec::with_capacity(args.len());
    for (i, a) in args.iter().enumerate() {
        if i > 0 && a.len() > 1 && a.starts_with('-') && a[1..].bytes().all(|b| b.is_ascii_digit()) {
            norm.push("-n".to_string());
            norm.push(a[1..].to_string());
        } else {
            norm.push(a.clone());
        }
    }
    let mut min = 4usize;
    let mut radix: Option<char> = None;
    let mut fname = false;
    let mut allws = false;
    let mut g = Getopt::new(&norm, "afn:t:we:od", LONG);
    while let Some(r) = g.next() {
        let (c, v) = match r {
            Err(e) => {
                usage_err(ctx.stderr, "strings", e);
                return 1;
            }
            Ok(x) => x,
        };
        match c {
            'a' => {}
            'f' => fname = true,
            'w' => allws = true,
            'o' => radix = Some('o'),
            'd' => {}
            'n' => {
                let s = v.unwrap_or_default();
                match s.parse::<usize>() {
                    Ok(n) if n > 0 => min = n,
                    _ => {
                        err(ctx.stderr, "strings", format!("invalid minimum string length {s}"));
                        return 1;
                    }
                }
            }
            't' => {
                let s = v.unwrap_or_default();
                match s.as_str() {
                    "o" | "d" | "x" => radix = s.chars().next(),
                    _ => {
                        err(ctx.stderr, "strings", format!("invalid radix: {s}"));
                        return 1;
                    }
                }
            }
            'e' => {
                let s = v.unwrap_or_default();
                if s != "s" && s != "S" {
                    err(ctx.stderr, "strings", format!("encoding {s} is not supported"));
                    return 1;
                }
            }
            HELP => return help(ctx.stdout, STRINGS_USAGE),
            VERSION_OPT => return version(ctx.stdout, "strings"),
            _ => {}
        }
    }
    let mut files = g.operands();
    let show_name = fname;
    if files.is_empty() {
        files.push("-".into());
    }
    let mut status = 0;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(BUF), &mut *ctx.stdout);
    let mut buf = vec![0u8; BUF];
    for f in &files {
        let mut src = match open_in(&mut *ctx.stdin, ctx.cwd, f) {
            Ok(s) => s,
            Err(e) => {
                err(ctx.stderr, "strings", format!("'{f}': {}", qcore::strerror(&e)));
                status = 1;
                continue;
            }
        };
        let label = if f == "-" { "{standard input}" } else { f.as_str() };
        let mut run: Vec<u8> = Vec::new();
        let mut run_start = 0u64;
        let mut off = 0u64;
        let emit = |run: &[u8], start: u64, out: &mut dyn Write| -> io::Result<()> {
            let mut s = String::new();
            if show_name {
                s.push_str(label);
                s.push_str(": ");
            }
            match radix {
                Some('o') => s.push_str(&format!("{start:7o} ")),
                Some('d') => s.push_str(&format!("{start:7} ")),
                Some('x') => s.push_str(&format!("{start:7x} ")),
                _ => {}
            }
            out.write_all(s.as_bytes())?;
            out.write_all(run)?;
            out.write_all(b"\n")
        };
        loop {
            if qcore::interrupted() {
                let _ = out.flush();
                return 130;
            }
            let n = match read_some(&mut src, &mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    err(ctx.stderr, "strings", format!("{f}: {}", qcore::strerror(&e)));
                    status = 1;
                    break;
                }
            };
            for &b in &buf[..n] {
                let printable = (32..127).contains(&b) || b == b'\t' || (allws && matches!(b, b'\n' | b'\r' | b'\x0b' | b'\x0c'));
                if printable {
                    if run.is_empty() {
                        run_start = off;
                    }
                    run.push(b);
                } else {
                    if run.len() >= min {
                        if let Err(e) = emit(&run, run_start, &mut out) {
                            return write_failed(ctx.stderr, "strings", &e);
                        }
                    }
                    run.clear();
                }
                off += 1;
            }
        }
        if run.len() >= min {
            if let Err(e) = emit(&run, run_start, &mut out) {
                return write_failed(ctx.stderr, "strings", &e);
            }
        }
    }
    if let Err(e) = out.flush() {
        return write_failed(ctx.stderr, "strings", &e);
    }
    status
}

#[allow(dead_code)]
fn _unused(_: File) {}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{TempDir, run, run_in};

    #[test]
    fn base64_roundtrip() {
        assert_eq!(run(base64, &["base64"], b"").1, "");
        // All lengths and all characters, in lines and in one, as one group
        // after the other gives them.
        let slow = |d: &[u8]| -> String {
            d.chunks(3).flat_map(|g| {
                let v = g.iter().fold(0usize, |v, &b| v << 8 | b as usize) << (8 * (3 - g.len()));
                (0..4).map(move |i| if i <= g.len() { B64.alpha[v >> (18 - 6 * i) & 63] as char } else { '=' })
            }).collect()
        };
        let t2 = TempDir::new("b64wide");
        for n in (0..300).chain([1000, 65535, 65536, 65537, 200_000]) {
            let d: Vec<u8> = (0..n).map(|i| (i * 167 + i / 256 * 13) as u8).collect();
            let one = run_in(base64, &["base64", "-w0"], &d, t2.path());
            assert!(one.out() == slow(&d), "{n}");
            assert!(run_in(base64, &["base64", "-d"], &one.out, t2.path()).out == d, "{n}");
            let lines = run_in(base64, &["base64"], &d, t2.path());
            assert!(lines.out().replace('\n', "") == slow(&d) && run_in(base64, &["base64", "-d"], &lines.out, t2.path()).out == d, "{n}");
        }
        // Each wrong character is seen, wherever it is.
        for c in 0..=255u8 {
            let mut d = vec![b'A'; 100];
            d[c as usize % 97] = c;
            let ok = c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'\n' | b'\r');
            let r = run_in(base64, &["base64", "-d"], &d, t2.path());
            assert!(!ok || c != b'\n' || r.code == 1, "{c}");
            assert_eq!(r.err.contains("invalid input"), !ok || matches!(c, b'\n' | b'\r'), "{c}");
        }
        assert_eq!(run(base64, &["base64"], b"a").1, "YQ==\n");
        assert_eq!(run(base64, &["base64"], b"ab").1, "YWI=\n");
        assert_eq!(run(base64, &["base64"], b"abc").1, "YWJj\n");
        assert_eq!(run(base64, &["base64", "-w0"], b"abcd").1, "YWJjZA==");
        assert_eq!(run(base64, &["base64", "-w", "4"], b"abcdef").1, "YWJj\nZGVm\n");
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 31) as u8).collect();
        let r = run(base64, &["base64"], &data);
        assert!(r.1.lines().all(|l| l.len() <= 76));
        assert_eq!(r.1.lines().next().unwrap().len(), 76);
        let t = TempDir::new("b64");
        let back = run_in(base64, &["base64", "-d"], r.1.as_bytes(), t.path());
        assert_eq!(back.code, 0);
        assert_eq!(back.out, data);
        let bad = run(base64, &["base64", "-d"], b"YW!j");
        assert_eq!(bad.0, 1);
        assert!(bad.2.contains("base64: invalid input"));
        assert_eq!(run(base64, &["base64", "-d", "-i"], b"YW!Jj\n").1, "abc");
        let partial = run(base64, &["base64", "-d"], b"YQ");
        assert_eq!((partial.0, partial.1.as_str()), (1, "a"));
        assert_eq!(run(base64, &["base64", "-d"], b"YQ==\nYWI=\n").1, "aab");
    }

    #[test]
    fn base64_lines() {
        let t = TempDir::new("b64l");
        let data: Vec<u8> = (0..700_001u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        for n in [1, 56, 57, 58, 114, 5000, 262_144, 262_145, data.len()] {
            let mut plain = String::new();
            for g in data[..n].chunks(3) {
                let v = (0..3).fold(0, |v, i| v << 8 | *g.get(i).unwrap_or(&0) as usize);
                (0..4).for_each(|k| plain.push(if k <= g.len() { B64.alpha[v >> (18 - 6 * k) & 63] as char } else { '=' }));
            }
            for wrap in [0, 1, 3, 4, 10, 64, 76, 77, 100_000, 500_000] {
                let want = if wrap == 0 { plain.clone() } else { plain.as_bytes().chunks(wrap).map(|l| format!("{}\n", std::str::from_utf8(l).unwrap())).collect() };
                let r = run(base64, &["base64", "-w", &wrap.to_string()], &data[..n]);
                assert!(r.1 == want, "{n} {wrap}");
                assert!(run_in(base64, &["base64", "-d"], want.as_bytes(), t.path()).out == data[..n], "{n} {wrap}");
            }
        }
    }

    #[test]
    fn base32_roundtrip() {
        assert_eq!(run(base32, &["base32"], b"f").1, "MY======\n");
        assert_eq!(run(base32, &["base32"], b"foobar").1, "MZXW6YTBOI======\n");
        assert_eq!(run(base32, &["base32", "-d"], b"MZXW6YTBOI======\n").1, "foobar");
        assert_eq!(run(base32, &["base32", "-d"], b"MZXW6===").1, "foo");
    }

    #[test]
    fn od_formats() {
        assert_eq!(run(od, &["od", "-c"], b"abc\n").1, "0000000   a   b   c  \\n\n0000004\n");
        assert_eq!(run(od, &["od"], b"abc\n").1, "0000000 061141 005143\n0000004\n");
        assert_eq!(run(od, &["od"], b"abc").1, "0000000 061141 000143\n0000003\n");
        assert_eq!(run(od, &["od", "-An", "-tx1"], b"abc\n").1, " 61 62 63 0a\n");
        assert_eq!(run(od, &["od", "-t", "x2"], b"abc\n").1, "0000000 6261 0a63\n0000004\n");
        assert_eq!(run(od, &["od", "-x"], b"abc\n").1, "0000000 6261 0a63\n0000004\n");
        assert_eq!(run(od, &["od", "-td2"], b"abc\n").1, "0000000  25185   2659\n0000004\n");
        assert_eq!(run(od, &["od", "-An", "-td4"], b"\xff\xff\xff\xff\x01\0\0\0").1, "          -1           1\n");
        assert_eq!(run(od, &["od", "-tu1", "-Ad"], b"\x00\xff").1, "0000000   0 255\n0000002\n");
        assert_eq!(run(od, &["od", "-b"], b"A\n").1, "0000000 101 012\n0000002\n");
        assert_eq!(run(od, &["od", "-ta"], b"a \x7f\x00\n").1, "0000000   a  sp del nul  nl\n0000005\n");
        assert_eq!(run(od, &["od", "-Ax", "-tx1"], b"\x01").1, "000000 01\n000001\n");
        assert_eq!(run(od, &["od"], b"").1, "0000000\n");
        // Two formats: second line indented by the address width.
        assert_eq!(
            run(od, &["od", "-c", "-tx1"], b"abc\n").1,
            "0000000   a   b   c  \\n\n         61  62  63  0a\n0000004\n"
        );
        // Duplicate suppression.
        let z = vec![0u8; 64];
        assert_eq!(
            run(od, &["od", "-tx1"], &z).1,
            "0000000 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00\n*\n0000100\n"
        );
        let v = run(od, &["od", "-v", "-tx1"], &z).1;
        assert_eq!(v.lines().count(), 5);
        // z trailer.
        let r = run(od, &["od", "-tx1z"], b"abc\n").1;
        assert_eq!(r, format!("0000000 61 62 63 0a{}  >abc.<\n0000004\n", " ".repeat(36)));
        // skip/limit.
        assert_eq!(run(od, &["od", "-An", "-c", "-j", "1", "-N", "2"], b"abcd").1, "   b   c\n");
        // Floats.
        assert_eq!(run(od, &["od", "-An", "-tf4"], &1.0f32.to_le_bytes()).1, format!("{}1\n", " ".repeat(15)));
        assert_eq!(run(od, &["od", "-An", "-tf8"], &0.1f64.to_le_bytes()).1, format!("{}0.1\n", " ".repeat(22)));
        let (c, _, e) = run(od, &["od", "-t", "q"], b"");
        assert_eq!(c, 1);
        assert!(e.contains("invalid type string"));
        // Width.
        assert_eq!(run(od, &["od", "-An", "-w4", "-tx1"], b"abcdef").1, " 61 62 63 64\n 65 66\n");
    }

    #[test]
    fn fmt_g_cases() {
        assert_eq!(fmt_g(1.0, 6), "1");
        assert_eq!(fmt_g(0.0001, 6), "0.0001");
        assert_eq!(fmt_g(0.00001, 6), "1e-05");
        assert_eq!(fmt_g(123456789.0, 6), "1.23457e+08");
        assert_eq!(fmt_f32(std::f32::consts::PI), "3.1415927");
        assert_eq!(fmt_f64(0.1), "0.1");
    }

    #[test]
    fn hexdump_formats() {
        assert_eq!(
            run(hexdump, &["hexdump", "-C"], b"abc\n").1,
            format!("00000000  61 62 63 0a{}|abc.|\n00000004\n", " ".repeat(39))
        );
        assert_eq!(run(hexdump, &["hexdump"], b"abc\n").1, format!("0000000 6261 0a63{}\n0000004\n", " ".repeat(30)));
        assert_eq!(run(hexdump, &["hexdump"], b"abc").1, format!("0000000 6261 0063{}\n0000003\n", " ".repeat(30)));
        assert_eq!(run(hexdump, &["hexdump"], b"").1, "");
        let full = run(hexdump, &["hexdump", "-C"], b"Hello World\n\0\0\0\0").1;
        assert_eq!(full, "00000000  48 65 6c 6c 6f 20 57 6f  72 6c 64 0a 00 00 00 00  |Hello World.....|\n00000010\n");
        let z = vec![0u8; 48];
        assert_eq!(
            run(hexdump, &["hexdump", "-C"], &z).1,
            "00000000  00 00 00 00 00 00 00 00  00 00 00 00 00 00 00 00  |................|\n*\n00000030\n"
        );
        assert_eq!(run(hexdump, &["hexdump", "-C", "-s", "1", "-n", "2"], b"abcd").1, format!("00000001  62 63{}|bc|\n00000003\n", " ".repeat(45)));
        assert_eq!(run(hexdump, &["hexdump", "-c"], b"a\n").1, format!("0000000   a  \\n{}\n0000002\n", " ".repeat(56)));
        assert_eq!(run(hexdump, &["hexdump", "-x"], b"ab").1, format!("0000000    6261{}\n0000002\n", " ".repeat(56)));
    }

    #[test]
    fn xxd_formats() {
        assert_eq!(run(xxd, &["xxd"], b"abc\n").1, format!("00000000: 6162 630a{}abc.\n", " ".repeat(32)));
        let full = run(xxd, &["xxd"], b"Hello world.\n123").1;
        assert_eq!(full, "00000000: 4865 6c6c 6f20 776f 726c 642e 0a31 3233  Hello world..123\n");
        assert_eq!(run(xxd, &["xxd", "-p"], b"abc\n").1, "6162630a\n");
        assert_eq!(run(xxd, &["xxd", "-ps"], &[0u8; 31]).1, format!("{}\n00\n", "00".repeat(30)));
        assert_eq!(run(xxd, &["xxd", "-u", "-p"], b"\xab").1, "AB\n");
        assert_eq!(run(xxd, &["xxd", "-r", "-p"], b"6162 630a\n").1, "abc\n");
        // -a: two lines of zeros stay, of more one, `*` and at the end the last.
        for (zeros, text, want) in [(1, "", "00 10"), (2, "", "00 10 20"), (3, "", "00 10 20 30"), (4, "", "00 10 * 40"), (3, "end", "00 10 * 40"), (2, "end", "00 10 20 30"), (9000, "end", "00 10 * 23290")] {
            let mut d = vec![0u8; 16 + 16 * zeros];
            d[0] = b'x';
            d.extend_from_slice(text.as_bytes());
            let o = run(xxd, &["xxd", "-a"], &d).1;
            let at: Vec<&str> = o.lines().map(|l| l.split(':').next().unwrap().trim_start_matches("000000").trim_start_matches("000")).collect();
            assert_eq!(at.join(" "), want, "{zeros} {text}");
        }
        let dump = run(xxd, &["xxd"], b"The quick brown fox jumps over the lazy dog\n").1;
        assert_eq!(run(xxd, &["xxd", "-r"], dump.as_bytes()).1, "The quick brown fox jumps over the lazy dog\n");
        assert_eq!(run(xxd, &["xxd", "-c", "4", "-g", "1"], b"abcde").1, "00000000: 61 62 63 64  abcd\n00000004: 65           e\n");
        assert_eq!(run(xxd, &["xxd", "-b"], b"a").1, format!("00000000: 01100001{}a\n", " ".repeat(47)));
        assert_eq!(run(xxd, &["xxd", "-s", "2", "-l", "1"], b"abcd").1, format!("00000002: 63{}c\n", " ".repeat(39)));
        assert_eq!(run(xxd, &["xxd", "-i"], b"ab").1, "  0x61, 0x62\n");
        let t = TempDir::new("xxd");
        t.write("my file.bin", b"abc");
        let r = run_in(xxd, &["xxd", "-i", "my file.bin"], b"", t.path());
        assert_eq!(r.out(), "unsigned char my_file_bin[] = {\n  0x61, 0x62, 0x63\n};\nunsigned int my_file_bin_len = 3;\n");
        let r = run_in(xxd, &["xxd", "-i"], &[7u8; 13], t.path());
        assert_eq!(
            r.out(),
            "  0x07, 0x07, 0x07, 0x07, 0x07, 0x07, 0x07, 0x07, 0x07, 0x07, 0x07, 0x07,\n  0x07\n"
        );
        let r = run_in(xxd, &["xxd", "-e"], b"abcd", t.path());
        assert_eq!(r.out(), format!("00000000: 64636261{}abcd\n", " ".repeat(29)));
        // -r to an output file.
        let r = run_in(xxd, &["xxd", "-r", "-p", "-", "out.bin"], b"414243", t.path());
        assert_eq!(r.code, 0);
        assert_eq!(t.read("out.bin"), b"ABC");
        // Autoskip.
        let mut z = vec![0u8; 64];
        z.push(1);
        let r = run(xxd, &["xxd", "-a"], &z).1;
        assert_eq!(
            r,
            format!(
                "00000000: 0000 0000 0000 0000 0000 0000 0000 0000  ................\n*\n00000040: 01{}.\n",
                " ".repeat(39)
            )
        );
    }

    #[test]
    fn strings_basic() {
        let data = b"\x00\x01hello\x00ab\x00world wide\x02xyz";
        assert_eq!(run(strings, &["strings"], data).1, "hello\nworld wide\n");
        assert_eq!(run(strings, &["strings", "-n", "2"], data).1, "hello\nab\nworld wide\nxyz\n");
        assert_eq!(run(strings, &["strings", "-3"], data).1, "hello\nworld wide\nxyz\n");
        assert_eq!(run(strings, &["strings", "-t", "d"], data).1, "      2 hello\n     11 world wide\n");
        assert_eq!(run(strings, &["strings", "-t", "x", "-f"], data).1, "{standard input}:       2 hello\n{standard input}:       b world wide\n");
    }
}
