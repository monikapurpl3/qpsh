//! `ls`, `dir`, `vdir`.

use std::cmp::Ordering;
use std::fs::{self, Metadata};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::common::{self, Ctx, Getopt, HELP, HasArg, LongOpt, VERSION_OPT, lo, squote};
use crate::meta::{self, ExecCheck};
use crate::time::{self, Zone};

pub const APPLETS: &[(&str, crate::common::Applet)] = &[("ls", ls), ("dir", dir), ("vdir", vdir)];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Name,
    Time,
    Size,
    Ext,
    Version,
    None,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fmt {
    Long,
    One,
    Cols,
    Across,
    Commas,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    None,
    Slash,
    FileType,
    All,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Quote {
    Literal,
    /// As it is, but `?` for control characters.
    Mark,
    Shell,
    C,
    Escape,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimeKind {
    Mod,
    Access,
    Change,
    Birth,
}

struct Opts {
    all: bool,
    almost: bool,
    dirs_self: bool,
    recursive: bool,
    reverse: bool,
    sort: Sort,
    time: TimeKind,
    fmt: Fmt,
    class: Class,
    inode: bool,
    blocks: bool,
    human: bool,
    si: bool,
    color: bool,
    group_dirs: bool,
    time_style: String,
    numeric: bool,
    show_owner: bool,
    show_group: bool,
    deref: bool,
    deref_cmd: bool,
    width: usize,
    quote: Quote,
    links: bool,
    ignore: Vec<String>,
    hide: Vec<String>,
    ignore_backups: bool,
    case_fold: bool,
}

struct Ent {
    name: String,
    path: PathBuf,
    md: Option<Metadata>,
    /// Metadata of the link target (links only, when needed).
    tmd: Option<Metadata>,
    mode: u32,
    target: Option<String>,
}

impl Ent {
    fn is_dir(&self) -> bool {
        match &self.md {
            Some(m) => m.is_dir() || (m.file_type().is_symlink() && self.tmd.as_ref().map(|t| t.is_dir()).unwrap_or(false)),
            None => false,
        }
    }
    fn size(&self) -> u64 {
        self.md.as_ref().map(|m| if m.is_dir() { 0 } else { m.len() }).unwrap_or(0)
    }
    fn time(&self, k: TimeKind) -> (i64, u32) {
        match &self.md {
            Some(m) => match k {
                TimeKind::Mod | TimeKind::Change => meta::mtime(m),
                TimeKind::Access => meta::atime(m),
                TimeKind::Birth => meta::btime(m),
            },
            None => (0, 0),
        }
    }
}

// ---------------------------------------------------------------------------
// Colors
// ---------------------------------------------------------------------------

const DEFAULT_COLORS: &str = "rs=0:di=01;34:ln=01;36:mh=00:pi=40;33:so=01;35:do=01;35:bd=40;33;01:cd=40;33;01:or=40;31;01:mi=00:su=37;41:sg=30;43:ca=00:tw=30;42:ow=34;42:st=37;44:ex=01;32:\
*.tar=01;31:*.tgz=01;31:*.arc=01;31:*.arj=01;31:*.taz=01;31:*.lha=01;31:*.lz4=01;31:*.lzh=01;31:*.lzma=01;31:*.tlz=01;31:*.txz=01;31:*.tzo=01;31:*.t7z=01;31:*.zip=01;31:*.z=01;31:*.dz=01;31:*.gz=01;31:*.lrz=01;31:*.lz=01;31:*.lzo=01;31:*.xz=01;31:*.zst=01;31:*.tzst=01;31:*.bz2=01;31:*.bz=01;31:*.tbz=01;31:*.tbz2=01;31:*.tz=01;31:*.deb=01;31:*.rpm=01;31:*.jar=01;31:*.war=01;31:*.ear=01;31:*.sar=01;31:*.rar=01;31:*.alz=01;31:*.ace=01;31:*.zoo=01;31:*.cpio=01;31:*.7z=01;31:*.rz=01;31:*.cab=01;31:*.wim=01;31:*.swm=01;31:*.dwm=01;31:*.esd=01;31:*.msi=01;31:*.iso=01;31:\
*.jpg=01;35:*.jpeg=01;35:*.mjpg=01;35:*.mjpeg=01;35:*.gif=01;35:*.bmp=01;35:*.pbm=01;35:*.pgm=01;35:*.ppm=01;35:*.tga=01;35:*.xbm=01;35:*.xpm=01;35:*.tif=01;35:*.tiff=01;35:*.png=01;35:*.svg=01;35:*.svgz=01;35:*.mng=01;35:*.pcx=01;35:*.mov=01;35:*.mpg=01;35:*.mpeg=01;35:*.m2v=01;35:*.mkv=01;35:*.webm=01;35:*.webp=01;35:*.ogm=01;35:*.mp4=01;35:*.m4v=01;35:*.mp4v=01;35:*.vob=01;35:*.qt=01;35:*.nuv=01;35:*.wmv=01;35:*.asf=01;35:*.rm=01;35:*.rmvb=01;35:*.flc=01;35:*.avi=01;35:*.fli=01;35:*.flv=01;35:*.gl=01;35:*.dl=01;35:*.xcf=01;35:*.xwd=01;35:*.yuv=01;35:*.cgm=01;35:*.emf=01;35:*.ico=01;35:\
*.aac=00;36:*.au=00;36:*.flac=00;36:*.m4a=00;36:*.mid=00;36:*.midi=00;36:*.mka=00;36:*.mp3=00;36:*.mpc=00;36:*.ogg=00;36:*.ra=00;36:*.wav=00;36:*.oga=00;36:*.opus=00;36:*.spx=00;36:*.xspf=00;36";

struct Colors {
    keys: Vec<(String, String)>,
    exts: Vec<(String, String)>,
}

impl Colors {
    fn parse(spec: &str) -> Colors {
        let mut c = Colors { keys: Vec::new(), exts: Vec::new() };
        for item in spec.split(':') {
            let Some((k, v)) = item.split_once('=') else { continue };
            if let Some(e) = k.strip_prefix("*.") {
                c.exts.push((e.to_ascii_lowercase(), v.to_string()));
            } else if let Some(e) = k.strip_prefix('*') {
                c.exts.push((e.to_ascii_lowercase(), v.to_string()));
            } else {
                c.keys.push((k.to_string(), v.to_string()));
            }
        }
        c
    }
    fn key(&self, k: &str) -> Option<&str> {
        self.keys.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }
    fn for_ent(&self, e: &Ent) -> Option<String> {
        let Some(md) = &e.md else { return self.key("mi").map(|s| s.to_string()) };
        if md.file_type().is_symlink() {
            if e.tmd.is_none() {
                return self.key("or").or(self.key("ln")).map(|s| s.to_string());
            }
            let ln = self.key("ln");
            if ln == Some("target") {
                let fake = Ent { name: e.name.clone(), path: e.path.clone(), md: e.tmd.clone(), tmd: None, mode: e.mode, target: None };
                return self.for_ent(&fake);
            }
            return ln.map(|s| s.to_string());
        }
        if md.is_dir() {
            return self.key("di").map(|s| s.to_string());
        }
        if !md.is_file() {
            return self.key("cd").map(|s| s.to_string());
        }
        if e.mode & 0o111 != 0 {
            if let Some(x) = self.key("ex") {
                return Some(x.to_string());
            }
        }
        let lname = e.name.to_ascii_lowercase();
        for (ext, v) in self.exts.iter().rev() {
            if lname.ends_with(ext.as_str()) && lname.len() > ext.len() {
                let pre = lname.as_bytes()[lname.len() - ext.len() - 1];
                if pre == b'.' || ext.starts_with('.') {
                    return Some(v.clone());
                }
            }
        }
        self.key("fi").filter(|s| !s.is_empty() && *s != "0" && *s != "00").map(|s| s.to_string())
    }
}

fn paint(name: &str, code: Option<String>) -> String {
    match code {
        Some(c) if !c.is_empty() && c != "0" && c != "00" => format!("\x1b[{c}m{name}\x1b[0m"),
        _ => name.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Columns a name takes on the terminal (CJK and emoji take two).
fn width_of(s: &str) -> usize {
    qcore::width::str_width(s)
}

fn quote_name(name: &str, q: Quote) -> String {
    match q {
        Quote::Literal => name.to_string(),
        Quote::Mark => name.chars().map(|c| if c.is_control() { '?' } else { c }).collect(),
        Quote::C => {
            let mut o = String::from("\"");
            for c in name.chars() {
                match c {
                    '"' => o.push_str("\\\""),
                    '\\' => o.push_str("\\\\"),
                    '\n' => o.push_str("\\n"),
                    '\t' => o.push_str("\\t"),
                    c if c.is_control() => o.push_str(&format!("\\{:03o}", c as u32 & 0xff)),
                    c => o.push(c),
                }
            }
            o.push('"');
            o
        }
        Quote::Escape => {
            let mut o = String::new();
            for c in name.chars() {
                match c {
                    ' ' => o.push_str("\\ "),
                    '\\' => o.push_str("\\\\"),
                    '\n' => o.push_str("\\n"),
                    '\t' => o.push_str("\\t"),
                    c if c.is_control() => o.push_str(&format!("\\{:03o}", c as u32 & 0xff)),
                    c => o.push(c),
                }
            }
            o
        }
        Quote::Shell => shell_quote(name),
    }
}

/// GNU's "shell-escape" style: quoted only when the shell needs it, with
/// control characters as `$'\033'`, so none reach the terminal.
fn shell_quote(name: &str) -> String {
    let control = name.chars().any(|c| c.is_control());
    // Special also inside "...", or outside of any quotes.
    let strong = control || name.contains(['!', '"', '$', '&', '(', ')', '*', ';', '<', '=', '>', '?', '[', '^', '`', '|', '\\']);
    let weak = name.is_empty() || name.contains(char::is_whitespace) || name.starts_with(['#', '~']) || name == "{" || name == "}";
    if !name.contains('\'') {
        if !strong && !weak {
            return name.to_string();
        }
    } else if !strong {
        return format!("\"{name}\"");
    }
    let mut o = String::from("'");
    let mut dollar = false;
    for c in name.chars() {
        if c.is_control() {
            if !dollar {
                o.push_str("'$'");
                dollar = true;
            }
            match c {
                '\x07' => o.push_str("\\a"),
                '\x08' => o.push_str("\\b"),
                '\t' => o.push_str("\\t"),
                '\n' => o.push_str("\\n"),
                '\x0b' => o.push_str("\\v"),
                '\x0c' => o.push_str("\\f"),
                '\r' => o.push_str("\\r"),
                c => {
                    for b in c.encode_utf8(&mut [0; 4]).bytes() {
                        o.push_str(&format!("\\{b:03o}"));
                    }
                }
            }
            continue;
        }
        if dollar {
            o.push_str("''");
            dollar = false;
        }
        if c == '\'' {
            o.push_str("'\\''");
        } else {
            o.push(c);
        }
    }
    o.push('\'');
    o
}

/// GNU-ish version comparison (natural sort).
fn version_cmp(a: &str, b: &str) -> Ordering {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let si = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let sj = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let x = a[si..i].trim_start_matches('0');
            let y = b[sj..j].trim_start_matches('0');
            let o = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
            if o != Ordering::Equal {
                return o;
            }
        } else {
            if ab[i] != bb[j] {
                return ab[i].cmp(&bb[j]);
            }
            i += 1;
            j += 1;
        }
    }
    (ab.len() - i).cmp(&(bb.len() - j)).then_with(|| a.cmp(b))
}

fn name_cmp(a: &str, b: &str, fold: bool) -> Ordering {
    if fold {
        let o = a.bytes().map(|c| c.to_ascii_lowercase()).cmp(b.bytes().map(|c| c.to_ascii_lowercase()));
        o.then_with(|| a.cmp(b))
    } else {
        a.as_bytes().cmp(b.as_bytes())
    }
}

fn ext_of(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 => &name[i + 1..],
        _ => "",
    }
}

fn sort_ents(v: &mut [Ent], o: &Opts) {
    let fold = o.case_fold;
    match o.sort {
        Sort::None => {}
        Sort::Name => v.sort_by(|a, b| name_cmp(&a.name, &b.name, fold)),
        Sort::Time => v.sort_by(|a, b| b.time(o.time).cmp(&a.time(o.time)).then_with(|| name_cmp(&a.name, &b.name, fold))),
        Sort::Size => v.sort_by(|a, b| b.size().cmp(&a.size()).then_with(|| name_cmp(&a.name, &b.name, fold))),
        Sort::Ext => v.sort_by(|a, b| name_cmp(ext_of(&a.name), ext_of(&b.name), fold).then_with(|| name_cmp(&a.name, &b.name, fold))),
        Sort::Version => v.sort_by(|a, b| version_cmp(&a.name, &b.name)),
    }
    if o.reverse && o.sort != Sort::None {
        v.reverse();
    }
    if o.group_dirs {
        v.sort_by_key(|e| !e.is_dir());
    }
}

fn indicator(e: &Ent, c: Class) -> &'static str {
    if c == Class::None {
        return "";
    }
    let Some(md) = &e.md else { return "" };
    if md.file_type().is_symlink() {
        return if c == Class::All || c == Class::FileType { "@" } else { "" };
    }
    if md.is_dir() {
        return "/";
    }
    if c == Class::All && md.is_file() && e.mode & 0o111 != 0 {
        return "*";
    }
    ""
}

