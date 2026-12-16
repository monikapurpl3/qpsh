//! The `.xz` container (decoding): streams, blocks, filter chains
//! (LZMA2, delta, BCJ), CRC32/CRC64/SHA-256 checks, the index, and
//! concatenated/padded streams.

use crate::lzma;

type R<T> = Result<T, String>;

fn err<T>(m: &str) -> R<T> {
    Err(m.to_string())
}

pub const MAGIC: &[u8; 6] = b"\xFD7zXZ\x00";
const FOOTER_MAGIC: &[u8; 2] = b"YZ";

pub const CHECK_NONE: u8 = 0;
pub const CHECK_CRC32: u8 = 1;
pub const CHECK_CRC64: u8 = 4;
pub const CHECK_SHA256: u8 = 10;

pub const FILTER_DELTA: u64 = 0x03;
pub const FILTER_X86: u64 = 0x04;
pub const FILTER_POWERPC: u64 = 0x05;
pub const FILTER_IA64: u64 = 0x06;
pub const FILTER_ARM: u64 = 0x07;
pub const FILTER_ARMTHUMB: u64 = 0x08;
pub const FILTER_SPARC: u64 = 0x09;
pub const FILTER_ARM64: u64 = 0x0A;
pub const FILTER_RISCV: u64 = 0x0B;
pub const FILTER_LZMA2: u64 = 0x21;

/// Size of the check field for a check id (xz reserves ids 0..15).
pub fn check_size(id: u8) -> usize {
    match id {
        0 => 0,
        1..=3 => 4,
        4..=6 => 8,
        7..=9 => 16,
        10..=12 => 32,
        _ => 64,
    }
}

pub fn check_name(id: u8) -> &'static str {
    match id {
        CHECK_NONE => "None",
        CHECK_CRC32 => "CRC32",
        CHECK_CRC64 => "CRC64",
        CHECK_SHA256 => "SHA-256",
        _ => "Unknown",
    }
}

// ------------------------------------------------------------ CRC64

fn crc64_table() -> &'static [[u64; 256]; 8] {
    static T: std::sync::OnceLock<Box<[[u64; 256]; 8]>> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut t = Box::new([[0u64; 256]; 8]);
        for i in 0..256 {
            let mut c = i as u64;
            for _ in 0..8 {
                c = if c & 1 != 0 { (c >> 1) ^ 0xC96C_5795_D787_0F42 } else { c >> 1 };
            }
            t[0][i] = c;
        }
        for i in 0..256 {
            for k in 1..8 {
                let p = t[k - 1][i];
                t[k][i] = (p >> 8) ^ t[0][(p & 0xFF) as usize];
            }
        }
        t
    })
}

/// CRC64 (ECMA-182, as xz uses), slicing by 8.
pub fn crc64(data: &[u8]) -> u64 {
    crc64_update(0, data)
}

