//! tar archives: reading (v7, ustar, GNU long names, pax extended
//! headers, base-256 numbers) and writing (GNU, ustar or pax format).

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
    /// Byte range of the contents within the archive.
    pub data: std::ops::Range<usize>,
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
    let n = f.iter().position(|&b| b == 0).unwrap_or(f.len());
    String::from_utf8_lossy(&f[..n]).into_owned()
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
        if n == 0 || i + n > data.len() {
            break;
        }
        let rec = &data[i + sp + 1..i + n - 1];
        if let Some(eq) = rec.iter().position(|&b| b == b'=') {
            out.push((String::from_utf8_lossy(&rec[..eq]).into_owned(), String::from_utf8_lossy(&rec[eq + 1..]).into_owned()));
        }
        i += n;
    }
    out
}

#[derive(Debug)]
pub enum ReadError {
    /// Not a tar archive at all (first header bad).
    NotTar,
    /// A header in the middle is bad.
    Corrupt(usize),
    Truncated,
}

/// All entries of an archive. Stops at the end-of-archive blocks.
pub fn read(b: &[u8]) -> Result<Vec<Entry>, ReadError> {
    if !b.is_empty() && b.len() < BLOCK {
        return Err(ReadError::NotTar);
    }
    let mut out = Vec::new();
    let mut i = 0;
    let mut long_name: Option<String> = None;
    let mut long_link: Option<String> = None;
    let mut pax: Vec<(String, String)> = Vec::new();
    let mut global: Vec<(String, String)> = Vec::new();
    while i + BLOCK <= b.len() {
        let h = &b[i..i + BLOCK];
        if h.iter().all(|&c| c == 0) {
            break;
        }
        if !checksum_ok(h) {
            return Err(if i == 0 { ReadError::NotTar } else { ReadError::Corrupt(i) });
        }
        let size = octal(&h[124..136]).ok_or(ReadError::Corrupt(i))?;
        let flag = h[156];
        let data_start = i + BLOCK;
        let data_end = data_start.checked_add(size as usize).ok_or(ReadError::Truncated)?;
        if data_end > b.len() {
            return Err(ReadError::Truncated);
        }
        let next = data_start + (size as usize).div_ceil(BLOCK) * BLOCK;
        let data = &b[data_start..data_end];
        match flag {
            b'L' => {
                long_name = Some(cstr(data));
                i = next;
                continue;
            }
            b'K' => {
                long_link = Some(cstr(data));
                i = next;
                continue;
            }
            b'x' => {
                pax = pax_records(data);
                i = next;
                continue;
            }
            b'g' => {
                global = pax_records(data);
                i = next;
                continue;
            }
            _ => {}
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
                b'0' | 0 | b'7' => Kind::File,
                b'1' => Kind::Hardlink,
                b'2' => Kind::Symlink,
                b'3' => Kind::CharDev,
                b'4' => Kind::BlockDev,
                b'5' => Kind::Dir,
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
            data: data_start..data_end,
        };
        // Old archives mark directories with a trailing slash.
        if e.kind == Kind::File && e.path.ends_with('/') {
            e.kind = Kind::Dir;
        }
        if let Some(n) = long_name.take() {
            e.path = n;
        }
        if let Some(l) = long_link.take() {
            e.link = l;
        }
        for (k, v) in global.iter().chain(pax.iter()) {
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
        pax.clear();
        // A pax size overrides the header's: recompute the data range.
        let next = if e.size != size {
            let end = data_start + e.size as usize;
            if end > b.len() {
                return Err(ReadError::Truncated);
            }
            e.data = data_start..end;
            data_start + (e.size as usize).div_ceil(BLOCK) * BLOCK
        } else {
            next
        };
        if matches!(e.kind, Kind::Dir | Kind::Symlink | Kind::Hardlink) {
            e.data = data_start..data_start;
        }
        out.push(e);
        i = next;
    }
    Ok(out)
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

/// Append file contents padded to a block.
pub fn write_data(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(data);
    let pad = (BLOCK - data.len() % BLOCK) % BLOCK;
    out.resize(out.len() + pad, 0);
}

/// End of archive: two zero blocks, then padding to the record size
/// (GNU tar's default 10 KiB record).
pub fn finish(out: &mut Vec<u8>) {
    out.resize(out.len() + 2 * BLOCK, 0);
    let rec = 20 * BLOCK;
    let pad = (rec - out.len() % rec) % rec;
    out.resize(out.len() + pad, 0);
}
