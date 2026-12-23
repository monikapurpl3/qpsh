//! .xz and .lzma through liblzma (vendored, 0BSD; built by build.rs):
//! compression and decompression on all cores, as xz does. The index walk
//! for `xz --list` is ours.

use qcore::stream::{in_memory, Error, PIECE};
use std::ffi::c_void;
use std::io::{BufRead, Write};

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
    fn lzma_stream_encoder_mt_memusage(options: *const Mt) -> u64;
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

/// Run an initialised coder from `src` to `dst`. Returns the sizes before
/// and after; what was made before an error has been written.
fn run_stream(strm: &mut Stream, src: &mut dyn BufRead, dst: &mut dyn Write) -> Result<(u64, u64), Error> {
    let mut buf = vec![0u8; PIECE];
    loop {
        let b = src.fill_buf().map_err(Error::Read)?;
        let n = b.len();
        strm.next_in = b.as_ptr();
        strm.avail_in = n;
        loop {
            strm.next_out = buf.as_mut_ptr();
            strm.avail_out = buf.len();
            // SAFETY: both buffers are valid for the given sizes.
            let r = unsafe { lzma_code(strm, if n == 0 { FINISH } else { 0 }) };
            let made = buf.len() - strm.avail_out;
            if made > 0 {
                dst.write_all(&buf[..made]).map_err(Error::Write)?;
            }
            match r {
                OK => {}
                STREAM_END => {
                    let left = strm.avail_in;
                    src.consume(n - left);
                    return Ok((strm.total_in, strm.total_out));
                }
                e => return Err(Error::Data(ret_message(e).into())),
            }
            if qcore::interrupted() {
                return Err(Error::Data("interrupted".into()));
            }
            if n > 0 && strm.avail_in == 0 && strm.avail_out > 0 {
                break;
            }
        }
        src.consume(n);
    }
}

/// A quarter of the PC's memory, as xz allows its threads by default.
fn memory() -> u64 {
    qcore::stream::ram() / 4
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
pub fn encode(data: &[u8], o: &EncodeOptions) -> R<Vec<u8>> {
    let (out, r) = in_memory(data, |r, w| encode_stream(r, w, o));
    r.map(|_| out)
}

fn encoder(o: &EncodeOptions, c: &Chain) -> R<Stream> {
    let mut strm = Stream::new();
    let r = if o.threads > 1 {
        let mut mt = Mt::new(o.threads as u32, 0);
        mt.block_size = o.block_size.unwrap_or(0) as u64;
        mt.filters = c.filters.as_ptr();
        mt.check = o.check as u32;
        // Fewer threads rather than too much memory, as xz -T0.
        // SAFETY: valid options.
        while mt.threads > 1 && unsafe { lzma_stream_encoder_mt_memusage(&mt) } > memory() {
            mt.threads -= 1;
        }
        // SAFETY: valid stream and options; the filters outlive the coder.
        unsafe { lzma_stream_encoder_mt(&mut strm, &mt) }
    } else {
        // SAFETY: as above.
        unsafe { lzma_stream_encoder(&mut strm, c.filters.as_ptr(), o.check as u32) }
    };
    check_ok(r)?;
    Ok(strm)
}

/// [`encode`] in pieces. Returns the sizes before and after.
pub fn encode_stream(src: &mut dyn BufRead, dst: &mut dyn Write, o: &EncodeOptions) -> Result<(u64, u64), Error> {
    let c = chain(o)?;
    let mut strm = encoder(o, &c)?;
    run_stream(&mut strm, src, dst)
}

/// Compress into the legacy `.lzma` format, in pieces.
pub fn encode_alone_stream(src: &mut dyn BufRead, dst: &mut dyn Write, o: &LzmaOptions) -> Result<(u64, u64), Error> {
    let opt = o.raw()?;
    let mut strm = Stream::new();
    // SAFETY: valid stream and options.
    check_ok(unsafe { lzma_alone_encoder(&mut strm, &opt) })?;
    run_stream(&mut strm, src, dst)
}

// ------------------------------------------------------------ decoding

/// Decode every stream (concatenated, padded), on all cores when the file
/// has several blocks. With `verify`, checks are compared.
pub fn decode(src: &[u8], verify: bool) -> R<Vec<u8>> {
    let (out, r) = in_memory(src, |r, w| decode_stream(r, w, What::All, verify));
    r.map(|_| out)
}

/// Which streams [`decode_stream`] reads.
#[derive(Clone, Copy, PartialEq)]
pub enum What {
    /// Every `.xz` stream, on all cores.
    All,
    /// The first `.xz` stream.
    First,
    /// The old `.lzma` format.
    Alone,
}

/// Decode in pieces. Returns the sizes before and after; what was decoded
/// before an error has been written.
pub fn decode_stream(src: &mut dyn BufRead, dst: &mut dyn Write, what: What, verify: bool) -> Result<(u64, u64), Error> {
    let mut strm = Stream::new();
    let ignore = if verify { 0 } else { IGNORE_CHECK };
    // SAFETY: valid stream and options.
    check_ok(unsafe {
        match what {
            What::All => {
                let mut mt = Mt::new(std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as u32, CONCATENATED | ignore);
                mt.memlimit_threading = memory();
                mt.memlimit_stop = u64::MAX;
                lzma_stream_decoder_mt(&mut strm, &mt)
            }
            What::First => lzma_stream_decoder(&mut strm, u64::MAX, ignore),
            What::Alone => lzma_alone_decoder(&mut strm, u64::MAX),
        }
    })?;
    run_stream(&mut strm, src, dst)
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
    list_info_at(src.len() as u64, &mut |at, n| Ok(src[at as usize..at as usize + n].to_vec()))
}

/// [`list_info`] of `len` bytes, of which `read` gets the parts needed.
pub fn list_info_at(len: u64, read: &mut dyn FnMut(u64, usize) -> R<Vec<u8>>) -> R<Vec<StreamInfo>> {
    let mut end = len;
    let mut out = Vec::new();
    while end > 0 {
        let mut pad = 0u64;
        while end >= 4 && read(end - 4, 4)? == [0, 0, 0, 0] {
            end -= 4;
            pad += 4;
        }
        if end < 24 {
            return err("corrupt data (bad stream footer)");
        }
        let f = read(end - 12, 12)?;
        if &f[10..] != FOOTER_MAGIC {
            return err("corrupt data (bad stream footer)");
        }
        let check = f[9] & 0x0F;
        let backward = (u32::from_le_bytes(f[4..8].try_into().unwrap()) as u64 + 1) * 4;
        let idx = end.checked_sub(12 + backward).ok_or("corrupt data (bad index)")?;
        let index = read(idx, backward as usize)?;
        if index.first() != Some(&0) {
            return err("corrupt data (bad index)");
        }
        let mut i = 1;
        let n = read_varint(&index, &mut i)? as usize;
        let mut info = StreamInfo { check, blocks: n, padding: pad, ..Default::default() };
        let mut blocks = 0u64;
        for _ in 0..n {
            let unpadded = read_varint(&index, &mut i)?;
            info.uncompressed += read_varint(&index, &mut i)?;
            blocks = unpadded.div_ceil(4).checked_mul(4).and_then(|b| blocks.checked_add(b)).ok_or("corrupt data (bad index)")?;
        }
        let start = idx.checked_sub(blocks).and_then(|x| x.checked_sub(12)).ok_or("corrupt data (bad index)")?;
        if read(start, 6)? != MAGIC {
            return err("corrupt data (bad stream header)");
        }
        info.compressed = end - start;
        out.push(info);
        end = start;
    }
    out.reverse();
    Ok(out)
}
