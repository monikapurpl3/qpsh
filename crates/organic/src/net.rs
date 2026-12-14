//! HTTP(S) downloads through WinHTTP (system proxy, system TLS, gzip),
//! and SHA-256 through Windows CNG. No third-party code.

use std::ffi::c_void;
use std::sync::OnceLock;

type H = *mut c_void;

#[link(name = "winhttp")]
unsafe extern "system" {
    fn WinHttpOpen(agent: *const u16, access: u32, proxy: *const u16, bypass: *const u16, flags: u32) -> H;
    fn WinHttpConnect(s: H, host: *const u16, port: u16, r: u32) -> H;
    fn WinHttpOpenRequest(c: H, verb: *const u16, path: *const u16, ver: *const u16, referrer: *const u16, accept: *const *const u16, flags: u32) -> H;
    fn WinHttpAddRequestHeaders(r: H, headers: *const u16, len: u32, modifiers: u32) -> i32;
    fn WinHttpSendRequest(r: H, headers: *const u16, hlen: u32, opt: *const c_void, olen: u32, total: u32, ctx: usize) -> i32;
    fn WinHttpReceiveResponse(r: H, reserved: *mut c_void) -> i32;
    fn WinHttpQueryHeaders(r: H, level: u32, name: *const u16, buf: *mut c_void, len: *mut u32, index: *mut u32) -> i32;
    fn WinHttpReadData(r: H, buf: *mut c_void, len: u32, read: *mut u32) -> i32;
    fn WinHttpCloseHandle(h: H) -> i32;
    fn WinHttpSetOption(h: H, option: u32, buf: *const c_void, len: u32) -> i32;
    fn WinHttpSetTimeouts(h: H, resolve: i32, connect: i32, send: i32, receive: i32) -> i32;
}

#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptOpenAlgorithmProvider(alg: *mut H, id: *const u16, imp: *const u16, flags: u32) -> i32;
    fn BCryptHash(alg: H, secret: *const u8, slen: u32, input: *const u8, ilen: u32, out: *mut u8, olen: u32) -> i32;
}

unsafe extern "system" {
    fn GetLastError() -> u32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct Session(H);
unsafe impl Send for Session {}
unsafe impl Sync for Session {}

fn session() -> Result<&'static Session, String> {
    static S: OnceLock<Option<Session>> = OnceLock::new();
    let s = S.get_or_init(|| unsafe {
        let agent = wide(&format!("organic/{} (qpsh; Windows)", crate::VERSION));
        // WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY (Windows 8.1+), else default.
        let mut h = WinHttpOpen(agent.as_ptr(), 4, std::ptr::null(), std::ptr::null(), 0);
        if h.is_null() {
            h = WinHttpOpen(agent.as_ptr(), 0, std::ptr::null(), std::ptr::null(), 0);
        }
        if h.is_null() {
            return None;
        }
        let decompress: u32 = 3; // WINHTTP_DECOMPRESSION_FLAG_ALL
        WinHttpSetOption(h, 118, &decompress as *const u32 as *const c_void, 4);
        let http2: u32 = 1; // WINHTTP_PROTOCOL_FLAG_HTTP2
        WinHttpSetOption(h, 133, &http2 as *const u32 as *const c_void, 4);
        WinHttpSetTimeouts(h, 30_000, 30_000, 60_000, 120_000);
        Some(Session(h))
    });
    s.as_ref().ok_or_else(|| "cannot initialise WinHTTP".to_string())
}

struct Handle(H);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

pub struct Response {
    pub status: u32,
    pub body: Vec<u8>,
    pub etag: Option<String>,
}

fn query_string(r: H, level: u32) -> Option<String> {
    let mut len: u32 = 0;
    unsafe {
        WinHttpQueryHeaders(r, level, std::ptr::null(), std::ptr::null_mut(), &mut len, std::ptr::null_mut());
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize / 2 + 1];
        if WinHttpQueryHeaders(r, level, std::ptr::null(), buf.as_mut_ptr() as *mut c_void, &mut len, std::ptr::null_mut()) == 0 {
            return None;
        }
        buf.truncate(len as usize / 2);
        Some(String::from_utf16_lossy(&buf))
    }
}

