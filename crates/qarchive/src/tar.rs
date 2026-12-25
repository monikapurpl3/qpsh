//! tar archives: reading (v7, ustar, GNU long names, pax extended
//! headers, base-256 numbers) and writing (GNU, ustar or pax format).

use std::io::{self, BufRead};

pub const BLOCK: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Hardlink,
    Symlink,
    CharDev,
    BlockDev,
    Dir,
    Fifo,
    Other(u8),
}

impl Kind {
    pub fn flag(self) -> u8 {
        match self {
            Kind::File => b'0',
            Kind::Hardlink => b'1',
            Kind::Symlink => b'2',
            Kind::CharDev => b'3',
            Kind::BlockDev => b'4',
            Kind::Dir => b'5',
            Kind::Fifo => b'6',
            Kind::Other(c) => c,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub path: String,
    pub kind: Kind,
    pub mode: u32,
    pub uid: u64,
    pub gid: u64,
    pub size: u64,
    pub mtime: i64,
    pub link: String,
    pub uname: String,
    pub gname: String,
    pub devmajor: u32,
    pub devminor: u32,
}

fn octal(f: &[u8]) -> Option<u64> {
    if f.first().is_some_and(|b| b & 0x80 != 0) {
        // GNU base-256 for large values (positive only here).
        return Some(f[1..].iter().fold((f[0] & 0x7f) as u64, |a, &b| (a << 8) | b as u64));
    }
    let s: Vec<u8> = f.iter().copied().take_while(|&b| b != 0).collect();
    let t = String::from_utf8_lossy(&s);
    let t = t.trim();
    if t.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(t, 8).ok()
}

fn cstr(f: &[u8]) -> String {
    text(&f[..f.iter().position(|&b| b == 0).unwrap_or(f.len())])
}

/// Names that aren't UTF-8 are from an old Linux, nearly always Latin-1.
/// (With U+FFFD for each such byte, different names would become the same.)
fn text(b: &[u8]) -> String {
    std::str::from_utf8(b).map_or_else(|_| b.iter().map(|&b| b as char).collect(), str::to_string)
}

fn checksum_ok(h: &[u8]) -> bool {
    let want = octal(&h[148..156]);
    let mut u = 0u64;
    let mut s = 0i64;
    for (i, &b) in h.iter().enumerate() {
        let b = if (148..156).contains(&i) { b' ' } else { b };
        u += b as u64;
        s += (b as i8) as i64;
    }
    want.is_some_and(|w| w == u || w as i64 == s)
}

/// pax records as key/value pairs.
fn pax_records(data: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let Some(sp) = data[i..].iter().position(|&b| b == b' ') else { break };
        let n: usize = std::str::from_utf8(&data[i..i + sp]).ok().and_then(|s| s.parse().ok()).unwrap_or(0);
        if n < sp + 2 || i + n > data.len() {
            break;
        }
        let rec = &data[i + sp + 1..i + n - 1];
        if let Some(eq) = rec.iter().position(|&b| b == b'=') {
            out.push((text(&rec[..eq]), text(&rec[eq + 1..])));
        }
        i += n;
    }
    out
}

/// Could this block be a member's header?
pub fn is_header(h: &[u8]) -> bool {
    h.len() >= BLOCK && checksum_ok(&h[..BLOCK])
}

/// What an archive is read from.
pub trait Source: BufRead {
    /// Pass over `n` bytes; returns how many there were.
    fn skip(&mut self, n: u64) -> io::Result<u64> {
        let mut left = n;
        while left > 0 {
            let have = self.fill_buf()?.len();
            if have == 0 {
                break;
            }
            let k = left.min(have as u64);
            self.consume(k as usize);
            left -= k;
        }
        Ok(n - left)
    }
}

impl Source for &[u8] {}
impl Source for qcore::stream::PipeReader {}

#[derive(Debug)]
pub enum ReadError {
    Io(io::Error),
    /// Not a tar archive at all (first header bad).
    NotTar,
    /// Not even a block long.
    Short,
    /// This block is no header; the next one may be.
    Bad,
    Truncated,
    /// One block of zeros, which ends it, instead of two. (Its number.)
    LoneZero(u64),
}

impl From<io::Error> for ReadError {
    fn from(e: io::Error) -> ReadError {
        ReadError::Io(e)
    }
}

/// A file of which the archive has only what isn't zeros.
struct Sparse {
    /// What there is: where it goes, and its size. In order.
    pieces: std::collections::VecDeque<(u64, u64)>,
    /// How far the file was read, holes included.
    at: u64,
    size: u64,
}

static ZEROS: [u8; 65536] = [0; 65536];

/// Offsets and sizes in a header of GNU's old kind of sparse file.
fn pieces(b: &[u8]) -> Option<Vec<(u64, u64)>> {
    b.chunks_exact(24).take_while(|c| c[0] != 0).map(|c| Some((octal(&c[..12])?, octal(&c[12..])?))).collect()
}

/// Reads members one after the other.
pub struct Reader<'a> {
    src: &'a mut dyn Source,
    /// Bytes read or passed over.
    pos: u64,
    /// Of this member: contents not read yet, and what fills up its last block.
    left: u64,
    pad: u64,
    global: Vec<(String, String)>,
    /// If the member is a file with holes.
    sparse: Option<Sparse>,
    found: bool,
    /// Go on after blocks of zeros (tar -i).
    pub ignore_zeros: bool,
}

