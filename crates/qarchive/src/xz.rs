//! .xz and .lzma through liblzma (vendored, 0BSD; built by build.rs):
//! compression and decompression on all cores, as xz does. The index walk
//! for `xz --list` is ours.

use std::ffi::c_void;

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
const VLI_UNKNOWN: u64 = u64::MAX;

pub fn check_name(id: u8) -> &'static str {
    match id {
        CHECK_NONE => "None",
        CHECK_CRC32 => "CRC32",
        CHECK_CRC64 => "CRC64",
        CHECK_SHA256 => "SHA-256",
        _ => "Unknown",
    }
}

// ------------------------------------------------------------ liblzma FFI
// Layouts as in liblzma 5.8's api/lzma/*.h.

#[repr(C)]
struct Stream {
    next_in: *const u8,
    avail_in: usize,
    total_in: u64,
    next_out: *mut u8,
    avail_out: usize,
    total_out: u64,
    allocator: *const c_void,
    internal: *mut c_void,
    reserved_ptr: [*mut c_void; 4],
    seek_pos: u64,
    reserved_int2: u64,
    reserved_int3: usize,
    reserved_int4: usize,
    reserved_enum: [u32; 2],
}

impl Stream {
    fn new() -> Stream {
        // SAFETY: LZMA_STREAM_INIT is all zeros.
        unsafe { std::mem::zeroed() }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: lzma_end accepts a zeroed or initialised stream.
        unsafe { lzma_end(self) }
    }
}

#[repr(C)]
struct Filter {
    id: u64,
    options: *mut c_void,
}

#[repr(C)]
struct Mt {
    flags: u32,
    threads: u32,
    block_size: u64,
    timeout: u32,
    preset: u32,
    filters: *const Filter,
    check: u32,
    reserved_enum: [u32; 3],
    reserved_int: [u32; 4],
    memlimit_threading: u64,
    memlimit_stop: u64,
    reserved_int78: [u64; 2],
    reserved_ptr: [*mut c_void; 4],
}

impl Mt {
    fn new(threads: u32, flags: u32) -> Mt {
        // SAFETY: all-zero is a valid lzma_mt to fill in.
        let mut m: Mt = unsafe { std::mem::zeroed() };
        m.threads = threads;
        m.flags = flags;
        m
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OptionsLzma {
    dict_size: u32,
    preset_dict: *const u8,
    preset_dict_size: u32,
    lc: u32,
    lp: u32,
    pb: u32,
    mode: u32,
    nice_len: u32,
    mf: u32,
    depth: u32,
    ext_flags: u32,
    ext_size_low: u32,
    ext_size_high: u32,
    reserved_int: [u32; 5],
    reserved_enum: [u32; 4],
    reserved_ptr: [*mut c_void; 2],
}

#[repr(C)]
struct OptionsDelta {
    ty: u32,
    dist: u32,
    reserved_int: [u32; 4],
    reserved_ptr: [*mut c_void; 2],
}

#[repr(C)]
struct OptionsBcj {
    start_offset: u32,
}

unsafe extern "C" {
    fn lzma_code(strm: *mut Stream, action: u32) -> u32;
    fn lzma_end(strm: *mut Stream);
    fn lzma_stream_encoder(strm: *mut Stream, filters: *const Filter, check: u32) -> u32;
    fn lzma_stream_encoder_mt(strm: *mut Stream, options: *const Mt) -> u32;
    fn lzma_alone_encoder(strm: *mut Stream, options: *const OptionsLzma) -> u32;
    fn lzma_stream_decoder(strm: *mut Stream, memlimit: u64, flags: u32) -> u32;
    fn lzma_stream_decoder_mt(strm: *mut Stream, options: *const Mt) -> u32;
    fn lzma_alone_decoder(strm: *mut Stream, memlimit: u64) -> u32;
    fn lzma_lzma_preset(options: *mut OptionsLzma, preset: u32) -> u8;
}

const FINISH: u32 = 3;
const OK: u32 = 0;
const STREAM_END: u32 = 1;
const CONCATENATED: u32 = 0x08;
const IGNORE_CHECK: u32 = 0x10;
const PRESET_EXTREME: u32 = 1 << 31;

fn ret_message(r: u32) -> &'static str {
    match r {
        5 => "cannot allocate memory",
        6 => "memory usage limit reached",
        7 => "file format not recognized",
        8 => "unsupported options",
        9 => "corrupt data",
        10 => "unexpected end of input",
        _ => "internal error",
    }
}

/// Run an initialised coder over all of `input`, then finish. On error,
/// what was produced so far stays in `out`.
fn run(strm: &mut Stream, input: &[u8], out: &mut Vec<u8>) -> R<()> {
    strm.next_in = input.as_ptr();
    strm.avail_in = input.len();
    loop {
        if out.capacity() - out.len() < 1 << 16 {
            out.reserve((out.len() / 2).max(1 << 20));
        }
        let spare = out.capacity() - out.len();
        // SAFETY: next_out points at `spare` writable bytes past len, and
        // liblzma reports how many it wrote through avail_out.
        let r = unsafe {
            strm.next_out = out.as_mut_ptr().add(out.len());
            strm.avail_out = spare;
            let r = lzma_code(strm, FINISH);
            out.set_len(out.len() + (spare - strm.avail_out));
            r
        };
        match r {
            OK => {}
            STREAM_END => return Ok(()),
            e => return err(ret_message(e)),
        }
        if qcore::interrupted() {
            return err("interrupted");
        }
    }
}

fn check_ok(r: u32) -> R<()> {
    if r == OK { Ok(()) } else { err(ret_message(r)) }
}

// ------------------------------------------------------------ options

/// LZMA settings: a preset with optional overrides (xz --lzma2=...).
#[derive(Clone, Copy, Debug)]
pub struct LzmaOptions {
    pub preset: u32,
    pub extreme: bool,
    pub dict: Option<u32>,
    pub lc: Option<u32>,
    pub lp: Option<u32>,
    pub pb: Option<u32>,
    pub nice: Option<u32>,
    pub depth: Option<u32>,
    /// Some(true): normal mode, Some(false): fast mode.
    pub normal: Option<bool>,
}

impl LzmaOptions {
    pub fn preset(level: u32, extreme: bool) -> LzmaOptions {
        LzmaOptions { preset: level.min(9), extreme, dict: None, lc: None, lp: None, pb: None, nice: None, depth: None, normal: None }
    }

