//! Zstandard through the zstd library (vendored, BSD; built by build.rs).

use std::ffi::c_void;

type R<T> = Result<T, String>;

#[repr(C)]
struct InBuffer {
    src: *const c_void,
    size: usize,
    pos: usize,
}

#[repr(C)]
struct OutBuffer {
    dst: *mut c_void,
    size: usize,
    pos: usize,
}

unsafe extern "C" {
    fn ZSTD_compressBound(src_size: usize) -> usize;
    fn ZSTD_createCCtx() -> *mut c_void;
    fn ZSTD_freeCCtx(c: *mut c_void) -> usize;
    fn ZSTD_CCtx_setParameter(c: *mut c_void, param: i32, value: i32) -> usize;
    fn ZSTD_compress2(c: *mut c_void, dst: *mut c_void, cap: usize, src: *const c_void, size: usize) -> usize;
    fn ZSTD_createDCtx() -> *mut c_void;
    fn ZSTD_freeDCtx(d: *mut c_void) -> usize;
    fn ZSTD_DCtx_setParameter(d: *mut c_void, param: i32, value: i32) -> usize;
    fn ZSTD_decompressStream(d: *mut c_void, out: *mut OutBuffer, input: *mut InBuffer) -> usize;
    fn ZSTD_isError(code: usize) -> u32;
    fn ZSTD_getErrorName(code: usize) -> *const i8;
    fn ZSTD_findDecompressedSize(src: *const c_void, size: usize) -> u64;
}

const C_COMPRESSION_LEVEL: i32 = 100;
const C_CONTENT_SIZE: i32 = 200;
const C_CHECKSUM: i32 = 201;
const C_NB_WORKERS: i32 = 400;
const D_WINDOW_LOG_MAX: i32 = 100;

fn error_name(code: usize) -> String {
    // SAFETY: zstd returns a static NUL-terminated string.
    let p = unsafe { ZSTD_getErrorName(code) };
    if p.is_null() {
        return "error".into();
    }
    unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// Compress at `level` (1-22) on all cores, with content size and checksum.
pub fn compress(data: &[u8], level: i32) -> Vec<u8> {
    compress_threads(data, level, std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1))
}

pub fn compress_threads(data: &[u8], level: i32, threads: usize) -> Vec<u8> {
    // SAFETY: plain zstd API use; the context is freed below.
    unsafe {
        let c = ZSTD_createCCtx();
        if c.is_null() {
            return Vec::new();
        }
        ZSTD_CCtx_setParameter(c, C_COMPRESSION_LEVEL, level.clamp(1, 22));
        ZSTD_CCtx_setParameter(c, C_CHECKSUM, 1);
        ZSTD_CCtx_setParameter(c, C_CONTENT_SIZE, 1);
        if threads > 1 {
            ZSTD_CCtx_setParameter(c, C_NB_WORKERS, threads.min(200) as i32);
        }
        let cap = ZSTD_compressBound(data.len());
        let mut out: Vec<u8> = Vec::with_capacity(cap);
        let n = ZSTD_compress2(c, out.as_mut_ptr() as *mut c_void, cap, data.as_ptr() as *const c_void, data.len());
        ZSTD_freeCCtx(c);
        if ZSTD_isError(n) != 0 {
            return Vec::new();
        }
        out.set_len(n);
        out
    }
}

/// Decompress all frames (skippable frames are skipped).
pub fn decompress(src: &[u8]) -> R<Vec<u8>> {
    let mut out = Vec::new();
    decompress_into(src, &mut out).map(|_| out).map_err(|e| format!("zstd: {e}"))
}

/// What was decompressed before an error stays in `out`.
pub fn decompress_into(src: &[u8], out: &mut Vec<u8>) -> R<()> {
    // SAFETY: plain zstd API use; buffers are valid for the given sizes.
    unsafe {
        let hint = ZSTD_findDecompressedSize(src.as_ptr() as *const c_void, src.len());
        out.reserve(if hint < (1u64 << 40) { hint as usize } else { src.len() * 4 });
        let d = ZSTD_createDCtx();
        if d.is_null() {
            return Err("cannot allocate memory".into());
        }
        ZSTD_DCtx_setParameter(d, D_WINDOW_LOG_MAX, 31);
        let mut input = InBuffer { src: src.as_ptr() as *const c_void, size: src.len(), pos: 0 };
        let mut last = 0usize;
        let r = loop {
            if out.capacity() - out.len() < 1 << 17 {
                out.reserve((out.len() / 2).max(1 << 20));
            }
            let spare = out.capacity() - out.len();
            let mut ob = OutBuffer { dst: out.as_mut_ptr().add(out.len()) as *mut c_void, size: spare, pos: 0 };
            let ret = ZSTD_decompressStream(d, &mut ob, &mut input);
            out.set_len(out.len() + ob.pos);
            if ZSTD_isError(ret) != 0 {
                break Err(error_name(ret));
            }
            last = ret;
            // Done: frame(s) complete and input used up. Stuck: no input
            // left and nothing more comes out (truncated if ret != 0).
            if input.pos == input.size && (ret == 0 || ob.pos == 0) {
                break Ok(());
            }
        };
        ZSTD_freeDCtx(d);
        r?;
        if last != 0 {
            return Err("unexpected end of input".into());
        }
        Ok(())
    }
}