impl<'a> Reader<'a> {
    pub fn new(src: &'a mut dyn Source) -> Reader<'a> {
        Reader { src, pos: 0, left: 0, pad: 0, global: Vec::new(), sparse: None, found: false, ignore_zeros: false }
    }

    /// Where the next header is.
    pub fn next_at(&self) -> u64 {
        self.pos + self.left + self.pad
    }

    /// The next piece of the contents; empty at their end.
    pub fn data(&mut self) -> Result<&[u8], ReadError> {
        let hole = self.hole();
        if hole > 0 {
            return Ok(&ZEROS[..hole.min(ZEROS.len() as u64) as usize]);
        }
        let most = match &self.sparse {
            Some(s) => s.pieces.front().map_or(0, |(from, n)| from + n - s.at),
            None => 1 << 30,
        };
        if self.left == 0 {
            return Ok(&[]);
        }
        let b = self.src.fill_buf()?;
        if b.is_empty() {
            return Err(ReadError::Truncated);
        }
        Ok(&b[..b.len().min(self.left.min(most) as usize)])
    }

    /// How many zeros come next that the archive leaves out.
    pub fn hole(&mut self) -> u64 {
        let Some(s) = &mut self.sparse else { return 0 };
        while s.pieces.front().is_some_and(|(from, n)| s.at >= from + n) {
            s.pieces.pop_front();
        }
        s.pieces.front().map_or(s.size, |p| p.0).saturating_sub(s.at)
    }

    /// Pass over that many of them.
    pub fn pass(&mut self, n: u64) {
        if let Some(s) = &mut self.sparse {
            s.at += n;
        }
    }

    /// `n` bytes of that piece are dealt with.
    pub fn used(&mut self, n: usize) {
        let hole = self.hole();
        self.pass(n as u64);
        if hole > 0 {
            return;
        }
        self.src.consume(n);
        self.pos += n as u64;
        self.left -= n as u64;
    }

    /// The contents, or what is left of them. After an error `v` has what
    /// there was.
    pub fn all(&mut self, v: &mut Vec<u8>) -> Result<(), ReadError> {
        v.reserve(self.sparse.as_ref().map_or(self.left, |s| s.size).min(16 << 20) as usize);
        loop {
            let b = self.data()?;
            let n = b.len();
            if n == 0 {
                break;
            }
            v.extend_from_slice(b);
            self.used(n);
        }
        Ok(())
    }

    fn skip(&mut self, n: u64) -> Result<(), ReadError> {
        let k = self.src.skip(n)?;
        self.pos += k;
        if k < n { Err(ReadError::Truncated) } else { Ok(()) }
    }

    /// Up to a block; less only at the end.
    fn block(&mut self) -> Result<([u8; BLOCK], usize), ReadError> {
        let mut h = [0; BLOCK];
        let mut n = 0;
        while n < BLOCK {
            let b = self.src.fill_buf()?;
            if b.is_empty() {
                break;
            }
            let k = b.len().min(BLOCK - n);
            h[n..n + k].copy_from_slice(&b[..k]);
            self.src.consume(k);
            n += k;
        }
        self.pos += n as u64;
        Ok((h, n))
    }

    /// Read the rest after the last member, so that what sends it isn't cut
    /// off and its errors are noticed. Returns the archive's size.
    pub fn finish(&mut self) -> Result<u64, ReadError> {
        self.pos += self.src.skip(u64::MAX - self.pos)?;
        Ok(self.pos)
    }

    /// The next member, passing over what is left of this one. After an
    /// error other than `Io` and `Truncated` it can go on.
    pub fn next(&mut self) -> Result<Option<Entry>, ReadError> {
        let mut long_name: Option<String> = None;
        let mut long_link: Option<String> = None;
        let mut pax: Vec<(String, String)> = Vec::new();
        self.sparse = None;
        loop {
            let left = std::mem::take(&mut self.left) + std::mem::take(&mut self.pad);
            self.skip(left)?;
            let at = self.pos;
            let (h, n) = self.block()?;
            if n < BLOCK {
                return if at == 0 { Err(ReadError::Short) } else { Ok(None) };
            }
            if h == [0; BLOCK] {
                if self.ignore_zeros {
                    continue;
                }
                let (h, n) = self.block()?;
                return if n < BLOCK || h != [0; BLOCK] { Err(ReadError::LoneZero(at / BLOCK as u64 + 1)) } else { Ok(None) };
            }
            let bad = if self.found { ReadError::Bad } else { ReadError::NotTar };
            if !checksum_ok(&h) {
                return Err(bad);
            }
            let Some(size) = octal(&h[124..136]) else { return Err(bad) };
            self.found = true;
            let flag = h[156];
            self.left = size;
            self.pad = size.wrapping_neg() % BLOCK as u64;
            if matches!(flag, b'L' | b'K' | b'x' | b'g') {
                if size > 64 << 20 {
                    self.left = 0;
                    self.pad = 0;
                    return Err(ReadError::Bad);
                }
                let mut data = Vec::new();
                self.all(&mut data)?;
                match flag {
                    b'L' => long_name = Some(cstr(&data)),
                    b'K' => long_link = Some(cstr(&data)),
                    b'x' => pax = pax_records(&data),
                    _ => self.global = pax_records(&data),
                }
                continue;
            }
            let magic = &h[257..263];
            let ustar = magic == b"ustar\0" || magic == b"ustar ";
            let mut path = cstr(&h[0..100]);
            if ustar && magic == b"ustar\0" {
                let prefix = cstr(&h[345..500]);
                if !prefix.is_empty() {
                    path = format!("{prefix}/{path}");
                }
            }
            let mut e = Entry {
                path,
                kind: match flag {
                    b'0' | 0 | b'7' | b'S' => Kind::File,
                    b'1' => Kind::Hardlink,
                    b'2' => Kind::Symlink,
                    b'3' => Kind::CharDev,
                    b'4' => Kind::BlockDev,
                    b'5' | b'D' => Kind::Dir,
                    b'6' => Kind::Fifo,
                    c => Kind::Other(c),
                },
                mode: octal(&h[100..108]).unwrap_or(0) as u32,
                uid: octal(&h[108..116]).unwrap_or(0),
                gid: octal(&h[116..124]).unwrap_or(0),
                size,
                mtime: octal(&h[136..148]).unwrap_or(0) as i64,
                link: cstr(&h[157..257]),
                uname: if ustar { cstr(&h[265..297]) } else { String::new() },
                gname: if ustar { cstr(&h[297..329]) } else { String::new() },
                devmajor: if ustar { octal(&h[329..337]).unwrap_or(0) as u32 } else { 0 },
                devminor: if ustar { octal(&h[337..345]).unwrap_or(0) as u32 } else { 0 },
            };
            if let Some(n) = long_name.take() {
                e.path = n;
            }
            if let Some(l) = long_link.take() {
                e.link = l;
            }
            for (k, v) in self.global.iter().chain(pax.iter()) {
                match k.as_str() {
                    "path" => e.path = v.clone(),
                    "linkpath" => e.link = v.clone(),
                    "size" => {
                        if let Ok(s) = v.parse::<u64>() {
                            e.size = s;
                        }
                    }
                    "mtime" => {
                        if let Ok(t) = v.split('.').next().unwrap_or("0").parse::<i64>() {
                            e.mtime = t;
                        }
                    }
                    "uid" => e.uid = v.parse().unwrap_or(e.uid),
                    "gid" => e.gid = v.parse().unwrap_or(e.gid),
                    "uname" => e.uname = v.clone(),
                    "gname" => e.gname = v.clone(),
                    _ => {}
                }
            }
            // Old archives mark directories with a trailing slash. (Not one
            // that is only the end of what the header has of a long name.)
            if e.kind == Kind::File && e.path.ends_with('/') {
                e.kind = Kind::Dir;
            }
            // A link's size, if any, is that of what it links to.
            if e.kind == Kind::Hardlink {
                e.size = 0;
            }
            self.left = e.size;
            self.pad = e.size.wrapping_neg() % BLOCK as u64;
            if flag == b'S' {
                self.old_sparse(&h, &mut e)?;
            } else if e.kind == Kind::File && pax.iter().any(|(k, _)| k.starts_with("GNU.sparse.")) {
                self.pax_sparse(&pax, &mut e)?;
            }
            return Ok(Some(e));
        }
    }
}

impl Reader<'_> {
    /// Where the pieces go is in the header and in blocks after it.
    fn old_sparse(&mut self, h: &[u8; BLOCK], e: &mut Entry) -> Result<(), ReadError> {
        let mut all = pieces(&h[386..482]).ok_or(ReadError::Bad)?;
        let mut more = h[482] != 0;
        while more {
            let (b, n) = self.block()?;
            if n < BLOCK {
                return Err(ReadError::Truncated);
            }
            all.extend(pieces(&b[..504]).ok_or(ReadError::Bad)?);
            more = b[504] != 0;
        }
        self.holes(all, octal(&h[483..495]), e)
    }