    fn raw(&self) -> R<OptionsLzma> {
        // SAFETY: lzma_lzma_preset fills in the whole struct.
        let mut o: OptionsLzma = unsafe { std::mem::zeroed() };
        let p = self.preset | if self.extreme { PRESET_EXTREME } else { 0 };
        if unsafe { lzma_lzma_preset(&mut o, p) } != 0 {
            return err("unsupported preset");
        }
        if let Some(d) = self.dict {
            o.dict_size = d;
        }
        if let Some(v) = self.lc {
            o.lc = v;
        }
        if let Some(v) = self.lp {
            o.lp = v;
        }
        if let Some(v) = self.pb {
            o.pb = v;
        }
        if let Some(v) = self.nice {
            o.nice_len = v;
        }
        if let Some(v) = self.depth {
            o.depth = v;
        }
        if let Some(n) = self.normal {
            o.mode = if n { 2 } else { 1 };
        }
        Ok(o)
    }
}

#[derive(Clone)]
pub struct EncodeOptions {
    pub lzma: LzmaOptions,
    pub check: u8,
    /// Worker threads (1: one block, single-threaded, like xz -T1).
    pub threads: usize,
    /// Uncompressed size of each block (None: xz's default).
    pub block_size: Option<usize>,
    /// Filters before LZMA2 (BCJ, delta): (id, properties).
    pub filters: Vec<(u64, Vec<u8>)>,
}

/// Filter options kept alive while the encoder is set up.
struct Chain {
    _lzma: Box<OptionsLzma>,
    _delta: Vec<Box<OptionsDelta>>,
    _bcj: Vec<Box<OptionsBcj>>,
    filters: Vec<Filter>,
}

fn chain(o: &EncodeOptions) -> R<Chain> {
    let mut lzma = Box::new(o.lzma.raw()?);
    let mut deltas = Vec::new();
    let mut bcjs = Vec::new();
    let mut filters = Vec::new();
    for (id, props) in &o.filters {
        let options: *mut c_void = if *id == FILTER_DELTA {
            let dist = props.first().map(|&d| d as u32 + 1).unwrap_or(1);
            let mut d = Box::new(OptionsDelta { ty: 0, dist, reserved_int: [0; 4], reserved_ptr: [std::ptr::null_mut(); 2] });
            let p = &mut *d as *mut OptionsDelta as *mut c_void;
            deltas.push(d);
            p
        } else if props.len() == 4 {
            let mut b = Box::new(OptionsBcj { start_offset: u32::from_le_bytes(props[..4].try_into().unwrap()) });
            let p = &mut *b as *mut OptionsBcj as *mut c_void;
            bcjs.push(b);
            p
        } else {
            std::ptr::null_mut()
        };
        filters.push(Filter { id: *id, options });
    }
    filters.push(Filter { id: FILTER_LZMA2, options: &mut *lzma as *mut OptionsLzma as *mut c_void });
    filters.push(Filter { id: VLI_UNKNOWN, options: std::ptr::null_mut() });
    Ok(Chain { _lzma: lzma, _delta: deltas, _bcj: bcjs, filters })
}

// ------------------------------------------------------------ encoding

/// Compress `data` into one `.xz` stream.
pub fn encode(data: &[u8], o: &EncodeOptions) -> Vec<u8> {
    try_encode(data, o).unwrap_or_default()
}

pub fn try_encode(data: &[u8], o: &EncodeOptions) -> R<Vec<u8>> {
    let c = chain(o)?;
    let mut strm = Stream::new();
    let r = if o.threads > 1 {
        let mut mt = Mt::new(o.threads as u32, 0);
        mt.block_size = o.block_size.unwrap_or(0) as u64;
        mt.filters = c.filters.as_ptr();
        mt.check = o.check as u32;
        // SAFETY: valid stream and options; the filters outlive the call.
        unsafe { lzma_stream_encoder_mt(&mut strm, &mt) }
    } else {
        // SAFETY: as above.
        unsafe { lzma_stream_encoder(&mut strm, c.filters.as_ptr(), o.check as u32) }
    };
    check_ok(r)?;
    let mut out = Vec::with_capacity(data.len() / 4 + 4096);
    run(&mut strm, data, &mut out)?;
    Ok(out)
}

/// Compress into the legacy `.lzma` format.
pub fn encode_alone(data: &[u8], o: &LzmaOptions) -> Vec<u8> {
    let Ok(opt) = o.raw() else { return Vec::new() };
    let mut strm = Stream::new();
    // SAFETY: valid stream and options.
    if unsafe { lzma_alone_encoder(&mut strm, &opt) } != OK {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(data.len() / 4 + 4096);
    let _ = run(&mut strm, data, &mut out);
    out
}

// ------------------------------------------------------------ decoding

/// Decode every stream (concatenated, padded), on all cores when the file
/// has several blocks. With `verify`, checks are compared.
pub fn decode(src: &[u8], verify: bool) -> R<(Vec<u8>, Vec<StreamInfo>)> {
    let mut out = Vec::new();
    let infos = decode_into(src, verify, &mut out)?;
    Ok((out, infos))
}

/// Like `decode`, but what was decoded before an error stays in `out`.
pub fn decode_into(src: &[u8], verify: bool, out: &mut Vec<u8>) -> R<Vec<StreamInfo>> {
    if !is_xz(src) {
        return err("file format not recognized");
    }
    out.reserve(total_uncompressed(src).map(|n| n as usize).unwrap_or(src.len() * 4));
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as u32;
    let mut mt = Mt::new(threads, CONCATENATED | if verify { 0 } else { IGNORE_CHECK });
    mt.memlimit_threading = u64::MAX;
    mt.memlimit_stop = u64::MAX;
    let mut strm = Stream::new();
    // SAFETY: valid stream and options.
    check_ok(unsafe { lzma_stream_decoder_mt(&mut strm, &mt) })?;
    run(&mut strm, src, out)?;
    Ok(list_info(src).unwrap_or_default())
}

/// Decode only the first stream (`xz --single-stream`).
pub fn decode_first(src: &[u8], verify: bool) -> R<Vec<u8>> {
    let mut strm = Stream::new();
    // SAFETY: valid stream.
    check_ok(unsafe { lzma_stream_decoder(&mut strm, u64::MAX, if verify { 0 } else { IGNORE_CHECK }) })?;
    let mut out = Vec::new();
    run(&mut strm, src, &mut out)?;
    Ok(out)
}

/// Does this look like a `.lzma` file? (No magic; xz uses these checks.)
pub fn is_lzma_alone(b: &[u8]) -> bool {
    if b.len() < 13 || b[0] >= 9 * 5 * 5 {
        return false;
    }
    let dict = u32::from_le_bytes([b[1], b[2], b[3], b[4]]);
    let size = u64::from_le_bytes(b[5..13].try_into().unwrap());
    let pow_ok = dict == 0xFFFF_FFFF || {
        let d = dict.max(1 << 12);
        let n = 31 - d.leading_zeros();
        d == 1 << n || d == (1 << n) | (1 << (n - 1))
    };
    pow_ok && (size == u64::MAX || size < (1 << 38))
}

/// Decode a whole `.lzma` file.
pub fn decode_alone(src: &[u8]) -> R<Vec<u8>> {
    let mut strm = Stream::new();
    // SAFETY: valid stream.
    check_ok(unsafe { lzma_alone_decoder(&mut strm, u64::MAX) })?;
    let mut out = Vec::new();
    run(&mut strm, src, &mut out)?;
    Ok(out)
}

/// Is this an `.xz` file?
pub fn is_xz(b: &[u8]) -> bool {
    b.starts_with(MAGIC)
}

// ------------------------------------------------------------ index (xz -l)

/// What `xz --list` shows about one stream.
#[derive(Default, Clone, Debug)]
pub struct StreamInfo {
    pub check: u8,
    pub blocks: usize,
    pub compressed: u64,
    pub uncompressed: u64,
    /// Stream padding after this stream.
    pub padding: u64,
}

fn read_varint(b: &[u8], i: &mut usize) -> R<u64> {
    let mut v = 0u64;
    for k in 0..9 {
        let Some(&c) = b.get(*i) else { return err("corrupt data (truncated integer)") };
        *i += 1;
        v |= ((c & 0x7F) as u64) << (7 * k);
        if c & 0x80 == 0 {
            return Ok(v);
        }
    }
    err("corrupt data (integer too long)")
}

/// Streams of a file, read from their footers and indexes (back to
/// front) without decompressing.
pub fn list_info(src: &[u8]) -> R<Vec<StreamInfo>> {
    let mut end = src.len();
    let mut out = Vec::new();
    while end > 0 {
        let mut pad = 0u64;
        while end >= 4 && src[end - 4..end] == [0, 0, 0, 0] {
            end -= 4;
            pad += 4;
        }
        if end < 24 || &src[end - 2..end] != FOOTER_MAGIC {
            return err("corrupt data (bad stream footer)");
        }
        let f = &src[end - 12..end];
        let check = f[9] & 0x0F;
        let backward = (u32::from_le_bytes(f[4..8].try_into().unwrap()) as usize + 1) * 4;
        let idx = end.checked_sub(12 + backward).ok_or("corrupt data (bad index)")?;
        if src.get(idx) != Some(&0) {
            return err("corrupt data (bad index)");
        }
        let mut i = idx + 1;
        let n = read_varint(src, &mut i)? as usize;
        let mut info = StreamInfo { check, blocks: n, padding: pad, ..Default::default() };
        let mut blocks = 0u64;
        for _ in 0..n {
            let unpadded = read_varint(src, &mut i)?;
            info.uncompressed += read_varint(src, &mut i)?;
            blocks += unpadded.div_ceil(4) * 4;
        }
        let start = idx.checked_sub(blocks as usize).and_then(|x| x.checked_sub(12)).ok_or("corrupt data (bad index)")?;
        if src.get(start..start + 6) != Some(&MAGIC[..]) {
            return err("corrupt data (bad stream header)");
        }
        info.compressed = (end - start) as u64;
        out.push(info);
        end = start;
    }
    out.reverse();
    Ok(out)
}

/// Uncompressed size of all streams, from their indexes.
pub fn total_uncompressed(src: &[u8]) -> Option<u64> {
    list_info(src).ok().map(|v| v.iter().map(|s| s.uncompressed).sum())
}
