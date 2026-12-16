//! gzip framing (RFC 1952) around the DEFLATE code: members, multiple
//! members, trailing data.

use crate::deflate::{crc32, deflate_parallel, inflate_with_capacity};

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

/// Decompress every member. Returns (data, first header, warning).
pub fn decompress_all(d: &[u8]) -> Result<(Vec<u8>, Header, Option<String>), String> {
    let mut out = Vec::with_capacity(d.len() * 4);
    let mut p = 0;
    let mut first: Option<Header> = None;
    loop {
        let h = parse_header(&d[p..])?;
        // The last four bytes hold the (last member's) size: size the output.
        let hint = if d.len() >= 4 { u32::from_le_bytes([d[d.len() - 4], d[d.len() - 3], d[d.len() - 2], d[d.len() - 1]]) as usize } else { 0 };
        let (data, used) = inflate_with_capacity(&d[p + h.len..], hint.max(d.len() - p)).map_err(|e| if e.contains("unexpected end") { "unexpected end of file".to_string() } else { "invalid compressed data--format violated".to_string() })?;
        let t = p + h.len + used;
        if t + 8 > d.len() {
            return Err("unexpected end of file".into());
        }
        let crc = u32::from_le_bytes([d[t], d[t + 1], d[t + 2], d[t + 3]]);
        let isize = u32::from_le_bytes([d[t + 4], d[t + 5], d[t + 6], d[t + 7]]);
        if crc != crc32(&data) {
            return Err("invalid compressed data--crc error".into());
        }
        if isize != data.len() as u32 {
            return Err("invalid compressed data--length error".into());
        }
        out.extend_from_slice(&data);
        if first.is_none() {
            first = Some(h);
        }
        p = t + 8;
        if p >= d.len() {
            break;
        }
        let rest = &d[p..];
        if rest.iter().all(|&b| b == 0) {
            break;
        }
        if rest.len() < 2 || rest[0] != 0x1f || rest[1] != 0x8b {
            return Ok((out, first.unwrap(), Some("decompression OK, trailing garbage ignored".into())));
        }
    }
    Ok((out, first.unwrap(), None))
}

/// A gzip member (level 1-9; `threads` 0 = all cores).
pub fn compress(data: &[u8], level: u32, name: Option<&str>, mtime: u32, threads: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2 + 32);
    let flg = if name.is_some() { 8 } else { 0 };
    out.extend_from_slice(&[0x1f, 0x8b, 8, flg]);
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
