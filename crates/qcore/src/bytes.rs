//! Bytes that are no UTF-8 in the shell's strings (`$'\xff'`, a line of a Latin-1
//! file): each of 0x80 to 0xFF is a character of its own, U+10FF80 to U+10FFFF, at the
//! end of Unicode's last private plane. [`raw`] makes bytes of them again.

use std::borrow::Cow;

const BASE: u32 = 0x10FF00;

/// The character for a byte of 0x80 or above.
pub fn of_byte(b: u8) -> char {
    char::from_u32(BASE + b as u32).unwrap_or('\u{FFFD}')
}

/// The byte a character stands for, if it does.
pub fn byte_of(c: char) -> Option<u8> {
    (c as u32 >= BASE + 0x80).then_some(c as u32 as u8)
}

/// Where the first such character is.
fn find(b: &[u8]) -> Option<usize> {
    // (F4 8F BE xx and F4 8F BF xx. An F4 is rare enough to look for that alone.)
    if !b.contains(&0xF4) {
        return None;
    }
    b.windows(3).position(|w| w[0] == 0xF4 && w[1] == 0x8F && w[2] >= 0xBE)
}

/// Any of them in `s`?
pub fn has(s: &str) -> bool {
    find(s.as_bytes()).is_some()
}

/// Bytes as a string, none of them lost.
pub fn text(b: Vec<u8>) -> String {
    let b = match String::from_utf8(b) {
        // (Somebody else's characters up there are four bytes like others.)
        Ok(s) if !has(&s) => return s,
        Ok(s) => s.into_bytes(),
        Err(e) => e.into_bytes(),
    };
    let mut s = String::with_capacity(b.len() * 2);
    for c in b.utf8_chunks() {
        for ch in c.valid().chars() {
            match byte_of(ch) {
                Some(_) => s.extend(ch.encode_utf8(&mut [0; 4]).bytes().map(of_byte)),
                None => s.push(ch),
            }
        }
        s.extend(c.invalid().iter().map(|&b| of_byte(b)));
    }
    s
}

/// The bytes of a string from [`text`].
pub fn raw(s: &str) -> Cow<'_, [u8]> {
    let b = s.as_bytes();
    let Some(mut at) = find(b) else { return Cow::Borrowed(b) };
    let mut out = b[..at].to_vec();
    while at < b.len() {
        match b.get(at..at + 4) {
            Some(&[0xF4, 0x8F, x, y]) if x >= 0xBE => {
                out.push((x & 1) << 6 | y & 0x3F | 0x80);
                at += 4;
            }
            _ => {
                out.push(b[at]);
                at += 1;
            }
        }
    }
    Cow::Owned(out)
}

/// The same, without a copy where there is nothing to do.
pub fn into_raw(s: String) -> Vec<u8> {
    match find(s.as_bytes()) {
        None => s.into_bytes(),
        Some(_) => raw(&s).into_owned(),
    }
}

/// Bytes next to each other that are characters together (`$'\xc3'$'\xa9'`) become those.
pub fn joined(s: String) -> String {
    if has(&s) { text(into_raw(s)) } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_lost() {
        let all: Vec<u8> = (0..=255).collect();
        let s = text(all.clone());
        assert_eq!(s.chars().count(), 256);
        assert_eq!(raw(&s), all);
        for b in [&b"caf\xe9 \xff\xfe"[..], b"", b"plain", "é\u{10FFE9}x\u{10FF80}".as_bytes(), b"\xf4\x8f\xbf", b"\xf4\x8f\xbf\xbf\xff", b"\xf4\x90\x80\x80"] {
            assert_eq!(raw(&text(b.to_vec())), b);
            assert_eq!(into_raw(text(b.to_vec())), b);
        }
        assert_eq!(byte_of(of_byte(0xe9)), Some(0xe9));
        assert_eq!(byte_of('é'), None);
        assert_eq!(joined([0xc3, 0xa9].map(of_byte).iter().collect()), "é");
    }
}