    /// The same as extended headers, in one of three versions.
    fn pax_sparse(&mut self, pax: &[(String, String)], e: &mut Entry) -> Result<(), ReadError> {
        let num = |s: &str| s.parse::<u64>().map_err(|_| ReadError::Bad);
        let (mut all, mut size, mut in_data) = (Vec::new(), None, false);
        for (k, v) in pax {
            match k.as_str() {
                "GNU.sparse.name" => e.path = v.clone(),
                "GNU.sparse.size" | "GNU.sparse.realsize" => size = Some(num(v)?),
                "GNU.sparse.offset" => all.push((num(v)?, 0)),
                "GNU.sparse.numbytes" => all.last_mut().ok_or(ReadError::Bad)?.1 = num(v)?,
                "GNU.sparse.map" => {
                    let n = v.split(',').filter(|s| !s.is_empty()).map(num).collect::<Result<Vec<_>, _>>()?;
                    all = n.chunks_exact(2).map(|p| (p[0], p[1])).collect();
                }
                "GNU.sparse.major" => in_data = num(v)? >= 1,
                _ => {}
            }
        }
        if in_data {
            // Lines before the contents: how many pieces, then two for each.
            let (mut text, mut lines, mut want) = (Vec::new(), 0, None);
            while want.is_none_or(|w| lines < w) {
                let (b, n) = self.block()?;
                if n < BLOCK {
                    return Err(ReadError::Truncated);
                }
                self.left = self.left.checked_sub(BLOCK as u64).ok_or(ReadError::Bad)?;
                lines += b.iter().filter(|&&c| c == b'\n').count() as u64;
                text.extend_from_slice(&b);
                if want.is_none() && lines > 0 {
                    let first = text.split(|&c| c == b'\n').next().unwrap_or_default();
                    let count = num(&String::from_utf8_lossy(first))?;
                    want = Some(count.checked_mul(2).and_then(|n| n.checked_add(1)).ok_or(ReadError::Bad)?);
                }
            }
            let text = String::from_utf8_lossy(&text);
            let n = text.split('\n').skip(1).take(want.unwrap_or(1) as usize - 1).map(num).collect::<Result<Vec<_>, _>>()?;
            all = n.chunks_exact(2).map(|p| (p[0], p[1])).collect();
        }
        self.holes(all, size, e)
    }

