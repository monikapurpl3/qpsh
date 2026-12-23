//! Archive members as targets and prerequisites: `lib.a(x.o)`.

use std::collections::HashMap;
use std::io::{Error, ErrorKind, Read, Result, Seek, SeekFrom, Write};
use std::path::Path;

/// A member's date has whole seconds only: it may be as late as the end of
/// its second.
pub const DATE_SLACK: i128 = 999_999_999;

pub struct Member {
    pub name: String,
    pub date: i64,
    /// Where its header is in the archive.
    at: u64,
}

/// `lib.a(x.o)` -> (`lib.a`, `x.o`).
pub fn split(name: &str) -> Option<(&str, &str)> {
    let inner = name.strip_suffix(')')?;
    let p = inner.find('(').filter(|&p| p > 0)?;
    Some((&inner[..p], &inner[p + 1..]))
}

/// The member of `lib.a(x.o)`, other names as they are: `$^`, `$?`...
pub fn member(name: &str) -> &str {
    split(name).map_or(name, |(_, m)| m)
}

/// Whether [`join_groups`] has something to do: a `(` with a blank before
/// its `)`. The `.d` files of compilers are full of `Program Files (x86)`.
pub fn has_group(s: &str) -> bool {
    s.match_indices('(').any(|(p, _)| p > 0 && s[p + 1..].find([')', ' ', '\t']).is_some_and(|e| s.as_bytes()[p + 1 + e] != b')'))
}

/// Put `lib.a(x.o y.o)`, which was split at the blanks, together as
/// `lib.a(x.o)` and `lib.a(y.o)`.
pub fn join_groups(words: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(words.len());
    // The archive and its parenthesis, while in a group.
    let mut open: Option<String> = None;
    for (i, w) in words.iter().enumerate() {
        let mut inner = w.as_str();
        if open.is_none() {
            match w.find('(') {
                Some(p) if p > 0 && !w.ends_with(')') && words[i + 1..].iter().any(|w| w.ends_with(')')) => {
                    open = Some(w[..=p].to_string());
                    inner = &w[p + 1..];
                }
                _ => {
                    out.push(w.clone());
                    continue;
                }
            }
        }
        let last = inner.ends_with(')');
        let inner = inner.strip_suffix(')').unwrap_or(inner);
        if let Some(archive) = open.as_ref().filter(|_| !inner.is_empty()) {
            out.push(format!("{archive}{inner})"));
        }
        if last {
            open = None;
        }
    }
    out
}

fn base(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name)
}

/// The members of an archive: Unix (GNU and BSD names), thin, or a .lib.
pub fn members(p: &Path) -> Result<Vec<Member>> {
    let bad = || Error::from(ErrorKind::InvalidData);
    let mut f = std::io::BufReader::with_capacity(4096, std::fs::File::open(p)?);
    let mut magic = [0u8; 8];
    f.read_exact(&mut magic).map_err(|_| bad())?;
    let thin = &magic == b"!<thin>\n";
    if !thin && &magic != b"!<arch>\n" {
        return Err(bad());
    }
    let len = f.get_ref().metadata()?.len();
    let mut out = Vec::new();
    let mut long: Vec<u8> = Vec::new();
    let mut at = 8u64;
    while at + 60 <= len {
        let mut h = [0u8; 60];
        f.read_exact(&mut h)?;
        if &h[58..] != b"`\n" {
            return Err(bad());
        }
        let field = |a: usize, b: usize| String::from_utf8_lossy(&h[a..b]).trim_end().to_string();
        let size: u64 = field(48, 58).parse().map_err(|_| bad())?;
        let raw = field(0, 16);
        let mut read = 0;
        let mut name = None;
        if raw == "//" {
            long = vec![0; size.min(len - at) as usize];
            f.read_exact(&mut long)?;
            read = long.len() as u64;
        } else if let Some(n) = raw.strip_prefix("#1/").and_then(|n| n.parse::<u64>().ok()) {
            let mut b = vec![0; n.min(size).min(len - at) as usize];
            f.read_exact(&mut b)?;
            read = b.len() as u64;
            name = Some(String::from_utf8_lossy(&b).trim_end_matches('\0').to_string());
        } else if let Some(n) = raw.strip_prefix('/') {
            if let Some(s) = n.parse::<usize>().ok().and_then(|n| long.get(n..)) {
                let end = s.iter().position(|&c| c == b'\n' || c == 0).unwrap_or(s.len());
                name = Some(String::from_utf8_lossy(&s[..end]).trim_end_matches('/').to_string());
            }
        } else {
            name = Some(raw.strip_suffix('/').unwrap_or(&raw).to_string());
        }
        // A thin archive only has the headers of its members.
        let data = if thin && name.is_some() { 0 } else { size + size % 2 };
        if let Some(name) = name.filter(|n| !n.starts_with("__.SYMDEF")) {
            out.push(Member { name: base(&name).to_string(), date: field(16, 28).parse().unwrap_or(0), at });
        }
        f.seek_relative(data as i64 - read as i64)?;
        at += 60 + data;
    }
    Ok(out)
}

/// Member name -> date. Names that only differ in case find each other.
pub fn dates(p: &Path) -> HashMap<String, i64> {
    let list = members(p).unwrap_or_default();
    let mut map = HashMap::with_capacity(list.len());
    for m in list.iter().rev() {
        map.insert(m.name.clone(), m.date);
    }
    for m in &list {
        map.entry(m.name.to_lowercase()).or_insert(m.date);
    }
    map
}

