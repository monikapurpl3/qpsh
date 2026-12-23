//! gzip framing (RFC 1952) around the DEFLATE code: members, multiple
//! members, trailing data.

use crate::deflate::{crc32, crc32_update, deflate_chunk, deflate_parallel, inflate_stream, Chunks, CrcJoin, Input, Tables, CHUNK};
use crate::stream::{fill, ordered, Error};
use std::io::{BufRead, Write};

/// A gzip member header.
pub struct Header {
    pub name: Option<String>,
    pub mtime: u32,
    /// Header length in bytes.
    pub len: usize,
}

pub fn parse_header(d: &[u8]) -> Result<Header, String> {
    if d.len() < 10 || d[0] != 0x1f || d[1] != 0x8b {
        return Err("not in gzip format".into());
    }
    if d[2] != 8 {
        return Err(format!("unknown method {} -- not supported", d[2]));
    }
    let flg = d[3];
    let mtime = u32::from_le_bytes([d[4], d[5], d[6], d[7]]);
    let mut p = 10;
    let need = |p: usize, n: usize| if p + n > d.len() { Err("unexpected end of file".to_string()) } else { Ok(()) };
    if flg & 4 != 0 {
        need(p, 2)?;
        let xlen = u16::from_le_bytes([d[p], d[p + 1]]) as usize;
        p += 2 + xlen;
    }
    let mut name = None;
    if flg & 8 != 0 {
        let end = d[p.min(d.len())..].iter().position(|&b| b == 0).ok_or("unexpected end of file")?;
        name = Some(String::from_utf8_lossy(&d[p..p + end]).into_owned());
        p += end + 1;
    }
    if flg & 16 != 0 {
        let end = d[p.min(d.len())..].iter().position(|&b| b == 0).ok_or("unexpected end of file")?;
        p += end + 1;
    }
    if flg & 2 != 0 {
        p += 2;
    }
    need(p, 0)?;
    Ok(Header { name, mtime, len: p })
}

/// What [`decompress_stream`] did.
pub struct Done {
    /// The first member's header.
    pub header: Header,
    pub input: u64,
    pub output: u64,
    pub warning: Option<String>,
}

/// Decompress every member, in pieces. What was decompressed before an
/// error has been written.
pub fn decompress_stream(src: &mut dyn BufRead, dst: &mut dyn Write) -> Result<Done, Error> {
    let bad = |s: &str| Error::Data(s.into());
    let mut input = Input::new(src);
    let mut first: Option<Header> = None;
    let (mut output, mut warning) = (0u64, None);
    loop {
        let mut want = 1 << 10;
        let h = loop {
            let b = input.need(want)?;
            match parse_header(b) {
                Err(e) if e.starts_with("unexpected end") && b.len() >= want => want *= 4,
                r => break r?,
            }
        };
        input.pos += h.len;
        let (mut crc, mut size) = (0u32, 0u64);
        inflate_stream(&mut input, &mut |d| {
            crc = crc32_update(crc, d);
            size += d.len() as u64;
            dst.write_all(d).map_err(Error::Write)
        })
        .map_err(|e| match e {
            Error::Data(e) if e.contains("unexpected end") => bad("unexpected end of file"),
            Error::Data(e) if e == "interrupted" => Error::Data(e),
            Error::Data(_) => bad("invalid compressed data--format violated"),
            e => e,
        })?;
        output += size;
        let t = input.need(8)?;
        if t.len() < 8 {
            return Err(bad("unexpected end of file"));
        }
        if crc != u32::from_le_bytes([t[0], t[1], t[2], t[3]]) {
            return Err(bad("invalid compressed data--crc error"));
        }
        if size as u32 != u32::from_le_bytes([t[4], t[5], t[6], t[7]]) {
            return Err(bad("invalid compressed data--length error"));
        }
        input.pos += 8;
        first.get_or_insert(h);
        // Another member, or padding with zeros.
        let more = loop {
            let b = input.need(crate::stream::PIECE)?;
            match b.iter().position(|&c| c != 0) {
                _ if b.is_empty() => break false,
                None => input.pos = input.buf.len(),
                Some(0) if b.starts_with(&[0x1f, 0x8b]) => break true,
                Some(_) => {
                    warning = Some("decompression OK, trailing garbage ignored".into());
                    break false;
                }
            }
        };
        if !more {
            // (Read it all, so that what sends it isn't cut off.)
            while !input.need(1)?.is_empty() {
                input.pos = input.buf.len();
            }
            return Ok(Done { header: first.unwrap(), input: input.total, output, warning });
        }
    }
}

/// [`compress`] in pieces, with the same result. Returns the sizes of the
/// data and of the member.
pub fn compress_stream(src: &mut dyn BufRead, dst: &mut dyn Write, level: u32, name: Option<&str>, mtime: u32, threads: usize) -> Result<(u64, u64), Error> {
    let mut have = Vec::new();
    fill(src, &mut have, 2 * CHUNK).map_err(Error::Read)?;
    if have.len() < 2 * CHUNK {
        let out = compress(&have, level, name, mtime, threads);
        dst.write_all(&out).map_err(Error::Write)?;
        return Ok((have.len() as u64, out.len() as u64));
    }
    let head = header(level, name, mtime);
    dst.write_all(&head).map_err(Error::Write)?;
    let threads = if threads == 0 { std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) } else { threads };
    let whole = CrcJoin::new(CHUNK);
    let (mut crc, mut input, mut output) = (0, 0u64, head.len() as u64 + 8);
    let mut chunks = Chunks { src, have, dict: Vec::new(), ended: false };
    ordered(threads, || chunks.next(), Tables::new, |t, c| deflate_chunk(t, c, level), |(out, c, n)| {
        crc = if n == CHUNK { whole.join(crc, c) } else { CrcJoin::new(n).join(crc, c) };
        input += n as u64;
        output += out.len() as u64;
        dst.write_all(&out).map_err(Error::Write)
    })?;
    let mut tail = [0; 8];
    tail[..4].copy_from_slice(&crc.to_le_bytes());
    tail[4..].copy_from_slice(&(input as u32).to_le_bytes());
    dst.write_all(&tail).map_err(Error::Write)?;
    Ok((input, output))
}