pub fn crc64_update(crc: u64, data: &[u8]) -> u64 {
    let t = crc64_table();
    let mut c = !crc;
    let mut chunks = data.chunks_exact(8);
    for ch in &mut chunks {
        let v = c ^ u64::from_le_bytes(ch.try_into().unwrap());
        c = t[7][(v & 0xFF) as usize]
            ^ t[6][((v >> 8) & 0xFF) as usize]
            ^ t[5][((v >> 16) & 0xFF) as usize]
            ^ t[4][((v >> 24) & 0xFF) as usize]
            ^ t[3][((v >> 32) & 0xFF) as usize]
            ^ t[2][((v >> 40) & 0xFF) as usize]
            ^ t[1][((v >> 48) & 0xFF) as usize]
            ^ t[0][(v >> 56) as usize];
    }
    for &b in chunks.remainder() {
        c = t[0][((c ^ b as u64) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

fn gf2_times(mat: &[u64; 64], mut vec: u64) -> u64 {
    let mut sum = 0;
    let mut i = 0;
    while vec != 0 {
        if vec & 1 != 0 {
            sum ^= mat[i];
        }
        vec >>= 1;
        i += 1;
    }
    sum
}

fn gf2_square(sq: &mut [u64; 64], mat: &[u64; 64]) {
    for n in 0..64 {
        sq[n] = gf2_times(mat, mat[n]);
    }
}

/// CRC64 of A followed by B, from crc64(A), crc64(B) and len(B)
/// (zlib's crc32_combine method).
pub fn crc64_combine(mut crc1: u64, crc2: u64, mut len2: u64) -> u64 {
    if len2 == 0 {
        return crc1;
    }
    let mut even = [0u64; 64];
    let mut odd = [0u64; 64];
    odd[0] = 0xC96C_5795_D787_0F42;
    let mut row = 1u64;
    for e in odd.iter_mut().skip(1) {
        *e = row;
        row <<= 1;
    }
    gf2_square(&mut even, &odd);
    gf2_square(&mut odd, &even);
    loop {
        gf2_square(&mut even, &odd);
        if len2 & 1 != 0 {
            crc1 = gf2_times(&even, crc1);
        }
        len2 >>= 1;
        if len2 == 0 {
            break;
        }
        gf2_square(&mut odd, &even);
        if len2 & 1 != 0 {
            crc1 = gf2_times(&odd, crc1);
        }
        len2 >>= 1;
        if len2 == 0 {
            break;
        }
    }
    crc1 ^ crc2
}

/// CRC64 of a large buffer on several threads.
pub fn crc64_parallel(data: &[u8]) -> u64 {
    const MIN_CHUNK: usize = 4 << 20;
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let n = (data.len() / MIN_CHUNK).clamp(1, threads.max(1));
    if n == 1 {
        return crc64(data);
    }
    let chunk = data.len().div_ceil(n);
    let parts: Vec<(u64, usize)> = std::thread::scope(|s| {
        let hs: Vec<_> = data.chunks(chunk).map(|c| s.spawn(move || (crc64(c), c.len()))).collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut crc = parts[0].0;
    for &(c, l) in &parts[1..] {
        crc = crc64_combine(crc, c, l as u64);
    }
    crc
}

/// The check value of `data` for check `id` (None if unsupported).
pub fn compute_check(id: u8, data: &[u8]) -> Option<Vec<u8>> {
    Some(match id {
        CHECK_NONE => Vec::new(),
        CHECK_CRC32 => qcore::deflate::crc32(data).to_le_bytes().to_vec(),
        CHECK_CRC64 => crc64_parallel(data).to_le_bytes().to_vec(),
        CHECK_SHA256 => qcore::hash::sha256(data).to_vec(),
        _ => return None,
    })
}

// ------------------------------------------------------------ varints

pub fn read_varint(b: &[u8], i: &mut usize) -> R<u64> {
    let mut v = 0u64;
    for k in 0..9 {
        let Some(&c) = b.get(*i) else { return err("corrupt data (truncated integer)") };
        *i += 1;
        v |= ((c & 0x7F) as u64) << (7 * k);
        if c & 0x80 == 0 {
            if c == 0 && k > 0 {
                return err("corrupt data (bad integer)");
            }
            return Ok(v);
        }
    }
    err("corrupt data (integer too long)")
}

pub fn write_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

// ------------------------------------------------------------ BCJ filters

/// x86 BCJ; `pos` is the stream position of `buf[0]`. Returns how many
/// bytes were processed (the last few may need more input).
pub fn bcj_x86(buf: &mut [u8], pos: u32, encode: bool, state: &mut (u32, u32)) -> usize {
    const ALLOWED: [bool; 8] = [true, true, true, false, true, false, false, false];
    const BITNUM: [u32; 8] = [0, 1, 2, 2, 3, 3, 3, 3];
    let test = |b: u8| (b.wrapping_add(1) & 0xFE) == 0;
    let (mut prev_mask, mut prev_pos) = *state;
    if buf.len() < 5 {
        return 0;
    }
    if pos.wrapping_sub(prev_pos) > 5 {
        prev_pos = pos.wrapping_sub(5);
    }
    let limit = buf.len() - 5;
    let mut i = 0usize;
    while i <= limit {
        let b = buf[i];
        if b != 0xE8 && b != 0xE9 {
            i += 1;
            continue;
        }
        let offset = pos.wrapping_add(i as u32).wrapping_sub(prev_pos);
        prev_pos = pos.wrapping_add(i as u32);
        if offset > 5 {
            prev_mask = 0;
        } else {
            for _ in 0..offset {
                prev_mask &= 0x77;
                prev_mask <<= 1;
            }
        }
        let b4 = buf[i + 4];
        if test(b4) && ALLOWED[((prev_mask >> 1) & 7) as usize] && (prev_mask >> 1) < 0x10 {
            let mut src = u32::from_le_bytes([buf[i + 1], buf[i + 2], buf[i + 3], b4]);
            let mut dest;
            loop {
                let here = pos.wrapping_add(i as u32).wrapping_add(5);
                dest = if encode { src.wrapping_add(here) } else { src.wrapping_sub(here) };
                if prev_mask == 0 {
                    break;
                }
                let k = BITNUM[(prev_mask >> 1) as usize];
                let bb = (dest >> (24 - k * 8)) as u8;
                if !test(bb) {
                    break;
                }
                src = dest ^ ((1u32 << (32 - k * 8)) - 1);
            }
            buf[i + 4] = !(((dest >> 24) & 1).wrapping_sub(1)) as u8;
            buf[i + 3] = (dest >> 16) as u8;
            buf[i + 2] = (dest >> 8) as u8;
            buf[i + 1] = dest as u8;
            i += 5;
            prev_mask = 0;
        } else {
            i += 1;
            prev_mask |= 1;
            if test(b4) {
                prev_mask |= 0x10;
            }
        }
    }
    *state = (prev_mask, prev_pos);
    i
}

fn bcj_arm64(buf: &mut [u8], pos: u32, encode: bool) {
    let mut i = 0;
    while i + 4 <= buf.len() {
        let mut pc = pos.wrapping_add(i as u32);
        let mut instr = u32::from_le_bytes(buf[i..i + 4].try_into().unwrap());
        if (instr >> 26) == 0x25 {
            let src = instr;
            pc >>= 2;
            if !encode {
                pc = 0u32.wrapping_sub(pc);
            }
            instr = 0x9400_0000 | (src.wrapping_add(pc) & 0x03FF_FFFF);
            buf[i..i + 4].copy_from_slice(&instr.to_le_bytes());
        } else if (instr & 0x9F00_0000) == 0x9000_0000 {
            let src = ((instr >> 29) & 3) | ((instr >> 3) & 0x001F_FFFC);
            if (src.wrapping_add(0x0002_0000) & 0x001C_0000) == 0 {
                instr &= 0x9000_001F;
                pc >>= 12;
                if !encode {
                    pc = 0u32.wrapping_sub(pc);
                }
                let dest = src.wrapping_add(pc);
                instr |= (dest & 3) << 29;
                instr |= (dest & 0x0003_FFFC) << 3;
                instr |= 0u32.wrapping_sub(dest & 0x0002_0000) & 0x00E0_0000;
                buf[i..i + 4].copy_from_slice(&instr.to_le_bytes());
            }
        }
        i += 4;
    }
}

fn bcj_arm(buf: &mut [u8], pos: u32, encode: bool) {
    let mut i = 0;
    while i + 4 <= buf.len() {
        if buf[i + 3] == 0xEB {
            let src = ((buf[i + 2] as u32) << 16) | ((buf[i + 1] as u32) << 8) | buf[i] as u32;
            let src = src << 2;
            let here = pos.wrapping_add(i as u32).wrapping_add(8);
            let dest = if encode { src.wrapping_add(here) } else { src.wrapping_sub(here) } >> 2;
            buf[i + 2] = (dest >> 16) as u8;
            buf[i + 1] = (dest >> 8) as u8;
            buf[i] = dest as u8;
        }
        i += 4;
    }
}

fn bcj_armthumb(buf: &mut [u8], pos: u32, encode: bool) {
    let mut i = 0;
    while i + 4 <= buf.len() {
        if (buf[i + 1] & 0xF8) == 0xF0 && (buf[i + 3] & 0xF8) == 0xF8 {
            let src = (((buf[i + 1] as u32) & 7) << 19) | ((buf[i] as u32) << 11) | (((buf[i + 3] as u32) & 7) << 8) | buf[i + 2] as u32;
            let src = src << 1;
            let here = pos.wrapping_add(i as u32).wrapping_add(4);
            let dest = if encode { src.wrapping_add(here) } else { src.wrapping_sub(here) } >> 1;
            buf[i + 1] = 0xF0 | ((dest >> 19) & 7) as u8;
            buf[i] = (dest >> 11) as u8;
            buf[i + 3] = 0xF8 | ((dest >> 8) & 7) as u8;
            buf[i + 2] = dest as u8;
            i += 2;
        }
        i += 2;
    }
}

fn bcj_powerpc(buf: &mut [u8], pos: u32, encode: bool) {
    let mut i = 0;
    while i + 4 <= buf.len() {
        if (buf[i] >> 2) == 0x12 && (buf[i + 3] & 3) == 1 {
            let src = (((buf[i] as u32) & 3) << 24) | ((buf[i + 1] as u32) << 16) | ((buf[i + 2] as u32) << 8) | ((buf[i + 3] as u32) & !3);
            let here = pos.wrapping_add(i as u32);
            let dest = if encode { src.wrapping_add(here) } else { src.wrapping_sub(here) };
            buf[i] = 0x48 | ((dest >> 24) & 3) as u8;
            buf[i + 1] = (dest >> 16) as u8;
            buf[i + 2] = (dest >> 8) as u8;
            buf[i + 3] = (buf[i + 3] & 3) | (dest as u8 & !3);
        }
        i += 4;
    }
}

fn bcj_sparc(buf: &mut [u8], pos: u32, encode: bool) {
    let mut i = 0;
    while i + 4 <= buf.len() {
        if (buf[i] == 0x40 && (buf[i + 1] & 0xC0) == 0x00) || (buf[i] == 0x7F && (buf[i + 1] & 0xC0) == 0xC0) {
            let src = u32::from_be_bytes(buf[i..i + 4].try_into().unwrap()) << 2;
            let here = pos.wrapping_add(i as u32);
            let mut dest = if encode { src.wrapping_add(here) } else { src.wrapping_sub(here) } >> 2;
            dest = ((0u32.wrapping_sub((dest >> 22) & 1)) << 22 & 0x3FFF_FFFF) | (dest & 0x3F_FFFF) | 0x4000_0000;
            buf[i..i + 4].copy_from_slice(&dest.to_be_bytes());
        }
        i += 4;
    }
}

/// Apply a non-LZMA2 filter (decode direction unless `encode`) to a
/// whole buffer. `props` are the filter properties.
pub fn apply_filter(id: u64, props: &[u8], buf: &mut [u8], encode: bool) -> R<()> {
    let start = match id {
        FILTER_DELTA => 0,
        _ => match props.len() {
            0 => 0,
            4 => u32::from_le_bytes(props.try_into().unwrap()),
            _ => return err("corrupt data (bad filter properties)"),
        },
    };
    match id {
        FILTER_DELTA => {
            let dist = props.first().map(|&d| d as usize + 1).ok_or("corrupt data (bad delta properties)")?;
            if encode {
                for i in (dist..buf.len()).rev() {
                    buf[i] = buf[i].wrapping_sub(buf[i - dist]);
                }
            } else {
                for i in dist..buf.len() {
                    buf[i] = buf[i].wrapping_add(buf[i - dist]);
                }
            }
        }
        FILTER_X86 => {
            let mut st = (0u32, 0u32.wrapping_sub(5));
            bcj_x86(buf, start, encode, &mut st);
        }
        FILTER_ARM64 => bcj_arm64(buf, start, encode),
        FILTER_ARM => bcj_arm(buf, start, encode),
        FILTER_ARMTHUMB => bcj_armthumb(buf, start, encode),
        FILTER_POWERPC => bcj_powerpc(buf, start, encode),
        FILTER_SPARC => bcj_sparc(buf, start, encode),
        _ => return err("unsupported filter chain"),
    }
    Ok(())
}

// ------------------------------------------------------------ decoding

/// What `xz --list` shows about one stream.
#[derive(Default, Clone, Debug)]
pub struct StreamInfo {
    pub check: u8,
    pub blocks: usize,
    pub compressed: u64,
    pub uncompressed: u64,
    pub padding: u64,
}

/// Decode every stream in `src` (concatenated, with stream padding).
/// With `verify`, checks are compared. Returns the data and per-stream info.
pub fn decode(src: &[u8], verify: bool) -> R<(Vec<u8>, Vec<StreamInfo>)> {
    let mut out = Vec::new();
    let infos = decode_into(src, verify, &mut out)?;
    Ok((out, infos))
}

/// Like `decode`, but what was decoded before an error stays in `out`
/// (xz writes it out before reporting the error).
pub fn decode_into(src: &[u8], verify: bool, out: &mut Vec<u8>) -> R<Vec<StreamInfo>> {
    // The indexes say how big the output will be: allocate it once.
    out.reserve(total_uncompressed(src).map(|n| n as usize).unwrap_or(src.len() * 4));
    let mut infos = Vec::new();
    let mut i = 0;
    let mut first = true;
    while i < src.len() {
        // Stream padding: zero bytes in multiples of four.
        if !first {
            let mut z = 0;
            while i + z < src.len() && src[i + z] == 0 {
                z += 1;
            }
            if z > 0 {
                if z % 4 != 0 {
                    return err("corrupt data (bad stream padding)");
                }
                if let Some(last) = infos.last_mut() {
                    let l: &mut StreamInfo = last;
                    l.padding += z as u64;
                }
                i += z;
                if i == src.len() {
                    break;
                }
            }
        }
        let start = i;
        let info = decode_stream(src, &mut i, out, verify)?;
        let mut info = info;
        info.compressed = (i - start) as u64;
        infos.push(info);
        first = false;
    }
    if infos.is_empty() {
        return err("file format not recognized");
    }
    Ok(infos)
}

fn decode_stream(src: &[u8], i: &mut usize, out: &mut Vec<u8>, verify: bool) -> R<StreamInfo> {
    if *i == 0 && (src.len() < 12 || &src[..6] != MAGIC) {
        return err("file format not recognized");
    }
    if src.len() - *i < 12 {
        return err("unexpected end of input");
    }
    if &src[*i..*i + 6] != MAGIC {
        return err("corrupt data (bad stream header)");
    }
    let flags = &src[*i + 6..*i + 8];
    let crc = u32::from_le_bytes(src[*i + 8..*i + 12].try_into().unwrap());
    if qcore::deflate::crc32(flags) != crc {
        return err("corrupt data (stream header CRC)");
    }
    if flags[0] != 0 || flags[1] & 0xF0 != 0 {
        return err("unsupported options");
    }
    let check = flags[1] & 0x0F;
    *i += 12;
    let mut info = StreamInfo { check, ..Default::default() };
    let mut records: Vec<(u64, u64)> = Vec::new();
    // Blocks that record their compressed size (as threaded xz writes
    // them) can be found without decoding, and decoded in parallel.
    if let Some(starts) = scan_blocks(src, *i, check) {
        if starts.len() > 1 {
            let n = starts.len();
            let threads = std::thread::available_parallelism().map(|t| t.get()).unwrap_or(1).min(n);
            let next = std::sync::atomic::AtomicUsize::new(0);
            let slots: Vec<std::sync::Mutex<Option<R<Block>>>> = (0..n).map(|_| std::sync::Mutex::new(None)).collect();
            std::thread::scope(|sc| {
                for _ in 0..threads {
                    sc.spawn(|| loop {
                        let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if k >= n {
                            break;
                        }
                        let r = decode_block(src, starts[k], check, verify);
                        let failed = r.is_err();
                        *slots[k].lock().unwrap() = Some(r);
                        if failed {
                            next.store(n, std::sync::atomic::Ordering::Relaxed);
                        }
                    });
                }
            });
            for slot in slots {
                match slot.into_inner().unwrap() {
                    Some(Ok(b)) => {
                        out.extend_from_slice(&b.data);
                        records.push(b.record);
                        info.blocks += 1;
                        info.uncompressed += b.record.1;
                        *i = b.end;
                    }
                    Some(Err(e)) => return Err(e),
                    None => return err("corrupt data"),
                }
            }
        }
    }
    loop {
        let Some(&hs) = src.get(*i) else { return err("unexpected end of input") };
        if hs == 0 {
            break; // index indicator
        }
        let b = decode_block_into(src, *i, check, verify, out)?;
        records.push(b.record);
        info.blocks += 1;
        info.uncompressed += b.record.1;
        *i = b.end;
    }
    // Index.
    let idx_start = *i;
    *i += 1;
    let n = read_varint(src, i)? as usize;
    if n != records.len() {
        return err("corrupt data (index record count)");
    }
    for r in &records {
        let unpadded = read_varint(src, i)?;
        let unc = read_varint(src, i)?;
        if (unpadded, unc) != *r {
            return err("corrupt data (index does not match blocks)");
        }
    }
    while (*i - idx_start) % 4 != 0 {
        if src.get(*i) != Some(&0) {
            return err("corrupt data (index padding)");
        }
        *i += 1;
    }
    if *i + 4 > src.len() {
        return err("unexpected end of input");
    }
    let icrc = u32::from_le_bytes(src[*i..*i + 4].try_into().unwrap());
    if qcore::deflate::crc32(&src[idx_start..*i]) != icrc {
        return err("corrupt data (index CRC)");
    }
    *i += 4;
    let index_size = *i - idx_start;
    // Footer.
    if *i + 12 > src.len() {
        return err("unexpected end of input");
    }
    let f = &src[*i..*i + 12];
    if &f[10..12] != FOOTER_MAGIC {
        return err("corrupt data (bad stream footer)");
    }
    if qcore::deflate::crc32(&f[4..10]) != u32::from_le_bytes(f[0..4].try_into().unwrap()) {
        return err("corrupt data (stream footer CRC)");
    }
    let backward = (u32::from_le_bytes(f[4..8].try_into().unwrap()) as usize + 1) * 4;
    if backward != index_size || f[8..10] != flags[..] {
        return err("corrupt data (stream footer does not match)");
    }
    *i += 12;
    Ok(info)
}

/// Uncompressed size of all streams, read from their indexes (walking
/// back from the end); None if anything does not add up.
pub fn total_uncompressed(src: &[u8]) -> Option<u64> {
    let mut end = src.len();
    let mut total = 0u64;
    loop {
        while end >= 4 && src[end - 4..end] == [0, 0, 0, 0] {
            end -= 4;
        }
        if end == 0 {
            return Some(total);
        }
        if end < 24 || &src[end - 2..end] != FOOTER_MAGIC {
            return None;
        }
        let f = &src[end - 12..end];
        let backward = (u32::from_le_bytes(f[4..8].try_into().ok()?) as usize + 1) * 4;
        let idx = end.checked_sub(12 + backward)?;
        if src.get(idx) != Some(&0) {
            return None;
        }
        let mut i = idx + 1;
        let n = read_varint(src, &mut i).ok()?;
        let mut blocks = 0u64;
        for _ in 0..n {
            let unpadded = read_varint(src, &mut i).ok()?;
            total += read_varint(src, &mut i).ok()?;
            blocks += unpadded.div_ceil(4) * 4;
        }
        end = idx.checked_sub(blocks as usize)?.checked_sub(12)?;
        if src.get(end..end + 6)? != MAGIC {
            return None;
        }
    }
}

struct Block {
    data: Vec<u8>,
    /// (unpadded size, uncompressed size) for the index.
    record: (u64, u64),
    end: usize,
}

struct BlockHeader {
    hsize: usize,
    csize: Option<u64>,
    usize: Option<u64>,
    filters: Vec<(u64, Vec<u8>)>,
}

fn block_header_at(src: &[u8], at: usize) -> R<BlockHeader> {
    let Some(&hs) = src.get(at) else { return err("unexpected end of input") };
    let hsize = (hs as usize + 1) * 4;
    if at + hsize > src.len() {
        return err("unexpected end of input");
    }
    let h = &src[at..at + hsize];
    let hcrc = u32::from_le_bytes(h[hsize - 4..].try_into().unwrap());
    if qcore::deflate::crc32(&h[..hsize - 4]) != hcrc {
        return err("corrupt data (block header CRC)");
    }
    let bflags = h[1];
    if bflags & 0x3C != 0 {
        return err("unsupported options");
    }
    let nfilters = (bflags & 3) as usize + 1;
    let mut k = 2;
    let csize = if bflags & 0x40 != 0 { Some(read_varint(h, &mut k)?) } else { None };
    let usize_ = if bflags & 0x80 != 0 { Some(read_varint(h, &mut k)?) } else { None };
    let mut filters: Vec<(u64, Vec<u8>)> = Vec::new();
    for _ in 0..nfilters {
        let id = read_varint(h, &mut k)?;
        let plen = read_varint(h, &mut k)? as usize;
        if k + plen > hsize - 4 {
            return err("corrupt data (block header)");
        }
        filters.push((id, h[k..k + plen].to_vec()));
        k += plen;
    }
    if h[k..hsize - 4].iter().any(|&b| b != 0) {
        return err("corrupt data (block header padding)");
    }
    if filters.last().map(|f| f.0) != Some(FILTER_LZMA2) || filters[..nfilters - 1].iter().any(|f| f.0 == FILTER_LZMA2) {
        return err("unsupported filter chain");
    }
    let lz = &filters[nfilters - 1].1;
    if lz.len() != 1 {
        return err("corrupt data (bad LZMA2 properties)");
    }
    lzma::lzma2_dict_size(lz[0])?;
    Ok(BlockHeader { hsize, csize, usize: usize_, filters })
}

/// Start offsets of every block from `at` to the index, if all of them
/// record their compressed size.
fn scan_blocks(src: &[u8], mut at: usize, check: u8) -> Option<Vec<usize>> {
    let mut v = Vec::new();
    loop {
        let hs = *src.get(at)?;
        if hs == 0 {
            return Some(v);
        }
        let h = block_header_at(src, at).ok()?;
        let c = h.csize? as usize;
        let padded = c.div_ceil(4) * 4;
        v.push(at);
        at = at.checked_add(h.hsize + padded + check_size(check))?;
        if at > src.len() {
            return None;
        }
    }
}

fn decode_block(src: &[u8], at: usize, check: u8, verify: bool) -> R<Block> {
    let mut data = Vec::new();
    let mut b = decode_block_into(src, at, check, verify, &mut data)?;
    b.data = data;
    Ok(b)
}

/// Decode the block at `at`, appending its data to `out`.
fn decode_block_into(src: &[u8], at: usize, check: u8, verify: bool, out: &mut Vec<u8>) -> R<Block> {
    let h = block_header_at(src, at)?;
    let mut i = at + h.hsize;
    let ustart = out.len();
    if let Some(u) = h.usize {
        out.reserve(u as usize);
    }
    let used = lzma::decode_lzma2(&src[i..], out)?;
    let data_start = i;
    i += used;
    if let Some(c) = h.csize {
        if c != used as u64 {
            return err("corrupt data (compressed size mismatch)");
        }
    }
    let nf = h.filters.len();
    for (id, p) in h.filters[..nf - 1].iter().rev() {
        apply_filter(*id, p, &mut out[ustart..], false)?;
    }
    let ulen = (out.len() - ustart) as u64;
    if let Some(u) = h.usize {
        if u != ulen {
            return err("corrupt data (uncompressed size mismatch)");
        }
    }
    let unpadded_data = i - data_start;
    let pad = (4 - unpadded_data % 4) % 4;
    if i + pad > src.len() || src[i..i + pad].iter().any(|&b| b != 0) {
        return err("corrupt data (block padding)");
    }
    i += pad;
    let cs = check_size(check);
    if i + cs > src.len() {
        return err("unexpected end of input");
    }
    if verify {
        if let Some(want) = compute_check(check, &out[ustart..]) {
            if want != src[i..i + cs] {
                return err("corrupt data (check mismatch)");
            }
        }
    }
    i += cs;
    Ok(Block { data: Vec::new(), record: ((h.hsize + unpadded_data + cs) as u64, ulen), end: i })
}

/// Decode only the first stream (`xz --single-stream`).
pub fn decode_first(src: &[u8], verify: bool) -> R<Vec<u8>> {
    let mut i = 0;
    let mut out = Vec::new();
    decode_stream(src, &mut i, &mut out, verify)?;
    Ok(out)
}

/// Is this an `.xz` file?
pub fn is_xz(b: &[u8]) -> bool {
    b.starts_with(MAGIC)
}

// ------------------------------------------------------------ encoding

#[derive(Clone)]
pub struct EncodeOptions {
    pub lzma: crate::lzma_enc::Options,
    pub check: u8,
    /// Worker threads; more than one splits the input into blocks.
    pub threads: usize,
    /// Uncompressed size of each block (None: one block, or 3 x dict
    /// when threaded, as xz does).
    pub block_size: Option<usize>,
    /// Filters before LZMA2 (BCJ, delta): (id, properties).
    pub filters: Vec<(u64, Vec<u8>)>,
}

fn block_header(filters: &[(u64, Vec<u8>)], sizes: Option<(u64, u64)>) -> Vec<u8> {
    let mut h = vec![0u8, (filters.len() - 1) as u8];
    if let Some((c, u)) = sizes {
        h[1] |= 0xC0;
        write_varint(&mut h, c);
        write_varint(&mut h, u);
    }
    for (id, p) in filters {
        write_varint(&mut h, *id);
        write_varint(&mut h, p.len() as u64);
        h.extend_from_slice(p);
    }
    while (h.len() + 4) % 4 != 0 {
        h.push(0);
    }
    h[0] = ((h.len() + 4) / 4 - 1) as u8;
    let crc = qcore::deflate::crc32(&h);
    h.extend_from_slice(&crc.to_le_bytes());
    h
}

/// Compress one block's data: filters, then LZMA2.
fn compress_block(data: &[u8], o: &EncodeOptions) -> Vec<u8> {
    if o.filters.is_empty() {
        return crate::lzma_enc::encode_lzma2(data, &o.lzma);
    }
    let mut buf = data.to_vec();
    for (id, p) in &o.filters {
        let _ = apply_filter(*id, p, &mut buf, true);
    }
    crate::lzma_enc::encode_lzma2(&buf, &o.lzma)
}

/// Compress `data` into one `.xz` stream.
pub fn encode(data: &[u8], o: &EncodeOptions) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 3 + 64);
    out.extend_from_slice(MAGIC);
    let flags = [0u8, o.check];
    out.extend_from_slice(&flags);
    out.extend_from_slice(&qcore::deflate::crc32(&flags).to_le_bytes());
    let mut chain = o.filters.clone();
    chain.push((FILTER_LZMA2, vec![o.lzma.dict_byte()]));
    let threaded = o.threads > 1 || o.block_size.is_some();
    let bs = o.block_size.unwrap_or((3 * o.lzma.dict).max(1 << 20));
    let blocks: Vec<&[u8]> = if data.is_empty() {
        Vec::new()
    } else if threaded {
        data.chunks(bs).collect()
    } else {
        vec![data]
    };
    // Compress blocks, several at a time.
    let mut comp: Vec<Option<Vec<u8>>> = vec![None; blocks.len()];
    if o.threads > 1 && blocks.len() > 1 {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let slots: Vec<std::sync::Mutex<Option<Vec<u8>>>> = (0..blocks.len()).map(|_| std::sync::Mutex::new(None)).collect();
        std::thread::scope(|s| {
            for _ in 0..o.threads.min(blocks.len()) {
                s.spawn(|| loop {
                    let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if k >= blocks.len() || qcore::interrupted() {
                        break;
                    }
                    let c = compress_block(blocks[k], o);
                    *slots[k].lock().unwrap() = Some(c);
                });
            }
        });
        for (k, s) in slots.into_iter().enumerate() {
            comp[k] = s.into_inner().unwrap();
        }
    } else {
        for (k, b) in blocks.iter().enumerate() {
            comp[k] = Some(compress_block(b, o));
        }
    }
    let mut records = Vec::new();
    for (b, c) in blocks.iter().zip(comp) {
        let c = c.unwrap_or_default();
        let h = block_header(&chain, threaded.then_some((c.len() as u64, b.len() as u64)));
        out.extend_from_slice(&h);
        out.extend_from_slice(&c);
        // Block padding (blocks start 4-byte aligned).
        while out.len() % 4 != 0 {
            out.push(0);
        }
        let check = compute_check(o.check, b).unwrap_or_default();
        out.extend_from_slice(&check);
        records.push(((h.len() + c.len() + check.len()) as u64, b.len() as u64));
    }
    // Index.
    let idx_start = out.len();
    out.push(0);
    write_varint(&mut out, records.len() as u64);
    for (u, n) in &records {
        write_varint(&mut out, *u);
        write_varint(&mut out, *n);
    }
    while (out.len() - idx_start) % 4 != 0 {
        out.push(0);
    }
    let icrc = qcore::deflate::crc32(&out[idx_start..]);
    out.extend_from_slice(&icrc.to_le_bytes());
    let index_size = out.len() - idx_start;
    // Footer.
    let mut f = Vec::with_capacity(12);
    f.extend_from_slice(&((index_size / 4 - 1) as u32).to_le_bytes());
    f.extend_from_slice(&flags);
    out.extend_from_slice(&qcore::deflate::crc32(&f).to_le_bytes());
    out.extend_from_slice(&f);
    out.extend_from_slice(FOOTER_MAGIC);
    out
}

/// Compress into the legacy `.lzma` format (size in the header, no end
/// marker), as `xz --format=lzma` does.
pub fn encode_alone(data: &[u8], o: &crate::lzma_enc::Options) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 3 + 32);
    out.push(o.props_byte());
    out.extend_from_slice(&(o.dict.max(1 << 12) as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u64).to_le_bytes());
    out.extend_from_slice(&crate::lzma_enc::encode_lzma(data, o));
    out
}
