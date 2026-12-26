//! Hashes and random numbers through Windows CNG (bcrypt).

use std::sync::OnceLock;

type H = *mut core::ffi::c_void;

#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptOpenAlgorithmProvider(alg: *mut H, id: *const u16, imp: *const u16, flags: u32) -> i32;
    fn BCryptGenRandom(alg: H, buf: *mut u8, len: u32, flags: u32) -> i32;
    fn BCryptHash(alg: H, secret: *const u8, slen: u32, input: *const u8, ilen: u32, out: *mut u8, olen: u32) -> i32;
}

fn provider(cell: &OnceLock<usize>, name: &str) -> H {
    *cell.get_or_init(|| {
        let w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut h: H = std::ptr::null_mut();
        // SAFETY: valid out pointer and NUL-terminated algorithm id.
        unsafe { BCryptOpenAlgorithmProvider(&mut h, w.as_ptr(), std::ptr::null(), 0) };
        h as usize
    }) as H
}

/// SHA-256 of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    static ALG: OnceLock<usize> = OnceLock::new();
    let alg = provider(&ALG, "SHA256");
    let mut out = [0u8; 32];
    // SAFETY: one-shot hash into a 32-byte buffer.
    unsafe { BCryptHash(alg, std::ptr::null(), 0, data.as_ptr(), data.len() as u32, out.as_mut_ptr(), 32) };
    out
}

/// Fill `buf` with random bytes that nobody can guess: Windows' generator,
/// also for keys and passwords.
pub fn random(buf: &mut [u8]) {
    const USE_SYSTEM_PREFERRED_RNG: u32 = 2;
    for b in buf.chunks_mut(1 << 30) {
        // SAFETY: the buffer is valid for its length.
        let st = unsafe { BCryptGenRandom(std::ptr::null_mut(), b.as_mut_ptr(), b.len() as u32, USE_SYSTEM_PREFERRED_RNG) };
        // (It has no reason to fail. Going on with zeros would be worse.)
        assert!(st >= 0, "no random numbers from Windows: {st:#x}");
    }
}

/// Lowercase hex.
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
    fn random() {
        let (mut a, mut b) = ([0u8; 64], [0u8; 64]);
        super::random(&mut a);
        super::random(&mut b);
        assert!(a != b && a != [0; 64]);
        super::random(&mut []);
    }

    #[test]
    fn sha() {
        assert_eq!(super::hex(&super::sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