    fn holes(&mut self, pieces: Vec<(u64, u64)>, size: Option<u64>, e: &mut Entry) -> Result<(), ReadError> {
        let size = size.ok_or(ReadError::Bad)?;
        // One after the other, in the file, and as much as there is here.
        let (mut end, mut sum) = (0u64, 0u64);
        for (from, n) in &pieces {
            if *from < end {
                return Err(ReadError::Bad);
            }
            end = from.checked_add(*n).ok_or(ReadError::Bad)?;
            sum += n;
        }
        if end > size || sum != self.left {
            return Err(ReadError::Bad);
        }
        e.size = size;
        self.sparse = Some(Sparse { pieces: pieces.into(), at: 0, size });
        Ok(())
    }
}

// ------------------------------------------------------------ writing

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Gnu,
    Ustar,
    Pax,
    V7,
}

fn put_str(h: &mut [u8], off: usize, len: usize, s: &str) {
    let b = s.as_bytes();
    let n = b.len().min(len);
    h[off..off + n].copy_from_slice(&b[..n]);
}

/// Octal with leading zeros and a NUL; base-256 when it does not fit
/// (GNU format) — returns false if it cannot be stored.
fn put_num(h: &mut [u8], off: usize, len: usize, v: u64, gnu: bool) -> bool {
    let s = format!("{:0w$o}", v, w = len - 1);
    if s.len() <= len - 1 {
        put_str(h, off, len, &s);
        h[off + len - 1] = 0;
        return true;
    }
    if !gnu {
        return false;
    }
    let field = &mut h[off..off + len];
    field.fill(0);
    let mut x = v;
    for k in (1..len).rev() {
        field[k] = x as u8;
        x >>= 8;
    }
    field[0] = 0x80;
    true
}