fn blocks_k(e: &Ent) -> u64 {
    match &e.md {
        Some(m) if m.is_file() => meta::alloc_size(m.len()) / 1024,
        _ => 0,
    }
}

fn fmt_blocks(k: u64, o: &Opts) -> String {
    if o.human || o.si {
        common::human_size(k * 1024, o.si)
    } else {
        k.to_string()
    }
}

fn fmt_time(secs: i64, nsec: u32, style: &str, now: i64, zone: &Zone) -> String {
    let tm = time::to_tm(secs, nsec, zone);
    const SIX_MONTHS: i64 = 31_556_952 / 2;
    let recent = secs > now - SIX_MONTHS && secs <= now + 60;
    match style {
        "full-iso" => time::strftime("%Y-%m-%d %H:%M:%S.%N %z", &tm),
        "long-iso" => time::strftime("%Y-%m-%d %H:%M", &tm),
        "iso" => {
            if recent {
                time::strftime("%m-%d %H:%M", &tm)
            } else {
                time::strftime("%Y-%m-%d ", &tm)
            }
        }
        s if s.starts_with('+') => {
            let f = &s[1..];
            match f.split_once('\n') {
                Some((old, rec)) => time::strftime(if recent { rec } else { old }, &tm),
                None => time::strftime(f, &tm),
            }
        }
        _ => {
            if recent {
                time::strftime("%b %e %H:%M", &tm)
            } else {
                time::strftime("%b %e  %Y", &tm)
            }
        }
    }
}

