//! tar and zip readers (enough for conda packages: `.conda` is a stored
//! zip of zstd-compressed tars, `.tar.bz2` a bzip2-compressed tar).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    Hardlink,
}

pub struct Entry<'a> {
    pub path: String,
    pub kind: Kind,
    pub mode: u32,
    pub link: String,
    pub data: &'a [u8],
}

fn octal(f: &[u8]) -> u64 {
    if f.first().is_some_and(|b| b & 0x80 != 0) {
        // base-256 (GNU) for large values
        return f[1..].iter().fold((f[0] & 0x7f) as u64, |a, &b| (a << 8) | b as u64);
    }
    let s = String::from_utf8_lossy(f);
    u64::from_str_radix(s.trim_matches(|c: char| c == '\0' || c == ' '), 8).unwrap_or(0)
}

fn cstr(f: &[u8]) -> String {
    let n = f.iter().position(|&b| b == 0).unwrap_or(f.len());
    String::from_utf8_lossy(&f[..n]).into_owned()
}

/// Parse a pax extended header's records; returns `path` and `linkpath`.
fn pax(data: &[u8]) -> (Option<String>, Option<String>) {
    let (mut path, mut link) = (None, None);
    let mut i = 0;
    while i < data.len() {
        let Some(sp) = data[i..].iter().position(|&b| b == b' ') else { break };
        let n: usize = std::str::from_utf8(&data[i..i + sp]).ok().and_then(|s| s.parse().ok()).unwrap_or(0);
        if n < sp + 2 || i + n > data.len() {
            break;
        }
        let rec = &data[i + sp + 1..i + n - 1];
        if let Some(eq) = rec.iter().position(|&b| b == b'=') {
            let (k, v) = (&rec[..eq], String::from_utf8_lossy(&rec[eq + 1..]).into_owned());
            match k {
                b"path" => path = Some(v),
                b"linkpath" => link = Some(v),
                _ => {}
            }
        }
        i += n;
    }
    (path, link)
}

pub fn tar_entries(b: &[u8]) -> Result<Vec<Entry<'_>>, String> {
    let mut out = Vec::new();
    let mut i = 0;
    let (mut long_name, mut long_link): (Option<String>, Option<String>) = (None, None);
    while i + 512 <= b.len() {
        let h = &b[i..i + 512];
        if h.iter().all(|&x| x == 0) {
            break;
        }
        let size = octal(&h[124..136]) as usize;
        let tflag = h[156];
        let start = i + 512;
        if start + size > b.len() {
            return Err("tar: truncated entry".into());
        }
        let data = &b[start..start + size];
        i = start + size.div_ceil(512) * 512;
        match tflag {
            b'L' => {
                long_name = Some(cstr(data));
                continue;
            }
            b'K' => {
                long_link = Some(cstr(data));
                continue;
            }
            b'x' => {
                let (p, l) = pax(data);
                if p.is_some() {
                    long_name = p;
                }
                if l.is_some() {
                    long_link = l;
                }
                continue;
            }
            b'g' => continue,
            _ => {}
        }
        let mut path = cstr(&h[0..100]);
        if &h[257..262] == b"ustar" {
            let prefix = cstr(&h[345..500]);
            if !prefix.is_empty() {
                path = format!("{prefix}/{path}");
            }
        }
        if let Some(n) = long_name.take() {
            path = n;
        }
        let link = long_link.take().unwrap_or_else(|| cstr(&h[157..257]));
        let kind = match tflag {
            b'5' => Kind::Dir,
            b'2' => Kind::Symlink,
            b'1' => Kind::Hardlink,
            _ => Kind::File,
        };
        let path = path.trim_start_matches("./").to_string();
        out.push(Entry { path, kind, mode: octal(&h[100..108]) as u32, link, data });
    }
    Ok(out)
}

/// Zip members (stored or deflated): (name, data).
pub fn zip_entries(b: &[u8]) -> Result<Vec<(String, std::borrow::Cow<'_, [u8]>)>, String> {
    let le16 = |p: usize| b[p] as usize | (b[p + 1] as usize) << 8;
    let le32 = |p: usize| le16(p) | le16(p + 2) << 16;
    // End of central directory: scan back over a possible comment.
    let min = b.len().saturating_sub(22 + 65535);
    let mut eocd = None;
    let mut p = b.len().saturating_sub(22);
    loop {
        if b.len() >= 22 && b[p..p + 4] == [0x50, 0x4b, 0x05, 0x06] {
            eocd = Some(p);
            break;
        }
        if p == min || p == 0 {
            break;
        }
        p -= 1;
    }
    let e = eocd.ok_or("zip: no end of central directory")?;
    let n = le16(e + 10);
    let mut cd = le32(e + 16);
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        if cd + 46 > b.len() || b[cd..cd + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return Err("zip: bad central directory".into());
        }
        let method = le16(cd + 10);
        let mut csize = le32(cd + 20);
        let usize_ = le32(cd + 24);
        let nlen = le16(cd + 28);
        let xlen = le16(cd + 30);
        let clen = le16(cd + 32);
        let mut off = le32(cd + 42);
        if cd + 46 + nlen + xlen > b.len() {
            return Err("zip: bad central directory".into());
        }
        let name = String::from_utf8_lossy(&b[cd + 46..cd + 46 + nlen]).into_owned();
        // ZIP64: 0xFFFFFFFF fields live in extra field 0x0001, in order.
        let mut x = cd + 46 + nlen;
        let xend = x + xlen;
        while x + 4 <= xend {
            let (id, sz) = (le16(x), le16(x + 2));
            if id == 1 {
                let mut q = x + 4;
                let le64 = |p: usize| le32(p) | le32(p + 4) << 32;
                if usize_ == 0xFFFF_FFFF && q + 8 <= xend {
                    q += 8;
                }
                if csize == 0xFFFF_FFFF && q + 8 <= xend {
                    csize = le64(q);
                    q += 8;
                }
                if off == 0xFFFF_FFFF && q + 8 <= xend {
                    off = le64(q);
                }
            }
            x += 4 + sz;
        }
        cd += 46 + nlen + xlen + clen;
        if method != 0 && method != 8 {
            return Err(format!("zip: {name}: compression method {method} is not supported"));
        }
        if off + 30 > b.len() {
            return Err("zip: bad local header offset".into());
        }
        let data_start = off + 30 + le16(off + 26) + le16(off + 28);
        if data_start + csize > b.len() {
            return Err(format!("zip: {name}: truncated"));
        }
        let raw = &b[data_start..data_start + csize];
        if method == 8 {
            let (d, _) = qcore::deflate::inflate(raw).map_err(|e| format!("zip: {name}: {e}"))?;
            out.push((name, std::borrow::Cow::Owned(d)));
        } else {
            out.push((name, std::borrow::Cow::Borrowed(raw)));
        }
    }
    Ok(out)
}