fn finish_header(h: &mut [u8; BLOCK]) {
    h[148..156].fill(b' ');
    let sum: u64 = h.iter().map(|&b| b as u64).sum();
    let s = format!("{sum:06o}");
    put_str(h, 148, 6, &s);
    h[154] = 0;
    h[155] = b' ';
}

fn pax_record(k: &str, v: &str) -> String {
    // "LEN key=value\n" where LEN counts itself.
    let body = format!(" {k}={v}\n");
    let mut n = body.len() + 1;
    loop {
        let t = n.to_string().len() + body.len();
        if t == n {
            break;
        }
        n = t;
    }
    format!("{n}{body}")
}

fn raw_header(name: &str, e: &Entry, fmt: Format, flag: u8, size: u64) -> [u8; BLOCK] {
    let gnu = fmt == Format::Gnu;
    let mut h = [0u8; BLOCK];
    put_str(&mut h, 0, 100, name);
    put_num(&mut h, 100, 8, e.mode as u64 & 0o7777, gnu);
    put_num(&mut h, 108, 8, e.uid, gnu);
    put_num(&mut h, 116, 8, e.gid, gnu);
    put_num(&mut h, 124, 12, size, gnu);
    put_num(&mut h, 136, 12, e.mtime.max(0) as u64, gnu);
    h[156] = flag;
    put_str(&mut h, 157, 100, &e.link);
    match fmt {
        Format::Gnu => h[257..265].copy_from_slice(b"ustar  \0"),
        Format::Ustar | Format::Pax => h[257..265].copy_from_slice(b"ustar\x0000"),
        Format::V7 => {}
    }
    if fmt != Format::V7 {
        put_str(&mut h, 265, 32, &e.uname);
        put_str(&mut h, 297, 32, &e.gname);
        if matches!(e.kind, Kind::CharDev | Kind::BlockDev) {
            put_num(&mut h, 329, 8, e.devmajor as u64, gnu);
            put_num(&mut h, 337, 8, e.devminor as u64, gnu);
        }
    }
    h
}