struct Lister<'a> {
    o: Opts,
    colors: Option<Colors>,
    zone: Zone,
    now: i64,
    out: BufWriter<&'a mut dyn Write>,
    err: &'a mut dyn Write,
    status: i32,
    need_mode: bool,
    need_target: bool,
    hints: std::cell::RefCell<meta::EaHints>,
}

impl Lister<'_> {
    fn make_ent(&self, name: String, path: PathBuf, md: Option<Metadata>) -> Ent {
        let mut e = Ent { name, path, md, tmd: None, mode: 0, target: None };
        if let Some(m) = &e.md {
            if m.file_type().is_symlink() {
                if self.need_target {
                    e.tmd = fs::metadata(&e.path).ok();
                }
                if self.o.fmt == Fmt::Long {
                    e.target = meta::link_target(&e.path);
                }
            }
            if self.need_mode {
                e.mode = meta::mode_of_hinted(&e.path, m, ExecCheck::Heuristic, &mut self.hints.borrow_mut());
            }
        }
        e
    }

    fn hidden(&self, name: &str, md: Option<&Metadata>) -> bool {
        if name.starts_with('.') && !self.o.all && !self.o.almost {
            return true;
        }
        if !self.o.all {
            if let Some(m) = md {
                if meta::is_hidden_system(m) {
                    return true;
                }
            }
            let flags = qcore::FnmatchFlags { period: false, ..Default::default() };
            if self.o.ignore.iter().any(|p| qcore::fnmatch(p, name, flags)) {
                return true;
            }
            if !self.o.almost && self.o.hide.iter().any(|p| qcore::fnmatch(p, name, flags)) {
                return true;
            }
            if self.o.ignore_backups && name.ends_with('~') {
                return true;
            }
        }
        false
    }

    fn read_dir(&mut self, path: &Path, disp: &str) -> Option<Vec<Ent>> {
        let rd = match fs::read_dir(path) {
            Ok(r) => r,
            Err(e) => {
                let _ = self.out.flush();
                common::err(self.err, "ls", format!("cannot open directory {}: {}", squote(disp), qcore::strerror(&e)));
                self.status = self.status.max(1);
                return None;
            }
        };
        let mut v = Vec::new();
        if self.o.all {
            for (n, p) in [(".", path.to_path_buf()), ("..", path.join(".."))] {
                let md = fs::metadata(&p).ok();
                v.push(self.make_ent(n.to_string(), p, md));
            }
        }
        for e in rd.flatten() {
            let name = qcore::from_fs_name(&e.file_name().to_string_lossy()).into_owned();
            let md = if self.o.deref {
                fs::metadata(e.path()).ok().or_else(|| e.metadata().ok())
            } else {
                e.metadata().ok()
            };
            if self.hidden(&name, md.as_ref()) {
                continue;
            }
            v.push(self.make_ent(name, e.path(), md));
        }
        Some(v)
    }

    /// `text` as a link to the entry's file, which for a symbolic link is
    /// the one it leads to (--hyperlink).
    fn link(&self, e: &Ent, text: String) -> String {
        if !self.o.links {
            return text;
        }
        let real = if e.md.as_ref().is_some_and(|m| m.file_type().is_symlink()) { fs::canonicalize(&e.path).ok() } else { None };
        qcore::term::link(&qcore::term::file_url(&real.as_ref().unwrap_or(&e.path).to_string_lossy()), &text)
    }

    fn display_name(&self, e: &Ent, base: &str) -> (String, usize) {
        let q = quote_name(base, self.o.quote);
        let ind = indicator(e, self.o.class);
        let w = width_of(&q) + ind.len();
        let q = self.link(e, q);
        let painted = match &self.colors {
            Some(c) => paint(&q, c.for_ent(e)),
            None => q,
        };
        (format!("{painted}{ind}"), w)
    }

    fn prefix(&self, e: &Ent, iw: usize, bw: usize) -> String {
        let mut s = String::new();
        if self.o.inode {
            let ino = meta::inode(&e.path);
            s.push_str(&format!("{ino:>iw$} "));
        }
        if self.o.blocks {
            s.push_str(&format!("{:>bw$} ", fmt_blocks(blocks_k(e), &self.o)));
        }
        s
    }

    fn print_list(&mut self, ents: &[Ent], is_dir_listing: bool) {
        if ents.is_empty() {
            if is_dir_listing && (self.o.fmt == Fmt::Long || self.o.blocks) {
                let _ = writeln!(self.out, "total 0");
            }
            return;
        }
        let iw = if self.o.inode { ents.iter().map(|e| meta::inode(&e.path).to_string().len()).max().unwrap_or(1) } else { 0 };
        let bw = if self.o.blocks { ents.iter().map(|e| fmt_blocks(blocks_k(e), &self.o).len()).max().unwrap_or(1) } else { 0 };
        if is_dir_listing && (self.o.fmt == Fmt::Long || self.o.blocks) {
            let total: u64 = ents.iter().map(blocks_k).sum();
            let _ = writeln!(self.out, "total {}", fmt_blocks(total, &self.o));
        }
        match self.o.fmt {
            Fmt::Long => self.print_long(ents, iw, bw),
            Fmt::One => {
                for e in ents {
                    let pre = self.prefix(e, iw, bw);
                    let (n, _) = self.display_name(e, &e.name);
                    let _ = writeln!(self.out, "{pre}{n}");
                }
            }
            Fmt::Commas => {
                let mut col = 0;
                for (k, e) in ents.iter().enumerate() {
                    let pre = self.prefix(e, iw, bw);
                    let (n, w) = self.display_name(e, &e.name);
                    let w = w + pre.len();
                    let sep = if k + 1 < ents.len() { 2 } else { 0 };
                    if col > 0 && col + w + sep > self.o.width {
                        let _ = writeln!(self.out);
                        col = 0;
                    } else if col > 0 {
                        let _ = write!(self.out, " ");
                        col += 1;
                    }
                    let _ = write!(self.out, "{pre}{n}{}", if k + 1 < ents.len() { "," } else { "" });
                    col += w + if k + 1 < ents.len() { 1 } else { 0 };
                }
                let _ = writeln!(self.out);
            }
            Fmt::Cols | Fmt::Across => {
                let items: Vec<(String, usize)> = ents
                    .iter()
                    .map(|e| {
                        let pre = self.prefix(e, iw, bw);
                        let (n, w) = self.display_name(e, &e.name);
                        (format!("{pre}{n}"), w + pre.chars().count())
                    })
                    .collect();
                self.print_columns(&items, self.o.fmt == Fmt::Across);
            }
        }
    }

    fn print_columns(&mut self, items: &[(String, usize)], across: bool) {
        let n = items.len();
        let width = self.o.width.max(1);
        let max_cols = (width / 3).max(1).min(n);
        let mut best: (usize, Vec<usize>) = (1, vec![items.iter().map(|x| x.1).max().unwrap_or(0)]);
        for cols in (1..=max_cols).rev() {
            let rows = n.div_ceil(cols);
            let cols_used = if across { cols } else { n.div_ceil(rows) };
            let mut widths = vec![0usize; cols_used];
            for (i, it) in items.iter().enumerate() {
                let c = if across { i % cols } else { i / rows };
                if c < cols_used {
                    widths[c] = widths[c].max(it.1);
                }
            }
            let total: usize = widths.iter().sum::<usize>() + 2 * (cols_used.saturating_sub(1));
            if total <= width || cols == 1 {
                best = (cols, widths);
                break;
            }
        }
        let (cols, widths) = best;
        let rows = n.div_ceil(cols);
        for r in 0..rows {
            let mut line = String::new();
            let idxs: Vec<usize> = if across {
                (0..cols).map(|c| r * cols + c).filter(|&i| i < n).collect()
            } else {
                (0..widths.len()).map(|c| c * rows + r).filter(|&i| i < n).collect()
            };
            for (k, &i) in idxs.iter().enumerate() {
                let c = if across { i % cols } else { i / rows };
                line.push_str(&items[i].0);
                if k + 1 < idxs.len() {
                    let pad = widths[c].saturating_sub(items[i].1) + 2;
                    line.extend(std::iter::repeat_n(' ', pad));
                }
            }
            let _ = writeln!(self.out, "{line}");
        }
    }

    fn print_long(&mut self, ents: &[Ent], iw: usize, bw: usize) {
        let user = if self.o.numeric { "1000".to_string() } else { crate::win::user_name().to_string() };
        let size_str = |e: &Ent| -> String {
            match &e.md {
                Some(m) if !m.is_file() && !m.is_dir() && !m.file_type().is_symlink() => "0".into(),
                _ => {
                    if self.o.human || self.o.si {
                        common::human_size(e.size(), self.o.si)
                    } else {
                        e.size().to_string()
                    }
                }
            }
        };
        let sizes: Vec<String> = ents.iter().map(size_str).collect();
        let sw = sizes.iter().map(|s| s.len()).max().unwrap_or(1);
        let times: Vec<String> = ents
            .iter()
            .map(|e| {
                let (s, ns) = e.time(self.o.time);
                fmt_time(s, ns, &self.o.time_style, self.now, &self.zone)
            })
            .collect();
        for (k, e) in ents.iter().enumerate() {
            let mut line = self.prefix(e, iw, bw);
            let mode = if e.md.is_some() || e.mode == meta::dev_mode() { meta::mode_string(e.mode) } else { "l?????????".into() };
            line.push_str(&mode);
            line.push_str(" 1 ");
            if self.o.show_owner {
                line.push_str(&user);
                line.push(' ');
            }
            if self.o.show_group {
                line.push_str(&user);
                line.push(' ');
            }
            line.push_str(&format!("{:>sw$} ", sizes[k]));
            line.push_str(&times[k]);
            line.push(' ');
            let (n, _) = self.display_name(e, &e.name);
            line.push_str(&n);
            if let Some(t) = &e.target {
                line.push_str(" -> ");
                let tq = self.link(e, quote_name(t, self.o.quote));
                match (&self.colors, &e.tmd) {
                    (Some(c), Some(tm)) => {
                        let fake = Ent {
                            name: t.clone(),
                            path: e.path.clone(),
                            md: Some(tm.clone()),
                            tmd: None,
                            mode: meta::mode_of(&e.path, tm, ExecCheck::ExtOnly),
                            target: None,
                        };
                        line.push_str(&paint(&tq, c.for_ent(&fake)));
                        if self.o.class != Class::None && tm.is_dir() {
                            line.push('/');
                        }
                    }
                    (Some(c), None) => line.push_str(&paint(&tq, c.key("or").map(|s| s.to_string()))),
                    _ => {
                        line.push_str(&tq);
                        if self.o.class != Class::None && e.tmd.as_ref().map(|m| m.is_dir()).unwrap_or(false) {
                            line.push('/');
                        }
                    }
                }
            }
            let _ = writeln!(self.out, "{line}");
        }
    }

    fn list_dir(&mut self, path: &Path, disp: &str, header: bool, first: &mut bool) {
        if qcore::interrupted() {
            return;
        }
        let Some(mut ents) = self.read_dir(path, disp) else { return };
        if !*first {
            let _ = writeln!(self.out);
        }
        *first = false;
        if header {
            let mut name = quote_name(disp, self.o.quote);
            if self.o.links {
                name = qcore::term::link(&qcore::term::file_url(&path.to_string_lossy()), &name);
            }
            let _ = writeln!(self.out, "{name}:");
        }
        sort_ents(&mut ents, &self.o);
        self.print_list(&ents, true);
        if self.o.recursive {
            for e in &ents {
                if e.name == "." || e.name == ".." {
                    continue;
                }
                if e.md.as_ref().map(|m| m.is_dir() && !m.file_type().is_symlink()).unwrap_or(false) {
                    let d = common::join_disp(disp, &e.name);
                    self.list_dir(&e.path, &d, true, first);
                }
            }
        }
    }
}