fn header(level: u32, name: Option<&str>, mtime: u32) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, if name.is_some() { 8 } else { 0 }];
    out.extend_from_slice(&mtime.to_le_bytes());
    out.push(match level {
        9 => 2,
        1 => 4,
        _ => 0,
    });
    out.push(11); // NTFS
    if let Some(n) = name {
        out.extend_from_slice(n.as_bytes());
        out.push(0);
    }
    out
}

/// A gzip member (level 1-9; `threads` 0 = all cores).
pub fn compress(data: &[u8], level: u32, name: Option<&str>, mtime: u32, threads: usize) -> Vec<u8> {
    let mut out = header(level, name, mtime);
    out.reserve(data.len() / 2 + 32);
    // Large inputs compress on all cores (pigz-style chunks); the CRC runs
    // alongside.
    let threads = if threads == 0 { std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) } else { threads };
    let (body, crc) = std::thread::scope(|s| {
        let c = s.spawn(|| crc32(data));
        let b = deflate_parallel(data, level, threads);
        (b, c.join().unwrap_or(0))
    });
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(n: usize) -> Vec<u8> {
        let mut x = 1u32;
        (0..n)
            .map(|i| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                if i % 97 < 60 { b"the quick brown fox jumps over the lazy dog, 0123456789 times!"[i % 60] } else { (x >> 24) as u8 & 63 }
            })
            .collect()
    }

    #[test]
    fn pieces_are_the_same_as_the_whole() {
        for n in [0, 5, 100_000, 2 * CHUNK - 1, 2 * CHUNK, 2 * CHUNK + 1, 3 * CHUNK, 1_500_007] {
            let data = text(n);
            for (level, threads) in [(6, 8), (1, 1), (9, 3)] {
                let whole = compress(&data, level, Some("a"), 7, threads);
                let mut out = Vec::new();
                let sizes = compress_stream(&mut &data[..], &mut out, level, Some("a"), 7, threads).unwrap();
                assert!(out == whole, "{n} {level}");
                assert_eq!(sizes, (n as u64, whole.len() as u64));
                // From a source that gives a few bytes at a time.
                let mut back = Vec::new();
                let mut slow = std::io::BufReader::with_capacity(4099, &whole[..]);
                let d = decompress_stream(&mut slow, &mut back).unwrap();
                assert!(back == data && d.warning.is_none(), "{n} {level}");
                assert_eq!((d.input, d.output, d.header.name.as_deref()), (whole.len() as u64, n as u64, Some("a")));
            }
        }
    }

    #[test]
    fn damaged_members() {
        let data = text(900_000);
        let z = compress(&data, 6, None, 0, 4);
        let run = |b: &[u8]| {
            let mut out = Vec::new();
            let r = decompress_stream(&mut &b[..], &mut out);
            (r.map(|d| d.warning).map_err(|e| if let Error::Data(s) = e { s } else { "?".into() }), out)
        };
        // Two members, zeros, and something else after them.
        let two = [&z[..], &z[..]].concat();
        let both = [&data[..], &data[..]].concat();
        assert!(run(&two) == (Ok(None), both.clone()));
        assert!(run(&[&two[..], &[0; 300_000]].concat()) == (Ok(None), both.clone()));
        let (r, out) = run(&[&two[..], &[0; 3], b"junk"].concat());
        assert!(r.unwrap().is_some() && out == both);
        // Cut anywhere: the data up to there, and an error.
        for n in [z.len() - 1, z.len() - 8, z.len() - 9, z.len() / 2, 200_000, 11, 9] {
            let (r, out) = run(&z[..n]);
            assert_eq!(r, Err(if n < 10 { "not in gzip format" } else { "unexpected end of file" }.into()), "{n}");
            assert!(data.starts_with(&out) && (n < 200_000 || out.len() > 300_000), "{n} {}", out.len());
        }
        let mut b = z.clone();
        let n = b.len();
        b[n - 5] ^= 1;
        assert_eq!(run(&b).0, Err("invalid compressed data--crc error".into()));
    }

    #[test]
    fn crc() {
        let data = text(5000);
        for n in (0..300).chain([4096, 5000]) {
            let slow = data[..n].iter().fold(!0u32, |mut c, &b| {
                c ^= b as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                }
                c
            });
            assert_eq!(crc32(&data[..n]), !slow, "{n}");
            assert_eq!(crc32_update(crc32(&data[..n / 3]), &data[n / 3..n]), !slow, "{n}");
            assert_eq!(CrcJoin::new(n - n / 3).join(crc32(&data[..n / 3]), crc32(&data[n / 3..n])), !slow, "{n}");
        }
    }
}