/// Split a long path into ustar prefix (<= 155) and name (<= 100).
fn ustar_split(p: &str) -> Option<(String, String)> {
    if p.len() <= 100 {
        return Some((String::new(), p.to_string()));
    }
    let b = p.as_bytes();
    for i in (0..b.len().min(156)).rev() {
        if b[i] == b'/' && b.len() - i - 1 <= 100 && i > 0 {
            return Some((p[..i].to_string(), p[i + 1..].to_string()));
        }
    }
    None
}

#[derive(Debug)]
pub enum WriteError {
    TooLong(String),
}

/// Append the header block(s) for `e` (whose contents follow separately).
pub fn write_header(out: &mut Vec<u8>, e: &Entry, fmt: Format) -> Result<(), WriteError> {
    let flag = e.kind.flag();
    let size = if e.kind == Kind::File { e.size } else { 0 };
    match fmt {
        Format::Gnu => {
            for (data, f) in [(&e.link, b'K'), (&e.path, b'L')] {
                if data.len() >= 100 {
                    let mut le = e.clone();
                    le.mode = 0;
                    le.uid = 0;
                    le.gid = 0;
                    le.mtime = 0;
                    le.link = String::new();
                    le.uname = "root".into();
                    le.gname = "root".into();
                    let mut h = raw_header("././@LongLink", &le, fmt, f, data.len() as u64 + 1);
                    finish_header(&mut h);
                    out.extend_from_slice(&h);
                    let mut d = data.as_bytes().to_vec();
                    d.push(0);
                    d.resize(d.len().div_ceil(BLOCK) * BLOCK, 0);
                    out.extend_from_slice(&d);
                }
            }
            let mut h = raw_header(&e.path, e, fmt, flag, size);
            finish_header(&mut h);
            out.extend_from_slice(&h);
        }
        Format::Ustar | Format::V7 => {
            let (prefix, name) = if fmt == Format::Ustar { ustar_split(&e.path).ok_or_else(|| WriteError::TooLong(e.path.clone()))? } else if e.path.len() <= 100 { (String::new(), e.path.clone()) } else { return Err(WriteError::TooLong(e.path.clone())) };
            if e.link.len() > 100 {
                return Err(WriteError::TooLong(e.link.clone()));
            }
            let mut h = raw_header(&name, e, fmt, flag, size);
            put_str(&mut h, 345, 155, &prefix);
            finish_header(&mut h);
            out.extend_from_slice(&h);
        }
        Format::Pax => {
            let mut recs = String::new();
            let split = ustar_split(&e.path);
            if split.is_none() || !e.path.is_ascii() {
                recs.push_str(&pax_record("path", &e.path));
            }
            if e.link.len() > 100 || !e.link.is_ascii() {
                recs.push_str(&pax_record("linkpath", &e.link));
            }
            if size >= 0o77777777777 {
                recs.push_str(&pax_record("size", &size.to_string()));
            }
            if !recs.is_empty() {
                let mut pe = e.clone();
                pe.link = String::new();
                let dir = e.path.rsplit_once('/').map(|x| x.0).unwrap_or(".");
                let base = e.path.rsplit('/').next().unwrap_or("");
                let pname: String = format!("{dir}/PaxHeaders/{base}").chars().take(99).collect();
                let mut h = raw_header(&pname, &pe, fmt, b'x', recs.len() as u64);
                finish_header(&mut h);
                out.extend_from_slice(&h);
                let mut d = recs.into_bytes();
                d.resize(d.len().div_ceil(BLOCK) * BLOCK, 0);
                out.extend_from_slice(&d);
            }
            let (prefix, name) = split.unwrap_or_else(|| (String::new(), e.path.chars().take(100).collect()));
            let mut le = e.clone();
            if le.link.len() > 100 {
                le.link = le.link.chars().take(100).collect();
            }
            let mut h = raw_header(&name, &le, fmt, flag, size.min(0o77777777777));
            put_str(&mut h, 345, 155, &prefix);
            finish_header(&mut h);
            out.extend_from_slice(&h);
        }
    }
    Ok(())
}

/// What ends an archive of `len` bytes: two blocks of zeros, then more up
/// to the record size (GNU tar's default of 10 KiB).
pub fn end(len: u64) -> Vec<u8> {
    let rec = 20 * BLOCK as u64;
    vec![0; ((len + 2 * BLOCK as u64).next_multiple_of(rec) - len) as usize]
}