const LS_HELP: &str = "Usage: ls [OPTION]... [FILE]...\n\
List information about the FILEs (the current directory by default).\n\n\
  -a, --all                  do not ignore entries starting with .\n\
  -A, --almost-all           do not list implied . and ..\n\
  -B, --ignore-backups       do not list implied entries ending with ~\n\
  -c                         sort by / show change time\n\
  -C                         list entries by columns\n\
      --color[=WHEN]         color the output; WHEN can be 'always', 'auto', or 'never'\n\
  -d, --directory            list directories themselves, not their contents\n\
  -F, --classify             append indicator (one of */@) to entries\n\
      --file-type            likewise, except do not append '*'\n\
      --full-time            like -l --time-style=full-iso\n\
  -g                         like -l, but do not list owner\n\
      --group-directories-first\n\
  -G, --no-group             in a long listing, don't print group names\n\
  -h, --human-readable       with -l and -s, print sizes like 1K 234M 2G etc.\n\
      --si                   likewise, but use powers of 1000\n\
  -H                         follow symbolic links listed on the command line\n\
      --hyperlink[=WHEN]     make file names links; WHEN as for --color\n\
  -i, --inode                print the index number of each file\n\
  -I, --ignore=PATTERN       do not list implied entries matching PATTERN\n\
  -k, --kibibytes            default to 1024-byte blocks\n\
  -l                         use a long listing format\n\
  -L, --dereference          show information for the file references by links\n\
  -m                         fill width with a comma separated list of entries\n\
  -n, --numeric-uid-gid      like -l, but list numeric user and group IDs\n\
  -N, --literal              print entry names without quoting\n\
  -o                         like -l, but do not list group information\n\
  -p                         append / indicator to directories\n\
  -q, --hide-control-chars   print ? instead of control characters\n\
      --show-control-chars   print them as they are\n\
  -Q, --quote-name           enclose entry names in double quotes\n\
  -r, --reverse              reverse order while sorting\n\
  -R, --recursive            list subdirectories recursively\n\
  -s, --size                 print the allocated size of each file, in blocks\n\
  -S                         sort by file size, largest first\n\
      --sort=WORD            none (-U), size (-S), time (-t), version (-v), extension (-X)\n\
      --time=WORD            atime, access, use, ctime, status, birth, creation\n\
      --time-style=STYLE     full-iso, long-iso, iso, locale, or +FORMAT\n\
  -t                         sort by time, newest first\n\
  -u                         sort by / show access time\n\
  -U                         do not sort; list entries in directory order\n\
  -v                         natural sort of (version) numbers within text\n\
  -w, --width=COLS           set output width to COLS\n\
  -x                         list entries by lines instead of by columns\n\
  -X                         sort alphabetically by entry extension\n\
  -1                         list one file per line\n";