/// GET `url`. `if_none_match` sends an ETag; a 304 comes back with an
/// empty body. `progress(bytes_so_far, total)` is called while reading.
pub fn get(url: &str, if_none_match: Option<&str>, progress: &mut dyn FnMut(u64, u64)) -> Result<Response, String> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("unsupported URL: {url}"));
    };
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if p.bytes().all(|c| c.is_ascii_digit()) => (h, p.parse().unwrap_or(if secure { 443 } else { 80 })),
        _ => (hostport, if secure { 443 } else { 80 }),
    };
    let s = session()?;
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(400 * attempt));
        }
        match get_once(s, host, port, path, secure, if_none_match, progress) {
            Ok(r) if r.status >= 500 => last_err = format!("HTTP {} for {url}", r.status),
            Ok(r) => return Ok(r),
            Err(e) => last_err = format!("{e} ({url})"),
        }
    }
    Err(last_err)
}

fn get_once(s: &Session, host: &str, port: u16, path: &str, secure: bool, inm: Option<&str>, progress: &mut dyn FnMut(u64, u64)) -> Result<Response, String> {
    unsafe {
        let c = Handle(WinHttpConnect(s.0, wide(host).as_ptr(), port, 0));
        if c.0.is_null() {
            return Err(format!("cannot connect to {host} (error {})", GetLastError()));
        }
        let flags = if secure { 0x0080_0000 } else { 0 }; // WINHTTP_FLAG_SECURE
        let r = Handle(WinHttpOpenRequest(c.0, wide("GET").as_ptr(), wide(path).as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), flags));
        if r.0.is_null() {
            return Err(format!("cannot open request (error {})", GetLastError()));
        }
        if let Some(e) = inm {
            let h = wide(&format!("If-None-Match: {e}"));
            WinHttpAddRequestHeaders(r.0, h.as_ptr(), u32::MAX, 0x2000_0000);
        }
        if WinHttpSendRequest(r.0, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0) == 0 || WinHttpReceiveResponse(r.0, std::ptr::null_mut()) == 0 {
            let code = GetLastError();
            let what = match code {
                12007 => "host not found",
                12029 | 12030 => "connection failed",
                12002 => "timed out",
                12175 | 12045 | 12044 => "TLS error",
                _ => "request failed",
            };
            return Err(format!("{what} (WinHTTP error {code})"));
        }
        let mut status: u32 = 0;
        let mut len: u32 = 4;
        // WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER
        WinHttpQueryHeaders(r.0, 19 | 0x2000_0000, std::ptr::null(), &mut status as *mut u32 as *mut c_void, &mut len, std::ptr::null_mut());
        let etag = query_string(r.0, 54);
        let total: u64 = query_string(r.0, 5).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        let mut body = Vec::with_capacity(total.min(1 << 30) as usize);
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let mut got: u32 = 0;
            if WinHttpReadData(r.0, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut got) == 0 {
                return Err(format!("download interrupted (error {})", GetLastError()));
            }
            if got == 0 {
                break;
            }
            body.extend_from_slice(&buf[..got as usize]);
            progress(body.len() as u64, total);
            if qcore::interrupted() {
                return Err("interrupted".into());
            }
        }
        Ok(Response { status, body, etag })
    }
}

/// GET and require 200.
pub fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let r = get(url, None, &mut |_, _| {})?;
    if r.status != 200 {
        return Err(format!("HTTP {} for {url}", r.status));
    }
    Ok(r.body)
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    static ALG: OnceLock<usize> = OnceLock::new();
    let alg = *ALG.get_or_init(|| unsafe {
        let mut h: H = std::ptr::null_mut();
        BCryptOpenAlgorithmProvider(&mut h, wide("SHA256").as_ptr(), std::ptr::null(), 0);
        h as usize
    });
    let mut out = [0u8; 32];
    unsafe {
        BCryptHash(alg as H, std::ptr::null(), 0, data.as_ptr(), data.len() as u32, out.as_mut_ptr(), 32);
    }
    out
}

pub fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

#[cfg(test)]
mod tests {
    #[test]
    fn sha() {
        assert_eq!(super::hex(&super::sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
