//! Zstandard through the zstd library (vendored, BSD; built by build.rs).

use std::ffi::c_void;

use qcore::stream::{in_memory, Error, PIECE};
use std::io::{BufRead, Write};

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
    fn ZSTD_createCCtx() -> *mut c_void;
    fn ZSTD_freeCCtx(c: *mut c_void) -> usize;
    fn ZSTD_CCtx_setParameter(c: *mut c_void, param: i32, value: i32) -> usize;
    fn ZSTD_compressStream2(c: *mut c_void, out: *mut OutBuffer, input: *mut InBuffer, end: i32) -> usize;
    fn ZSTD_CCtx_setPledgedSrcSize(c: *mut c_void, size: u64) -> usize;
    fn ZSTD_createDCtx() -> *mut c_void;
    fn ZSTD_freeDCtx(d: *mut c_void) -> usize;
    fn ZSTD_DCtx_setParameter(d: *mut c_void, param: i32, value: i32) -> usize;
    fn ZSTD_decompressStream(d: *mut c_void, out: *mut OutBuffer, input: *mut InBuffer) -> usize;
    fn ZSTD_isError(code: usize) -> u32;
    fn ZSTD_getErrorName(code: usize) -> *const i8;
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
pub fn compress(data: &[u8], level: i32) -> R<Vec<u8>> {
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let (out, r) = in_memory(data, |r, w| compress_stream(r, w, level, threads, Some(data.len() as u64)));
    r.map(|_| out)
}

/// Frees a context at the end of its scope.
struct Free(*mut c_void, unsafe extern "C" fn(*mut c_void) -> usize);

impl Drop for Free {
    fn drop(&mut self) {
        // SAFETY: the function for this kind of context, called once.
        unsafe { (self.1)(self.0) };
    }
}

/// Compress in pieces; `size` is the size of the data if it is known, for
/// the frame's header. With no `threads`, everything is done in this one.
/// Returns the sizes before and after.
pub fn compress_stream(src: &mut dyn BufRead, dst: &mut dyn Write, level: i32, threads: usize, size: Option<u64>) -> Result<(u64, u64), Error> {
    // SAFETY: plain zstd API use; the buffers are valid for the given sizes.
    unsafe {
        let c = Free(ZSTD_createCCtx(), ZSTD_freeCCtx);
        if c.0.is_null() {
            return Err(Error::Data("cannot allocate memory".into()));
        }
        ZSTD_CCtx_setParameter(c.0, C_COMPRESSION_LEVEL, level.clamp(1, 22));
        ZSTD_CCtx_setParameter(c.0, C_CHECKSUM, 1);
        ZSTD_CCtx_setParameter(c.0, C_CONTENT_SIZE, 1);
        // One thread is one that compresses, beside this one, which reads,
        // writes and checksums (as in the zstd program).
        if threads > 0 {
            ZSTD_CCtx_setParameter(c.0, C_NB_WORKERS, threads.min(200) as i32);
        }
        if let Some(n) = size {
            ZSTD_CCtx_setPledgedSrcSize(c.0, n);
        }
        let mut buf = vec![0u8; PIECE];
        let (mut all, mut made) = (0u64, 0u64);
        loop {
            let b = src.fill_buf().map_err(Error::Read)?;
            let n = b.len();
            let end = n == 0;
            let mut input = InBuffer { src: b.as_ptr() as *const c_void, size: n, pos: 0 };
            loop {
                let mut ob = OutBuffer { dst: buf.as_mut_ptr() as *mut c_void, size: buf.len(), pos: 0 };
                let r = ZSTD_compressStream2(c.0, &mut ob, &mut input, if end { 2 } else { 0 });
                if ZSTD_isError(r) != 0 {
                    return Err(Error::Data(error_name(r)));
                }
                if ob.pos > 0 {
                    dst.write_all(&buf[..ob.pos]).map_err(Error::Write)?;
                    made += ob.pos as u64;
                }
                if if end { r == 0 } else { input.pos == input.size } {
                    break;
                }
            }
            if end {
                return Ok((all, made));
            }
            src.consume(n);
            all += n as u64;
            if qcore::interrupted() {
                return Err(Error::Data("interrupted".into()));
            }
        }
    }
}

/// Decompress all frames in pieces. Returns the sizes before and after.
/// What was decompressed before an error has been written.
pub fn decompress_stream(src: &mut dyn BufRead, dst: &mut dyn Write) -> Result<(u64, u64), Error> {
    // SAFETY: as above.
    unsafe {
        let d = Free(ZSTD_createDCtx(), ZSTD_freeDCtx);
        if d.0.is_null() {
            return Err(Error::Data("cannot allocate memory".into()));
        }
        ZSTD_DCtx_setParameter(d.0, D_WINDOW_LOG_MAX, 31);
        let mut buf = vec![0u8; PIECE];
        let (mut all, mut made, mut last) = (0u64, 0u64, 0usize);
        loop {
            let b = src.fill_buf().map_err(Error::Read)?;
            let n = b.len();
            let mut input = InBuffer { src: b.as_ptr() as *const c_void, size: n, pos: 0 };
            // At the end, what is still held back.
            loop {
                let mut ob = OutBuffer { dst: buf.as_mut_ptr() as *mut c_void, size: buf.len(), pos: 0 };
                if n == 0 && last == 0 {
                    return Ok((all, made));
                }
                let r = ZSTD_decompressStream(d.0, &mut ob, &mut input);
                if ob.pos > 0 {
                    dst.write_all(&buf[..ob.pos]).map_err(Error::Write)?;
                    made += ob.pos as u64;
                }
                if ZSTD_isError(r) != 0 {
                    return Err(Error::Data(error_name(r)));
                }
                last = r;
                // (0: the frame is complete, even if the last of it has just
                // filled the buffer. Another call would begin a new one.)
                if input.pos == input.size && (r == 0 || ob.pos < ob.size) {
                    break;
                }
            }
            if n == 0 {
                return if last == 0 { Ok((all, made)) } else { Err(Error::Data("unexpected end of input".into())) };
            }
            src.consume(n);
            all += n as u64;
            if qcore::interrupted() {
                return Err(Error::Data("interrupted".into()));
            }
        }
    }
}

/// Decompress all frames (skippable frames are skipped).
pub fn decompress(src: &[u8]) -> R<Vec<u8>> {
    let (out, r) = in_memory(src, decompress_stream);
    r.map(|_| out).map_err(|e| format!("zstd: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The end of the data fills the buffer: that isn't the start of another
    /// frame.
    #[test]
    fn round_sizes() {
        for n in [PIECE - 1, PIECE, PIECE + 1, 2 * PIECE, 4 * PIECE] {
            let data: Vec<u8> = (0..n).map(|i| (i % 251) as u8 ^ (i >> 12) as u8).collect();
            let packed = compress(&data, 3).unwrap();
            assert!(decompress(&packed).unwrap() == data, "{n}");
            let twice = [&packed[..], &packed].concat();
            assert!(decompress(&twice).unwrap().len() == 2 * n, "{n}");
            assert!(decompress(&packed[..packed.len() - 1]).is_err(), "{n}");
        }
    }
}