fn run(args: &[String], ctx: &mut Ctx, prog: &str, default_fmt: Option<Fmt>, default_quote: Option<Quote>) -> i32 {
    const L: &[LongOpt] = &[
        lo("all", HasArg::No, 'a'),
        lo("almost-all", HasArg::No, 'A'),
        lo("ignore-backups", HasArg::No, 'B'),
        lo("directory", HasArg::No, 'd'),
        lo("classify", HasArg::Opt, 'F'),
        lo("file-type", HasArg::No, '\u{E001}'),
        lo("full-time", HasArg::No, '\u{E002}'),
        lo("group-directories-first", HasArg::No, '\u{E003}'),
        lo("no-group", HasArg::No, 'G'),
        lo("human-readable", HasArg::No, 'h'),
        lo("si", HasArg::No, '\u{E004}'),
        lo("dereference-command-line", HasArg::No, 'H'),
        lo("inode", HasArg::No, 'i'),
        lo("ignore", HasArg::Req, 'I'),
        lo("hide", HasArg::Req, '\u{E005}'),
        lo("kibibytes", HasArg::No, 'k'),
        lo("dereference", HasArg::No, 'L'),
        lo("numeric-uid-gid", HasArg::No, 'n'),
        lo("literal", HasArg::No, 'N'),
        lo("indicator-style", HasArg::Req, '\u{E006}'),
        lo("quote-name", HasArg::No, 'Q'),
        lo("quoting-style", HasArg::Req, '\u{E007}'),
        lo("escape", HasArg::No, 'b'),
        lo("reverse", HasArg::No, 'r'),
        lo("recursive", HasArg::No, 'R'),
        lo("size", HasArg::No, 's'),
        lo("sort", HasArg::Req, '\u{E008}'),
        lo("time", HasArg::Req, '\u{E009}'),
        lo("time-style", HasArg::Req, '\u{E00A}'),
        lo("width", HasArg::Req, 'w'),
        lo("color", HasArg::Opt, '\u{E00B}'),
        lo("colour", HasArg::Opt, '\u{E00B}'),
        lo("format", HasArg::Req, '\u{E00C}'),
        lo("tabsize", HasArg::Req, 'T'),
        lo("block-size", HasArg::Req, '\u{E00D}'),
        lo("hyperlink", HasArg::Opt, '\u{E00E}'),
        lo("author", HasArg::No, '\u{E00D}'),
        lo("context", HasArg::No, 'Z'),
        lo("zero", HasArg::No, '\u{E00D}'),
        lo("show-control-chars", HasArg::No, '\u{E00F}'),
        lo("hide-control-chars", HasArg::No, 'q'),
    ];
    let tty = ctx.stdout_tty;
    let lc = ctx.var("LC_ALL").filter(|s| !s.is_empty()).or(ctx.var("LC_COLLATE").filter(|s| !s.is_empty())).or(ctx.var("LANG"));
    let mut o = Opts {
        all: false,
        almost: false,
        dirs_self: false,
        recursive: false,
        reverse: false,
        sort: Sort::Name,
        time: TimeKind::Mod,
        fmt: default_fmt.unwrap_or(if tty { Fmt::Cols } else { Fmt::One }),
        class: Class::None,
        inode: false,
        blocks: false,
        human: false,
        si: false,
        color: false,
        group_dirs: false,
        time_style: ctx.var("TIME_STYLE").unwrap_or("locale").to_string(),
        numeric: false,
        show_owner: true,
        show_group: true,
        deref: false,
        deref_cmd: false,
        width: 80,
        quote: default_quote.unwrap_or(if tty { Quote::Shell } else { Quote::Literal }),
        links: false,
        ignore: Vec::new(),
        hide: Vec::new(),
        ignore_backups: false,
        case_fold: !matches!(lc, Some("C") | Some("POSIX")),
    };
    let mut color_when = if prog == "ls" { "auto".to_string() } else { "never".to_string() };
    let mut hide_control = tty;
    let mut width: Option<usize> = None;
    let mut sort_time = false;
    let mut g = Getopt::new(args, "aAbBcCdfFgGhHiI:klLmnNopqQrRsStT:uUvw:xX1Z", L);
    while let Some(r) = g.next() {
        let (c, v) = match r {
            Ok(x) => x,
            Err(e) => {
                common::usage_err(ctx.stderr, prog, e);
                return 2;
            }
        };
        match c {
            'a' => {
                o.all = true;
                o.almost = false;
            }
            'A' => {
                o.almost = true;
                o.all = false;
            }
            'b' => o.quote = Quote::Escape,
            'B' => o.ignore_backups = true,
            'c' => o.time = TimeKind::Change,
            'C' => o.fmt = Fmt::Cols,
            'd' => o.dirs_self = true,
            'f' => {
                o.all = true;
                o.sort = Sort::None;
                color_when = "never".into();
            }
            'F' => {
                o.class = match v.as_deref() {
                    Some("never") | Some("no") | Some("none") => Class::None,
                    Some("auto") | Some("tty") | Some("if-tty") if !tty => Class::None,
                    _ => Class::All,
                }
            }
            '\u{E001}' => o.class = Class::FileType,
            'p' => o.class = Class::Slash,
            '\u{E006}' => {
                o.class = match v.as_deref() {
                    Some("slash") => Class::Slash,
                    Some("file-type") => Class::FileType,
                    Some("classify") => Class::All,
                    _ => Class::None,
                }
            }
            '\u{E002}' => {
                o.fmt = Fmt::Long;
                o.time_style = "full-iso".into();
            }
            '\u{E003}' => o.group_dirs = true,
            'g' => {
                o.fmt = Fmt::Long;
                o.show_owner = false;
            }
            'G' => o.show_group = false,
            'o' => {
                o.fmt = Fmt::Long;
                o.show_group = false;
            }
            'n' => {
                o.fmt = Fmt::Long;
                o.numeric = true;
            }
            'h' => o.human = true,
            '\u{E004}' => o.si = true,
            'H' => o.deref_cmd = true,
            'L' => o.deref = true,
            'i' => o.inode = true,
            'I' => o.ignore.push(v.unwrap_or_default()),
            '\u{E005}' => o.hide.push(v.unwrap_or_default()),
            'k' | 'T' | 'Z' | '\u{E00D}' => {}
            'q' => hide_control = true,
            '\u{E00F}' => hide_control = false,
            '\u{E00E}' => {
                o.links = match v.as_deref() {
                    None | Some("always") | Some("yes") | Some("force") => true,
                    Some("auto") | Some("tty") | Some("if-tty") => tty,
                    Some("never") | Some("no") | Some("none") => false,
                    Some(x) => {
                        common::usage_err(ctx.stderr, prog, format!("invalid argument {} for '--hyperlink'", squote(x)));
                        return 2;
                    }
                }
            }
            'l' => o.fmt = Fmt::Long,
            'm' => o.fmt = Fmt::Commas,
            'N' => o.quote = Quote::Literal,
            'Q' => o.quote = Quote::C,
            '\u{E007}' => {
                o.quote = match v.as_deref() {
                    Some("literal") => Quote::Literal,
                    Some("c") | Some("c-maybe") => Quote::C,
                    Some("escape") => Quote::Escape,
                    _ => Quote::Shell,
                }
            }
            'r' => o.reverse = true,
            'R' => o.recursive = true,
            's' => o.blocks = true,
            'S' => o.sort = Sort::Size,
            't' => {
                o.sort = Sort::Time;
                sort_time = true;
            }
            'u' => o.time = TimeKind::Access,
            'U' => o.sort = Sort::None,
            'v' => o.sort = Sort::Version,
            'X' => o.sort = Sort::Ext,
            'x' => o.fmt = Fmt::Across,
            '1' => {
                if o.fmt != Fmt::Long {
                    o.fmt = Fmt::One
                }
            }
            'w' => match v.as_deref().and_then(|s| s.parse::<usize>().ok()) {
                Some(w) => width = Some(if w == 0 { usize::MAX / 4 } else { w }),
                None => {
                    common::err(ctx.stderr, prog, format!("invalid line width: {}", squote(&v.unwrap_or_default())));
                    return 2;
                }
            },
            '\u{E008}' => {
                o.sort = match v.as_deref() {
                    Some("none") => Sort::None,
                    Some("size") => Sort::Size,
                    Some("time") => Sort::Time,
                    Some("version") => Sort::Version,
                    Some("extension") => Sort::Ext,
                    Some("name") => Sort::Name,
                    Some(x) => {
                        common::usage_err(ctx.stderr, prog, format!("invalid argument {} for '--sort'", squote(x)));
                        return 2;
                    }
                    None => Sort::Name,
                }
            }
            '\u{E009}' => {
                o.time = match v.as_deref() {
                    Some("atime") | Some("access") | Some("use") => TimeKind::Access,
                    Some("ctime") | Some("status") => TimeKind::Change,
                    Some("birth") | Some("creation") => TimeKind::Birth,
                    _ => TimeKind::Mod,
                }
            }
            '\u{E00A}' => o.time_style = v.unwrap_or_default().trim_start_matches("posix-").to_string(),
            '\u{E00B}' => color_when = v.unwrap_or_else(|| "always".into()),
            '\u{E00C}' => {
                o.fmt = match v.as_deref() {
                    Some("long") | Some("verbose") => Fmt::Long,
                    Some("commas") => Fmt::Commas,
                    Some("horizontal") | Some("across") => Fmt::Across,
                    Some("vertical") => Fmt::Cols,
                    _ => Fmt::One,
                }
            }
            HELP => return common::help(ctx.stdout, LS_HELP),
            VERSION_OPT => return common::version(ctx.stdout, prog),
            _ => {}
        }
    }
    if hide_control && o.quote == Quote::Literal {
        o.quote = Quote::Mark;
    }
    // -c / -u sort by that time when not long format (GNU rule).
    if !sort_time && o.time != TimeKind::Mod && o.fmt != Fmt::Long && o.sort == Sort::Name {
        o.sort = Sort::Time;
    }
    o.color = match color_when.as_str() {
        "always" | "yes" | "force" => true,
        "auto" | "tty" | "if-tty" => tty,
        _ => false,
    };
    o.width = width
        .or_else(|| ctx.var("COLUMNS").and_then(|s| s.parse().ok()))
        .or_else(|| if tty { ctx.host.term_width() } else { None })
        .unwrap_or(80);
    let colors = if o.color {
        let mut c = Colors::parse(DEFAULT_COLORS);
        if let Some(user) = ctx.var("LS_COLORS") {
            let u = Colors::parse(user);
            c.keys.extend(u.keys);
            c.exts.extend(u.exts);
        }
        Some(c)
    } else {
        None
    };
    let need_mode = o.fmt == Fmt::Long || o.color || o.class == Class::All;
    let need_target = o.color || o.class != Class::None || o.fmt == Fmt::Long;
    let mut ops = g.operands();
    let had_ops = !ops.is_empty();
    if ops.is_empty() {
        ops.push(".".into());
    }
    let zone = time::zone_from_env(ctx.env);
    let now = time::now().0;
    let cwd = ctx.cwd;
    let mut errs: Vec<String> = Vec::new();
    let mut lister = Lister {
        o,
        colors,
        zone,
        now,
        out: BufWriter::with_capacity(ctx.out_buffer(common::BUF), &mut *ctx.stdout),
        err: &mut *ctx.stderr,
        status: 0,
        need_mode,
        need_target,
        hints: Default::default(),
    };
    let mut files: Vec<Ent> = Vec::new();
    let mut dirs: Vec<Ent> = Vec::new();
    let follow_cmd = lister.o.deref || lister.o.deref_cmd || (lister.o.fmt != Fmt::Long && !lister.o.dirs_self && lister.o.class == Class::None);
    for op in &ops {
        let p = if let Some(qcore::Dev::Null) = qcore::special_dev(op) { PathBuf::from(qcore::NULL_DEVICE) } else { qcore::resolve(cwd, op) };
        let trailing = op.ends_with('/') || op.ends_with('\\');
        let md = if follow_cmd || trailing { fs::metadata(&p).or_else(|_| fs::symlink_metadata(&p)) } else { fs::symlink_metadata(&p) };
        match md {
            Ok(m) => {
                let e = lister.make_ent(op.clone(), p, Some(m));
                let is_dir = e.md.as_ref().map(|m| m.is_dir()).unwrap_or(false);
                if is_dir && !lister.o.dirs_self {
                    dirs.push(e);
                } else {
                    files.push(e);
                }
            }
            Err(e) => {
                if qcore::special_dev(op).is_some() {
                    files.push(Ent { name: op.clone(), path: p, md: None, tmd: None, mode: meta::dev_mode(), target: None });
                    continue;
                }
                errs.push(format!("cannot access {}: {}", squote(op), qcore::strerror(&e)));
                lister.status = 2;
            }
        }
    }
    for e in &errs {
        common::err(lister.err, prog, e);
    }
    sort_ents(&mut files, &lister.o);
    let saved_sort = lister.o.group_dirs;
    lister.o.group_dirs = false;
    sort_ents(&mut dirs, &lister.o);
    lister.o.group_dirs = saved_sort;
    let mut first = true;
    if !files.is_empty() {
        lister.print_list(&files, false);
        first = false;
    }
    let header = files.len() + dirs.len() + errs.len() > 1 || lister.o.recursive || (had_ops && errs.len() + files.len() > 0);
    for d in &dirs {
        lister.list_dir(&d.path, &d.name, header, &mut first);
        if qcore::interrupted() {
            return 130;
        }
    }
    let flush = lister.out.flush();
    let status = lister.status;
    drop(lister);
    if let Err(e) = flush {
        return common::write_failed(ctx.stderr, prog, &e);
    }
    status
}