pub fn date_in(dates: &HashMap<String, i64>, member: &str) -> Option<i64> {
    let m = base(member);
    dates.get(m).or_else(|| dates.get(&m.to_lowercase())).copied()
}

/// `make -t`: give a member the current time.
pub fn touch(p: &Path, archive: &str, member: &str) -> std::result::Result<(), String> {
    let fail = |e: Error| match e.kind() {
        ErrorKind::NotFound => format!("touch: Archive '{archive}' does not exist"),
        ErrorKind::InvalidData | ErrorKind::UnexpectedEof => format!("touch: '{archive}' is not a valid archive"),
        _ => format!("touch: {archive}: {}", qcore::strerror(&e)),
    };
    let list = members(p).map_err(fail)?;
    let same = |m: &&Member| m.name == base(member);
    let found = list.iter().find(same).or_else(|| list.iter().find(|m| m.name.eq_ignore_ascii_case(base(member))));
    let Some(m) = found else { return Err(format!("touch: Member '{member}' does not exist in '{archive}'")) };
    let now = qcore::file_time_now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut f = std::fs::OpenOptions::new().write(true).open(p).map_err(fail)?;
    f.seek(SeekFrom::Start(m.at + 16)).and_then(|_| f.write_all(format!("{now:<12}").as_bytes())).map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn groups(s: &str) -> String {
        join_groups(s.split(' ').map(String::from).collect()).join(" ")
    }

    #[test]
    fn names() {
        assert_eq!(split("d/lib.a(e/x.o)"), Some(("d/lib.a", "e/x.o")));
        assert_eq!((split("(x.o)"), split("x)"), split("lib.a(x.o"), split("x.o")), (None, None, None, None));
        assert_eq!(groups("a lib.a(x.o y.o z.o) b"), "a lib.a(x.o) lib.a(y.o) lib.a(z.o) b");
        assert_eq!(groups("lib.a( x.o y.o ) l(z)"), "lib.a(x.o) lib.a(y.o) l(z)");
        assert_eq!(groups("lib.a(x.o y.o"), "lib.a(x.o y.o");
        assert_eq!(groups("(%.o %.p)"), "(%.o %.p)");
        for (s, want) in [("a.a(x y)", true), ("a.a( x)", true), ("b a.a(x) c", false), ("C:/Program\\ Files\\ (x86)/a.h b.h", false), ("(%.o %.p)", false)] {
            assert_eq!(has_group(s), want, "{s}");
        }
    }

    #[test]
    fn formats() {
        let dir = std::env::temp_dir().join(format!("qmake-ar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let head = |name: &str, date: i64, size: usize| format!("{name:<16}{date:<12}{:<6}{:<6}{:<8}{size:<10}`\n", 0, 0, 644);
        let long = "a_name_of_more_than_16.o/\n";
        let gnu = format!("!<arch>\n{}abcd{}{long}{}xyz\n{}12", head("/", 0, 4), head("//", 0, long.len()), head("/0", 5, 3), head("b.o/", 7, 2));
        let bsd = format!("!<arch>\n{}long name.o\0{}{}", head("#1/12", 9, 14), "zz", head("c.o", 8, 0));
        let lib = format!("!<arch>\n{}d\\one_long_name.obj\0{}q\n", head("//", 0, 20), head("/0", 3, 1));
        let thin = format!("!<thin>\n{}{long}{}{}", head("//", 0, long.len()), head("/0", 4, 999), head("t.o/", 6, 5));
        let show = |name: &str, data: &str| {
            let p = dir.join(name);
            std::fs::write(&p, data).unwrap();
            members(&p).map(|v| v.iter().map(|m| format!("{}={}", m.name, m.date)).collect::<Vec<_>>().join(" ")).map_err(|e| e.kind())
        };
        assert_eq!(show("gnu", &gnu).unwrap(), "a_name_of_more_than_16.o=5 b.o=7");
        assert_eq!(show("bsd", &bsd).unwrap(), "long name.o=9 c.o=8");
        assert_eq!(show("lib", &lib).unwrap(), "one_long_name.obj=3");
        assert_eq!(show("thin", &thin).unwrap(), "a_name_of_more_than_16.o=4 t.o=6");
        assert_eq!(show("text", "hello, world\n"), Err(ErrorKind::InvalidData));
        assert_eq!(show("empty", "!<arch>\n").unwrap(), "");
        let p = dir.join("gnu");
        assert_eq!((date_in(&dates(&p), "x/B.O"), date_in(&dates(&p), "c.o")), (Some(7), None));
        touch(&p, "gnu", "b.o").unwrap();
        assert!(date_in(&dates(&p), "b.o").unwrap() > 1_700_000_000);
        assert_eq!(date_in(&dates(&p), "a_name_of_more_than_16.o"), Some(5));
        assert_eq!(touch(&p, "gnu", "c.o").unwrap_err(), "touch: Member 'c.o' does not exist in 'gnu'");
        for f in ["gnu", "bsd", "lib", "thin", "text", "empty"] {
            std::fs::remove_file(dir.join(f)).unwrap();
        }
        std::fs::remove_dir(&dir).unwrap();
    }
}