/// `ls [OPTION]... [FILE]...`
pub fn ls(args: &[String], ctx: &mut Ctx) -> i32 {
    run(args, ctx, "ls", None, None)
}

/// `dir` = `ls -C -b`
pub fn dir(args: &[String], ctx: &mut Ctx) -> i32 {
    run(args, ctx, "dir", Some(Fmt::Cols), Some(Quote::Escape))
}

/// `vdir` = `ls -l -b`
pub fn vdir(args: &[String], ctx: &mut Ctx) -> i32 {
    run(args, ctx, "vdir", Some(Fmt::Long), Some(Quote::Escape))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{TempDir, run_full, run_in};

    fn setup() -> TempDir {
        let t = TempDir::new("ls");
        t.write("b.txt", b"12345");
        t.write("a.sh", b"#!/bin/sh\n");
        t.write("C.exe", b"MZ");
        t.write(".hidden", b"");
        t.write("dir/inner", b"x");
        t.write("dir/sub/deep", b"y");
        t
    }

    #[test]
    fn basic_listing() {
        let t = setup();
        let r = run_in(ls, &["ls"], b"", t.path());
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(r.out(), "a.sh\nb.txt\nC.exe\ndir\n");
        let r = run_in(ls, &["ls", "-a"], b"", t.path());
        assert_eq!(r.out(), ".\n..\n.hidden\na.sh\nb.txt\nC.exe\ndir\n");
        let r = run_in(ls, &["ls", "-A"], b"", t.path());
        assert_eq!(r.out(), ".hidden\na.sh\nb.txt\nC.exe\ndir\n");
        let r = run_full(ls, &["ls"], b"", t.path(), &[("LC_ALL", "C")], &qcore::NullHost);
        assert_eq!(r.out(), "C.exe\na.sh\nb.txt\ndir\n");
        let r = run_in(ls, &["ls", "-r"], b"", t.path());
        assert_eq!(r.out(), "dir\nC.exe\nb.txt\na.sh\n");
        let r = run_in(ls, &["ls", "-F"], b"", t.path());
        assert_eq!(r.out(), "a.sh*\nb.txt\nC.exe*\ndir/\n");
        let r = run_in(ls, &["ls", "-p", "--group-directories-first"], b"", t.path());
        assert_eq!(r.out(), "dir/\na.sh\nb.txt\nC.exe\n");
        let r = run_in(ls, &["ls", "-S"], b"", t.path());
        assert_eq!(r.out().lines().next().unwrap(), "a.sh");
        let r = run_in(ls, &["ls", "-d", "dir", "b.txt"], b"", t.path());
        assert_eq!(r.out(), "b.txt\ndir\n");
        let r = run_in(ls, &["ls", "dir", "b.txt"], b"", t.path());
        assert_eq!(r.out(), "b.txt\n\ndir:\ninner\nsub\n");
        let r = run_in(ls, &["ls", "nope", "b.txt"], b"", t.path());
        assert_eq!(r.code, 2);
        assert_eq!(r.err, "ls: cannot access 'nope': No such file or directory\n");
        assert_eq!(r.out(), "b.txt\n");
        let r = run_in(ls, &["ls", "-m"], b"", t.path());
        assert_eq!(r.out(), "a.sh, b.txt, C.exe, dir\n");
        let r = run_in(ls, &["ls", "-C", "-w", "20"], b"", t.path());
        assert_eq!(r.out(), "a.sh   C.exe\nb.txt  dir\n");
        let r = run_in(ls, &["ls", "-x", "-w", "20"], b"", t.path());
        assert_eq!(r.out(), "a.sh  b.txt  C.exe\ndir\n");
        let r = run_in(ls, &["ls", "-I", "*.txt", "-I", "dir"], b"", t.path());
        assert_eq!(r.out(), "a.sh\nC.exe\n");
    }

    #[test]
    fn recursive_and_long() {
        let t = setup();
        let r = run_in(ls, &["ls", "-R", "dir"], b"", t.path());
        assert_eq!(r.out(), "dir:\ninner\nsub\n\ndir/sub:\ndeep\n");
        let when = SystemTime_at(1_600_000_000);
        crate::fileops::set_file_times(&t.join("b.txt"), Some(when), Some(when), true).unwrap();
        let r = run_in(ls, &["ls", "-l", "b.txt"], b"", t.path());
        let user = crate::win::user_name();
        assert_eq!(r.out(), format!("-rw-r--r-- 1 {user} {user} 5 Sep 13  2020 b.txt\n"));
        let r = run_in(ls, &["ls", "-l", "--full-time", "b.txt"], b"", t.path());
        assert_eq!(r.out(), format!("-rw-r--r-- 1 {user} {user} 5 2020-09-13 12:26:40.000000000 +0000 b.txt\n"));
        let r = run_in(ls, &["ls", "-gG", "--time-style=long-iso", "b.txt"], b"", t.path());
        assert_eq!(r.out(), "-rw-r--r-- 1 5 2020-09-13 12:26 b.txt\n");
        let r = run_in(ls, &["ls", "-ln", "--time-style=+%s", "b.txt"], b"", t.path());
        assert_eq!(r.out(), "-rw-r--r-- 1 1000 1000 5 1600000000 b.txt\n");
        let r = run_in(ls, &["ls", "-l", "dir"], b"", t.path());
        let o = r.out();
        assert!(o.starts_with("total 4\n-rw-r--r-- 1 "), "{o}");
        assert!(o.contains("drwxr-xr-x 1 "), "{o}");
        let r = run_in(ls, &["ls", "-s", "dir"], b"", t.path());
        assert_eq!(r.out(), "total 4\n4 inner\n0 sub\n");
        let big = t.write("big", &vec![0u8; 1536]);
        let _ = big;
        let r = run_in(ls, &["ls", "-lh", "--time-style=+X", "big"], b"", t.path());
        assert_eq!(r.out(), format!("-rw-r--r-- 1 {user} {user} 1.5K X big\n"));
    }

    #[allow(non_snake_case)]
    fn SystemTime_at(s: u64) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(s)
    }

    #[test]
    fn color_and_links() {
        let t = setup();
        let r = run_in(ls, &["ls", "--color=always"], b"", t.path());
        assert_eq!(r.out(), "\x1b[01;32ma.sh\x1b[0m\nb.txt\n\x1b[01;32mC.exe\x1b[0m\n\x1b[01;34mdir\x1b[0m\n");
        let r = run_full(ls, &["ls", "--color=always", "dir"], b"", t.path(), &[("LS_COLORS", "di=01;33")], &qcore::NullHost);
        assert_eq!(r.out(), "inner\n\x1b[01;33msub\x1b[0m\n");
        let url = qcore::term::file_url(&t.path().to_string_lossy());
        let r = run_in(ls, &["ls", "--hyperlink", "--color=always", "-F", "-d", "./dir", "b.txt"], b"", t.path());
        assert_eq!(r.out(), format!("\x1b[01;34m\x1b]8;;{url}/dir\x07./dir\x1b]8;;\x07\x1b[0m/\n\x1b]8;;{url}/b.txt\x07b.txt\x1b]8;;\x07\n"));
        let r = run_in(ls, &["ls", "--hyperlink=auto", "b.txt"], b"", t.path());
        assert_eq!(r.out(), "b.txt\n");
        assert_eq!(run_in(ls, &["ls", "--hyperlink=x"], b"", t.path()).code, 2);
        crate::win::create_junction(&t.join("jn"), &t.join("dir")).unwrap();
        let r = run_in(ls, &["ls", "-l", "jn"], b"", t.path());
        let o = r.out();
        assert!(o.starts_with("lrwxrwxrwx 1 "), "{o}");
        assert!(o.trim_end().ends_with("/dir"), "{o}");
        assert!(o.contains("jn -> "), "{o}");
        let r = run_in(ls, &["ls", "jn"], b"", t.path());
        assert_eq!(r.out(), "inner\nsub\n");
        let r = run_in(ls, &["ls", "-F", "-d", "jn"], b"", t.path());
        assert_eq!(r.out(), "jn@\n");
        assert_eq!(version_cmp("file10", "file9"), Ordering::Greater);
        assert_eq!(version_cmp("a1b2", "a1b10"), Ordering::Less);
        let r = run_in(ls, &["ls", "-1", "--quoting-style=shell"], b"", t.path());
        assert!(r.out().contains("a.sh"));
        assert_eq!(quote_name("my file", Quote::Shell), "'my file'");
        // As GNU ls 9 prints them.
        for (n, q) in [
            ("a\x1bb", r"'a'$'\033''b'"),
            ("\x1b\x1bb", r"''$'\033\033''b'"),
            ("a\n", r"'a'$'\n'"),
            ("a\u{85}b", r"'a'$'\302\205''b'"),
            ("it's\x1bx", r"'it'\''s'$'\033''x'"),
            ("a'b", r#""a'b""#),
            ("a'b\"c", r#"'a'\''b"c'"#),
            ("it's $x", r"'it'\''s $x'"),
            ("a~", "a~"),
            ("~a", "'~a'"),
            ("a{b}]", "a{b}]"),
            ("{", "'{'"),
            ("a=b", "'a=b'"),
            ("č%,:@+", "č%,:@+"),
        ] {
            assert_eq!(quote_name(n, Quote::Shell), q);
        }
        assert_eq!(quote_name("a\x1bč", Quote::Mark), "a?č");
        assert_eq!(quote_name("a b", Quote::Escape), "a\\ b");
        assert_eq!(quote_name("x", Quote::C), "\"x\"");
    }
}
