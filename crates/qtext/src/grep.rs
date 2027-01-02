//! `grep`, `egrep`, `fgrep` (GNU grep 3.x compatible).

use crate::common::{display, open_file, parse_num, resolve, resolve_long, Arg, OUTBUF};
use qcore::{Ctx, Dev, FnmatchFlags};
use qregex::bytes::{count, memchr, memrchr, Finder};
use qregex::{Config, Regex, Searcher, Syntax};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};

const P: &str = "grep";
const CHUNK: usize = 256 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BinMode {
    Binary,
    Text,
    WithoutMatch,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dirs {
    Read,
    Skip,
    Recurse,
}

#[derive(Clone)]
struct Colors {
    ms: String,
    mc: String,
    sl: String,
    cx: String,
    fname: String,
    ln: String,
    bn: String,
    se: String,
}

impl Default for Colors {
    fn default() -> Self {
        Colors {
            ms: "01;31".into(),
            mc: "01;31".into(),
            sl: String::new(),
            cx: String::new(),
            fname: "35".into(),
            ln: "32".into(),
            bn: "32".into(),
            se: "36".into(),
        }
    }
}

impl Colors {
    fn parse(&mut self, spec: &str) {
        for item in spec.split(':') {
            let (k, v) = match item.split_once('=') {
                Some((k, v)) => (k, v.to_string()),
                None => continue,
            };
            match k {
                "mt" => {
                    self.ms = v.clone();
                    self.mc = v;
                }
                "ms" => self.ms = v,
                "mc" => self.mc = v,
                "sl" => self.sl = v,
                "cx" => self.cx = v,
                "fn" => self.fname = v,
                "ln" => self.ln = v,
                "bn" => self.bn = v,
                "se" => self.se = v,
                _ => {}
            }
        }
    }
}

struct Opts {
    /// CR LF is a line end.
    text: bool,
    invert: bool,
    count: bool,
    list: bool,
    list_non: bool,
    quiet: bool,
    no_messages: bool,
    line_number: bool,
    byte_offset: bool,
    only: bool,
    with_name: Option<bool>,
    max_count: Option<u64>,
    bin: BinMode,
    null: bool,
    eol: u8,
    label: String,
    dirs: Dirs,
    deref: bool,
    filters: Vec<(String, bool)>,
    exclude_dir: Vec<String>,
    after: usize,
    before: usize,
    context_on: bool,
    color: Option<Colors>,
    group_sep: Option<String>,
    initial_tab: bool,
    /// --line-buffered: lines go out as soon as they are found.
    flush: bool,
}

impl Opts {
    fn print_lines(&self) -> bool {
        !(self.count || self.list || self.list_non || self.quiet)
    }

    fn sgr(&self, code: &str, s: &[u8], out: &mut dyn Write) -> io::Result<()> {
        if code.is_empty() {
            return out.write_all(s);
        }
        write!(out, "\x1b[{code}m\x1b[K")?;
        out.write_all(s)?;
        out.write_all(b"\x1b[m\x1b[K")
    }

    fn fname(&self, name: &str, out: &mut dyn Write) -> io::Result<()> {
        match &self.color {
            Some(c) => self.sgr(&c.fname, name.as_bytes(), out),
            None => out.write_all(name.as_bytes()),
        }
    }

    fn sep(&self, ch: u8, out: &mut dyn Write) -> io::Result<()> {
        match &self.color {
            Some(c) => self.sgr(&c.se, &[ch], out),
            None => out.write_all(&[ch]),
        }
    }

    /// The group separator line (`--`), if enabled.
    fn group_sep_line(&self) -> Option<Vec<u8>> {
        let s = self.group_sep.as_ref()?;
        let mut v = Vec::new();
        match &self.color {
            Some(c) if !c.se.is_empty() => {
                let _ = self.sgr(&c.se, s.as_bytes(), &mut v);
            }
            _ => v.extend_from_slice(s.as_bytes()),
        }
        v.push(b'\n');
        Some(v)
    }
}

enum Mode {
    PerLine,
    Literal(Finder),
    Required(Finder),
    Dfa,
}

struct Matcher {
    re: Regex,
    mode: Mode,
    eol: u8,
    /// The CR of a CR LF is no part of a line, seen when the line is looked at.
    trim: bool,
}

/// Where the text of the line `buf[ls..le]` ends.
fn text_end(buf: &[u8], ls: usize, le: usize, trim: bool) -> usize {
    if trim && le > ls && buf[le - 1] == b'\r' && buf.get(le) == Some(&b'\n') { le - 1 } else { le }
}

impl Matcher {
    /// First line in `buf[pos..=end]` (lines end at `eol` or at `end`) that
    /// contains a match. Returns (line start, line end).
    fn next_line(&self, s: &mut Searcher, buf: &[u8], pos: usize, end: usize) -> Option<(usize, usize)> {
        let eol = self.eol;
        let line_at = |q: usize, p: usize| -> (usize, usize) {
            let ls = memrchr(eol, &buf[p..q]).map_or(p, |i| p + i + 1);
            let le = memchr(eol, &buf[q..end]).map_or(end, |i| q + i);
            (ls, le)
        };
        match &self.mode {
            Mode::PerLine => {
                let mut p = pos;
                let mut n = 0u32;
                loop {
                    let le = memchr(eol, &buf[p..end]).map_or(end, |i| p + i);
                    if s.is_match(&buf[p..text_end(buf, p, le, self.trim)]) {
                        return Some((p, le));
                    }
                    if le >= end {
                        return None;
                    }
                    p = le + 1;
                    n = n.wrapping_add(1);
                    if n % 4096 == 0 && qcore::interrupted() {
                        return None;
                    }
                }
            }
            Mode::Literal(f) => {
                let q = pos + f.find(&buf[pos..end])?;
                Some(line_at(q, pos))
            }
            Mode::Required(f) => {
                let mut p = pos;
                loop {
                    let q = p + f.find(&buf[p..end])?;
                    let (ls, le) = line_at(q, p);
                    if s.is_match(&buf[ls..text_end(buf, ls, le, self.trim)]) {
                        return Some((ls, le));
                    }
                    if le >= end {
                        return None;
                    }
                    p = le + 1;
                }
            }
            Mode::Dfa => {
                let e = s.shortest_match_at(&buf[..end], pos)?;
                Some(line_at(e, pos))
            }
        }
    }
}

#[derive(Default)]
struct FileRes {
    count: u64,
    printed: bool,
    /// Lines that weren't shown, as there is a NUL in the file.
    binary: bool,
}

/// What is said instead of a binary file's lines.
fn binary_note(name: &str) -> String {
    format!("{P}: {name}: binary file matches\n")
}

/// Per-file scanning state.
struct Scan<'a> {
    o: &'a Opts,
    m: &'a Matcher,
    name: &'a str,
    show_name: bool,
    binary: bool,
    trim: bool,
    buf_off: u64,
    ln_pos: usize,
    lineno: u64,
    after_left: usize,
    last_end: Option<u64>,
    count: u64,
    printed: bool,
    max_hit: bool,
    hidden: bool,
    /// The width of numbers with -T.
    width: usize,
}

impl Scan<'_> {
    fn lineno_of(&mut self, buf: &[u8], ls: usize) -> u64 {
        if ls >= self.ln_pos {
            self.lineno += count(self.o.eol, &buf[self.ln_pos..ls]) as u64;
        } else {
            self.lineno -= count(self.o.eol, &buf[ls..self.ln_pos]) as u64;
        }
        self.ln_pos = ls;
        self.lineno
    }

    fn prefix(&mut self, buf: &[u8], ls: usize, off: u64, sep: u8, empty: bool, out: &mut dyn Write) -> io::Result<()> {
        let o = self.o;
        if self.show_name {
            o.fname(self.name, out)?;
            if o.null {
                out.write_all(b"\0")?;
            } else {
                o.sep(sep, out)?;
            }
        }
        if o.line_number {
            let n = self.lineno_of(buf, ls);
            let s = format!("{n:0$}", self.width);
            match &o.color {
                Some(c) => o.sgr(&c.ln, s.as_bytes(), out)?,
                None => out.write_all(s.as_bytes())?,
            }
            o.sep(sep, out)?;
        }
        if o.byte_offset {
            let s = format!("{off:0$}", self.width);
            match &o.color {
                Some(c) => o.sgr(&c.bn, s.as_bytes(), out)?,
                None => out.write_all(s.as_bytes())?,
            }
            o.sep(sep, out)?;
        }
        if o.initial_tab && !empty && (self.show_name || o.line_number || o.byte_offset) {
            out.write_all(b"\t")?;
        }
        Ok(())
    }

    /// Print one line (selected if `sel`, else a context line).
    fn print_line(&mut self, s: &mut Searcher, buf: &[u8], ls: usize, le: usize, sel: bool, out: &mut dyn Write) -> io::Result<()> {
        let o = self.o;
        let abs = self.buf_off + ls as u64;
        if o.context_on && self.last_end != Some(abs) && self.printed {
            if let Some(g) = o.group_sep_line() {
                out.write_all(&g)?;
            }
        }
        if o.only {
            // (With -v the lines around the selected ones are those that match.)
            if sel != o.invert {
                self.print_only(s, buf, ls, le, if sel { b':' } else { b'-' }, out)?;
            }
            self.last_end = Some(self.buf_off + le as u64 + 1);
            self.printed = true;
            return Ok(());
        }
        let line = &buf[ls..text_end(buf, ls, le, self.trim)];
        self.prefix(buf, ls, abs, if sel { b':' } else { b'-' }, line.is_empty(), out)?;
        let colored = match &o.color {
            Some(c) if sel != o.invert => Some(if sel { &c.ms } else { &c.mc }),
            _ => None,
        };
        let line_color = match &o.color {
            Some(c) => {
                if sel {
                    c.sl.as_str()
                } else {
                    c.cx.as_str()
                }
            }
            None => "",
        };
        match colored {
            Some(mc) if !mc.is_empty() => {
                let mut p = 0;
                let mut last = 0;
                while p <= line.len() {
                    match s.find_at(line, p) {
                        Some((a, b)) => {
                            if b > a {
                                o.sgr(line_color, &line[last..a], out)?;
                                o.sgr(mc, &line[a..b], out)?;
                                last = b;
                                p = b;
                            } else {
                                p = a + qregex::char_len_at(line, a);
                            }
                        }
                        None => break,
                    }
                }
                o.sgr(line_color, &line[last..], out)?;
            }
            _ => o.sgr(line_color, line, out)?,
        }
        out.write_all(&[o.eol])?;
        self.last_end = Some(self.buf_off + le as u64 + 1);
        self.printed = true;
        Ok(())
    }

    fn print_only(&mut self, s: &mut Searcher, buf: &[u8], ls: usize, le: usize, sep: u8, out: &mut dyn Write) -> io::Result<()> {
        let o = self.o;
        let line = &buf[ls..text_end(buf, ls, le, self.trim)];
        let mut p = 0;
        while p <= line.len() {
            match s.find_at(line, p) {
                Some((a, b)) => {
                    if b > a {
                        self.prefix(buf, ls, self.buf_off + (ls + a) as u64, sep, false, out)?;
                        match &o.color {
                            Some(c) => o.sgr(&c.ms, &line[a..b], out)?,
                            None => out.write_all(&line[a..b])?,
                        }
                        out.write_all(&[o.eol])?;
                        p = b;
                    } else {
                        p = a + qregex::char_len_at(line, a);
                    }
                }
                None => break,
            }
        }
        Ok(())
    }

    /// Lines in [p, q) are not selected: print pending after-context.
    fn unselected(&mut self, s: &mut Searcher, buf: &[u8], mut p: usize, q: usize, end: usize, out: &mut dyn Write) -> io::Result<()> {
        while self.after_left > 0 && p < q && p <= end {
            let le = memchr(self.o.eol, &buf[p..end]).map_or(end, |i| p + i);
            self.print_line(s, buf, p, le, false, out)?;
            self.after_left -= 1;
            p = le + 1;
        }
        Ok(())
    }

    /// Handle a selected line. Returns Ok(true) to stop scanning the file.
    fn selected(&mut self, s: &mut Searcher, buf: &[u8], ls: usize, le: usize, out: &mut dyn Write) -> io::Result<bool> {
        let o = self.o;
        self.count += 1;
        if o.quiet || o.list || o.list_non {
            return Ok(true);
        }
        if !o.count {
            // The start of the file was looked at, but a NUL can come later.
            if self.binary || o.eol == b'\n' && o.bin != BinMode::Text && memchr(0, &buf[ls..le]).is_some() {
                self.hidden = true;
                return Ok(true);
            }
            {
                if o.before > 0 {
                    let lower = match self.last_end {
                        Some(e) if e >= self.buf_off => ((e - self.buf_off) as usize).min(ls),
                        _ => 0,
                    };
                    let mut starts = Vec::new();
                    let mut p = ls;
                    while starts.len() < o.before && p > lower {
                        let pe = p - 1;
                        let ps = memrchr(o.eol, &buf[lower..pe]).map_or(lower, |i| lower + i + 1);
                        starts.push((ps, pe));
                        p = ps;
                    }
                    for &(ps, pe) in starts.iter().rev() {
                        self.print_line(s, buf, ps, pe, false, out)?;
                    }
                }
                self.print_line(s, buf, ls, le, true, out)?;
                self.after_left = o.after;
            }
        }
        if let Some(m) = o.max_count {
            if self.count >= m {
                self.max_hit = true;
            }
        }
        Ok(false)
    }

    /// Process the complete lines in `buf[a..b]`. Returns Ok(true) when the
    /// file needs no further reading.
    fn region(&mut self, s: &mut Searcher, buf: &[u8], a: usize, b: usize, out: &mut dyn Write) -> io::Result<bool> {
        let o = self.o;
        let end = if buf[b - 1] == o.eol { b - 1 } else { b };
        let mut pos = a;
        loop {
            if self.max_hit {
                self.unselected(s, buf, pos, end + 1, end, out)?;
                return Ok(self.after_left == 0);
            }
            let m = self.m.next_line(s, buf, pos, end);
            let (ms, me) = m.unwrap_or((end + 1, end + 1));
            if !o.invert {
                self.unselected(s, buf, pos, ms, end, out)?;
                if m.is_none() {
                    return Ok(false);
                }
                if self.selected(s, buf, ms, me, out)? {
                    return Ok(true);
                }
            } else {
                // Lines in [pos, ms) are selected.
                let mut p = pos;
                let plain = o.print_lines()
                    && !o.only
                    && !self.binary
                    && o.max_count.is_none()
                    && !self.show_name
                    && !o.line_number
                    && !o.byte_offset
                    && !o.context_on
                    && o.color.is_none();
                if plain && p < ms {
                    let stop = ms.min(end + 1);
                    let n = count(o.eol, &buf[p..stop.min(b)]) as u64;
                    let terminated = stop <= b && stop > p && buf[stop - 1] == o.eol;
                    let part = &buf[p..stop.min(b)];
                    if self.trim && qcore::crlf::find_crlf(part, 0).is_some() {
                        let mut part = part.to_vec();
                        let n = qcore::crlf::squeeze(&mut part);
                        out.write_all(&part[..n])?;
                    } else {
                        out.write_all(part)?;
                    }
                    let mut lines = n;
                    if !terminated {
                        out.write_all(&[o.eol])?;
                        lines += 1;
                    }
                    self.count += lines;
                    self.printed = true;
                    p = stop;
                }
                while p < ms && p <= end {
                    let le = memchr(o.eol, &buf[p..end]).map_or(end, |i| p + i);
                    if self.selected(s, buf, p, le, out)? {
                        return Ok(true);
                    }
                    p = le + 1;
                    if self.max_hit {
                        break;
                    }
                }
                if self.max_hit {
                    pos = p;
                    continue;
                }
                if m.is_none() {
                    return Ok(false);
                }
                self.unselected(s, buf, ms, me + 1, end, out)?;
            }
            pos = me + 1;
            if pos > end {
                return Ok(false);
            }
            if qcore::interrupted() {
                return Ok(true);
            }
        }
    }
}

/// Search one input. `buf` is a reusable buffer.
#[allow(clippy::too_many_arguments)]
fn grep_input(
    o: &Opts,
    m: &Matcher,
    s: &mut Searcher,
    rdr: &mut dyn Read,
    name: &str,
    show_name: bool,
    size: Option<u64>,
    out: &mut dyn Write,
    buf: &mut Vec<u8>,
) -> io::Result<FileRes> {
    if buf.len() < CHUNK {
        buf.resize(CHUNK, 0);
    }
    let mut sc = Scan {
        o,
        m,
        name,
        show_name,
        binary: false,
        trim: m.trim,
        buf_off: 0,
        ln_pos: 0,
        lineno: 1,
        after_left: 0,
        last_end: None,
        count: 0,
        printed: false,
        max_hit: false,
        hidden: false,
        width: if !o.initial_tab { 0 } else { size.map_or(i64::MAX as u64, |n| n + o.line_number as u64).max(1).ilog10() as usize + 1 },
    };
    if o.max_count == Some(0) {
        return Ok(FileRes::default());
    }
    let mut text = qcore::crlf::TextInput::new(o.text && !m.trim);
    let mut filled = 0usize; // bytes in buf
    let mut start = 0usize; // first unprocessed byte
    let mut first = true;
    let mut eof = false;
    loop {
        // Fill.
        if filled + 2 > buf.len() {
            let n = buf.len() * 2;
            buf.resize(n, 0);
        }
        let n = loop {
            match text.read(&mut buf[filled..], |d| rdr.read(d)) {
                Ok(n) => break n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        };
        if n == 0 {
            eof = true;
        }
        if eof {
            // (Not a line end that was there before.)
            buf[filled] = 0;
        }
        if first && o.eol == b'\n' {
            first = false;
            // A binary file stays as it is.
            sc.trim &= memchr(0, &buf[..filled + n]).is_none();
            if o.bin != BinMode::Text && memchr(0, &buf[..filled + n]).is_some() {
                if o.bin == BinMode::WithoutMatch {
                    return Ok(FileRes::default());
                }
                sc.binary = true;
            }
        }
        if sc.binary {
            // As in GNU grep: a NUL ends a line of a binary file.
            for b in &mut buf[filled..filled + n] {
                if *b == 0 {
                    *b = b'\n';
                }
            }
        }
        filled += n;
        // Complete lines end after the last terminator (or at EOF).
        let b = if eof {
            filled
        } else {
            match memrchr(o.eol, &buf[start..filled]) {
                Some(i) => start + i + 1,
                None => continue,
            }
        };
        if b > start {
            let done = sc.region(s, &buf[..], start, b, out)?;
            if o.flush {
                out.flush()?;
            }
            if done {
                break;
            }
        }
        if eof || qcore::interrupted() {
            break;
        }
        // Keep `before` lines of context plus the partial line.
        let mut keep = b;
        if o.before > 0 && o.print_lines() {
            let mut k = 0;
            while k < o.before && keep > 0 {
                keep = memrchr(o.eol, &buf[..keep - 1]).map_or(0, |i| i + 1);
                k += 1;
            }
        }
        if o.line_number {
            sc.lineno_of(&buf[..], keep);
        }
        buf.copy_within(keep..filled, 0);
        filled -= keep;
        start = b - keep;
        sc.ln_pos = sc.ln_pos.saturating_sub(keep);
        sc.buf_off += keep as u64;
    }
    Ok(FileRes { count: sc.count, printed: sc.printed, binary: sc.hidden })
}

// ---------------------------------------------------------------------------
// Per-file driver (shared by the sequential and parallel paths)

struct FileOut {
    out: Vec<u8>,
    err: Vec<u8>,
    selected: bool,
    error: bool,
    printed: bool,
}

enum Item {
    File { display: String, path: PathBuf, show_name: bool },
    Stdin { show_name: bool },
    Err(String),
}

fn included(o: &Opts, name: &str) -> bool {
    let base = name.rsplit('/').next().unwrap_or(name);
    let f = FnmatchFlags::default();
    let mut last: Option<bool> = None;
    for (pat, inc) in &o.filters {
        if qcore::fnmatch(pat, base, f) || qcore::fnmatch(pat, name, f) {
            last = Some(*inc);
        }
    }
    match last {
        Some(v) => v,
        None => !o.filters.first().is_some_and(|f| f.1),
    }
}

fn dir_excluded(o: &Opts, name: &str) -> bool {
    let base = name.trim_end_matches('/').rsplit('/').next().unwrap_or(name);
    o.exclude_dir.iter().any(|p| qcore::fnmatch(p, base, FnmatchFlags::default()))
}

/// Write the per-file trailer (`-c`, `-l`, `-L`).
fn trailer(o: &Opts, name: &str, show_name: bool, res: &FileRes, out: &mut dyn Write) -> io::Result<()> {
    if o.quiet {
        return Ok(());
    }
    let term: &[u8] = if o.null { b"\0" } else { b"\n" };
    if o.list {
        if res.count > 0 {
            o.fname(name, out)?;
            out.write_all(term)?;
        }
    } else if o.list_non {
        if res.count == 0 {
            o.fname(name, out)?;
            out.write_all(term)?;
        }
    } else if o.count {
        if show_name {
            o.fname(name, out)?;
            if o.null {
                out.write_all(b"\0")?;
            } else {
                o.sep(b':', out)?;
            }
        }
        writeln!(out, "{}", res.count)?;
    }
    Ok(())
}

fn search_file(o: &Opts, m: &Matcher, s: &mut Searcher, display: &str, path: &Path, show_name: bool, buf: &mut Vec<u8>) -> FileOut {
    let mut fo = FileOut { out: Vec::new(), err: Vec::new(), selected: false, error: false, printed: false };
    let mut f = match open_file(Path::new(""), &path.to_string_lossy()) {
        Ok(f) => f,
        Err(e) => {
            if !o.no_messages {
                let _ = writeln!(fo.err, "{P}: {display}: {}", qcore::strerror(&e));
            }
            fo.error = true;
            return fo;
        }
    };
    let size = f.metadata().ok().map(|m| m.len());
    match grep_input(o, m, s, &mut f, display, show_name, size, &mut fo.out, buf) {
        Ok(res) => {
            if res.binary {
                fo.err.extend_from_slice(binary_note(display).as_bytes());
            }
            fo.selected = res.count > 0;
            fo.printed = res.printed;
            let _ = trailer(o, display, show_name, &res, &mut fo.out);
        }
        Err(e) => {
            if !o.no_messages {
                let _ = writeln!(fo.err, "{P}: {display}: {}", qcore::strerror(&e));
            }
            fo.error = true;
        }
    }
    fo
}

/// Enumerate files under an operand, in order.
fn walk(o: &Opts, cwd: &Path, op: &str, default_show: bool, emit: &mut dyn FnMut(Item) -> bool) {
    let disp = if op == "." && default_show { String::new() } else { display(op) };
    let path = resolve(cwd, op);
    // stack of (display prefix, entries, index)
    struct Level {
        disp: String,
        entries: Vec<(String, PathBuf, bool, bool)>, // name, path, is_dir, is_symlink
        idx: usize,
    }
    let read = |disp: &str, p: &Path, emit: &mut dyn FnMut(Item) -> bool| -> Option<Level> {
        match std::fs::read_dir(p) {
            Ok(rd) => {
                let mut entries = Vec::new();
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let ft = e.file_type().ok();
                    let is_link = ft.is_some_and(|t| t.is_symlink());
                    let is_dir = ft.is_some_and(|t| t.is_dir());
                    entries.push((name, e.path(), is_dir, is_link));
                }
                Some(Level { disp: disp.to_string(), entries, idx: 0 })
            }
            Err(e) => {
                let shown = if disp.is_empty() { ".".to_string() } else { disp.to_string() };
                emit(Item::Err(format!("{P}: {shown}: {}", qcore::strerror(&e))));
                None
            }
        }
    };
    let mut stack: Vec<Level> = Vec::new();
    if let Some(l) = read(&disp, &path, emit) {
        stack.push(l);
    }
    while let Some(top) = stack.last_mut() {
        if top.idx >= top.entries.len() {
            stack.pop();
            continue;
        }
        let (name, p, mut is_dir, is_link) = top.entries[top.idx].clone();
        top.idx += 1;
        let d = if top.disp.is_empty() {
            name.clone()
        } else if top.disp.ends_with('/') {
            format!("{}{}", top.disp, name)
        } else {
            format!("{}/{}", top.disp, name)
        };
        if is_link {
            if !o.deref {
                continue;
            }
            is_dir = p.is_dir();
        }
        if is_dir {
            if dir_excluded(o, &name) {
                continue;
            }
            if let Some(l) = read(&d, &p, emit) {
                stack.push(l);
            }
        } else {
            if !included(o, &d) {
                continue;
            }
            if !emit(Item::File { display: d, path: p, show_name: o.with_name.unwrap_or(true) }) {
                return;
            }
        }
    }
}

/// Expand operands into items (recursing into directories as configured).
fn expand(o: &Opts, cwd: &Path, ops: &[String], multi: bool, emit: &mut dyn FnMut(Item) -> bool) {
    let show = o.with_name.unwrap_or(multi);
    for op in ops {
        if op == "-" || matches!(qcore::special_dev(op), Some(Dev::Stdin) | Some(Dev::Fd(0))) {
            if !emit(Item::Stdin { show_name: show }) {
                return;
            }
            continue;
        }
        if let Some(d @ (Dev::Null | Dev::Clipboard)) = qcore::special_dev(op) {
            let path = PathBuf::from(if d == Dev::Null { qcore::NULL_DEVICE } else { op });
            if !emit(Item::File { display: op.clone(), path, show_name: show }) {
                return;
            }
            continue;
        }
        let p = resolve(cwd, op);
        let md = std::fs::metadata(&p);
        match md {
            Ok(md) if md.is_dir() => match o.dirs {
                Dirs::Recurse => {
                    if dir_excluded(o, op) && op != "." {
                        continue;
                    }
                    walk(o, cwd, op, false, emit);
                }
                Dirs::Skip => {}
                Dirs::Read => {
                    if !emit(Item::Err(format!("{P}: {}: Is a directory", display(op)))) {
                        return;
                    }
                }
            },
            Ok(_) => {
                if !o.filters.is_empty() && !included(o, &display(op)) {
                    continue;
                }
                if !emit(Item::File { display: display(op), path: p, show_name: show }) {
                    return;
                }
            }
            Err(e) => {
                if !emit(Item::Err(format!("{P}: {}: {}", display(op), qcore::strerror(&e)))) {
                    return;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Argument parsing

const LONG: &[(&str, Arg)] = &[
    ("extended-regexp", Arg::No),
    ("fixed-strings", Arg::No),
    ("basic-regexp", Arg::No),
    ("perl-regexp", Arg::No),
    ("regexp", Arg::Req),
    ("file", Arg::Req),
    ("ignore-case", Arg::No),
    ("no-ignore-case", Arg::No),
    ("word-regexp", Arg::No),
    ("line-regexp", Arg::No),
    ("invert-match", Arg::No),
    ("count", Arg::No),
    ("files-with-matches", Arg::No),
    ("files-without-match", Arg::No),
    ("quiet", Arg::No),
    ("silent", Arg::No),
    ("no-messages", Arg::No),
    ("line-number", Arg::No),
    ("byte-offset", Arg::No),
    ("only-matching", Arg::No),
    ("with-filename", Arg::No),
    ("no-filename", Arg::No),
    ("max-count", Arg::Req),
    ("text", Arg::No),
    ("binary-files", Arg::Req),
    ("null", Arg::No),
    ("null-data", Arg::No),
    ("label", Arg::Req),
    ("recursive", Arg::No),
    ("dereference-recursive", Arg::No),
    ("include", Arg::Req),
    ("exclude", Arg::Req),
    ("exclude-from", Arg::Req),
    ("exclude-dir", Arg::Req),
    ("after-context", Arg::Req),
    ("before-context", Arg::Req),
    ("context", Arg::Req),
    ("color", Arg::Opt),
    ("colour", Arg::Opt),
    ("line-buffered", Arg::No),
    ("directories", Arg::Req),
    ("devices", Arg::Req),
    ("initial-tab", Arg::No),
    ("no-group-separator", Arg::No),
    ("group-separator", Arg::Req),
    ("binary", Arg::No),
    ("unix-byte-offsets", Arg::No),
    ("help", Arg::No),
    ("version", Arg::No),
];

const USAGE: &str = "Usage: grep [OPTION]... PATTERNS [FILE]...";

fn usage_err(ctx: &mut Ctx, msg: &str) -> i32 {
    let _ = writeln!(ctx.stderr, "{P}: {msg}\n{USAGE}\nTry 'grep --help' for more information.");
    2
}

fn split_patterns(s: &[u8], out: &mut Vec<Vec<u8>>) {
    for p in s.split(|&b| b == b'\n') {
        out.push(p.to_vec());
    }
}

/// Minimal PCRE → ERE translation for `-P`.
fn pcre_to_ere(p: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(p.len());
    let mut i = 0;
    let mut in_br = false;
    while i < p.len() {
        let c = p[i];
        if in_br {
            if c == b']' {
                in_br = false;
            }
            if c == b'\\' && i + 1 < p.len() {
                match p[i + 1] {
                    b'd' => o.extend_from_slice(b"0-9"),
                    b's' => o.extend_from_slice(b"[:space:]"),
                    b'w' => o.extend_from_slice(b"[:alnum:]_"),
                    x => o.push(x),
                }
                i += 2;
                continue;
            }
            o.push(c);
            i += 1;
            continue;
        }
        match c {
            b'[' => {
                in_br = true;
                o.push(c);
                if p.get(i + 1) == Some(&b'^') {
                    o.push(b'^');
                    i += 1;
                }
                if p.get(i + 1) == Some(&b']') {
                    o.push(b']');
                    i += 1;
                }
            }
            b'\\' if i + 1 < p.len() => {
                match p[i + 1] {
                    b'd' => o.extend_from_slice(b"[0-9]"),
                    b'D' => o.extend_from_slice(b"[^0-9]"),
                    x => {
                        o.push(b'\\');
                        o.push(x);
                    }
                }
                i += 2;
                continue;
            }
            b'(' if p.get(i + 1) == Some(&b'?') && p.get(i + 2) == Some(&b':') => {
                o.push(b'(');
                i += 3;
                continue;
            }
            b'*' | b'+' | b'?' | b'}' if p.get(i + 1) == Some(&b'?') => {
                o.push(c);
                i += 2;
                continue;
            }
            _ => o.push(c),
        }
        i += 1;
    }
    o
}

pub fn grep_main(args: &[String], ctx: &mut Ctx) -> i32 {
    let invoked = args.first().map(|s| s.as_str()).unwrap_or("grep");
    let invoked = invoked.rsplit(['/', '\\']).next().unwrap_or(invoked);
    let invoked = invoked.strip_suffix(".exe").unwrap_or(invoked);
    let mut syntax = Syntax::Basic;
    let mut fixed = false;
    let mut perl = false;
    match invoked {
        "egrep" => syntax = Syntax::Extended,
        "fgrep" => fixed = true,
        _ => {}
    }
    let mut icase = false;
    let mut word = false;
    let mut line = false;
    let mut pats: Vec<Vec<u8>> = Vec::new();
    let mut have_pats = false;
    let mut after: Option<usize> = None;
    let mut before: Option<usize> = None;
    let mut context: Option<usize> = None;
    let mut color_mode = "never".to_string();
    let mut o = Opts {
        text: true,
        invert: false,
        count: false,
        list: false,
        list_non: false,
        quiet: false,
        no_messages: false,
        line_number: false,
        byte_offset: false,
        only: false,
        with_name: None,
        max_count: None,
        bin: BinMode::Binary,
        null: false,
        eol: b'\n',
        label: "(standard input)".to_string(),
        dirs: Dirs::Read,
        deref: false,
        filters: Vec::new(),
        exclude_dir: Vec::new(),
        after: 0,
        before: 0,
        context_on: false,
        color: None,
        group_sep: Some("--".to_string()),
        initial_tab: false,
        flush: false,
    };
    let mut operands: Vec<String> = Vec::new();
    let mut i = 1;
    let mut digits: Option<usize> = None;
    let mut last_was_digit = false;

    macro_rules! num_arg {
        ($v:expr, $what:expr) => {
            match parse_num(&$v) {
                Some(n) => n as usize,
                None => {
                    let _ = writeln!(ctx.stderr, "{P}: {}: {}", $v, $what);
                    return 2;
                }
            }
        };
    }

    while i < args.len() {
        let a = &args[i];
        i += 1;
        if a == "--" {
            operands.extend(args[i..].iter().cloned());
            break;
        }
        if let Some(long) = a.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (long, None),
            };
            let (name, kind) = match resolve_long(name, LONG) {
                Ok(x) => x,
                Err(e) => return usage_err(ctx, &e),
            };
            let val = match kind {
                Arg::No => {
                    if inline.is_some() {
                        return usage_err(ctx, &format!("option '--{name}' doesn't allow an argument"));
                    }
                    None
                }
                Arg::Opt => inline,
                Arg::Req => match inline {
                    Some(v) => Some(v),
                    None => {
                        if i < args.len() {
                            i += 1;
                            Some(args[i - 1].clone())
                        } else {
                            return usage_err(ctx, &format!("option '--{name}' requires an argument"));
                        }
                    }
                },
            };
            let v = val.unwrap_or_default();
            match name {
                "extended-regexp" => {
                    syntax = Syntax::Extended;
                    fixed = false;
                    perl = false;
                }
                "fixed-strings" => {
                    fixed = true;
                    perl = false;
                }
                "basic-regexp" => {
                    syntax = Syntax::Basic;
                    fixed = false;
                    perl = false;
                }
                "perl-regexp" => {
                    perl = true;
                    fixed = false;
                }
                "regexp" => {
                    split_patterns(&qcore::bytes::raw(&v), &mut pats);
                    have_pats = true;
                }
                "file" => match crate::common::read_operand(ctx, &v) {
                    Ok(data) => {
                        have_pats = true;
                        add_pattern_file(&data, &mut pats);
                    }
                    Err(e) => {
                        let _ = writeln!(ctx.stderr, "{P}: {v}: {}", qcore::strerror(&e));
                        return 2;
                    }
                },
                "ignore-case" => icase = true,
                "no-ignore-case" => icase = false,
                "word-regexp" => word = true,
                "line-regexp" => line = true,
                "invert-match" => o.invert = true,
                "count" => o.count = true,
                "files-with-matches" => {
                    o.list = true;
                    o.list_non = false;
                }
                "files-without-match" => {
                    o.list_non = true;
                    o.list = false;
                }
                "quiet" | "silent" => o.quiet = true,
                "no-messages" => o.no_messages = true,
                "line-number" => o.line_number = true,
                "byte-offset" => o.byte_offset = true,
                "only-matching" => o.only = true,
                "with-filename" => o.with_name = Some(true),
                "no-filename" => o.with_name = Some(false),
                "max-count" => {
                    o.max_count = match v.parse::<i64>() {
                        Ok(n) if n < 0 => None,
                        Ok(n) => Some(n as u64),
                        Err(_) => {
                            let _ = writeln!(ctx.stderr, "{P}: invalid max count");
                            return 2;
                        }
                    }
                }
                "text" => o.bin = BinMode::Text,
                "binary-files" => {
                    o.bin = match v.as_str() {
                        "binary" => BinMode::Binary,
                        "text" => BinMode::Text,
                        "without-match" => BinMode::WithoutMatch,
                        _ => {
                            let _ = writeln!(ctx.stderr, "{P}: unknown binary-files type");
                            return 2;
                        }
                    }
                }
                "null" => o.null = true,
                "null-data" => o.eol = 0,
                "label" => o.label = v,
                "recursive" => {
                    o.dirs = Dirs::Recurse;
                    o.deref = false;
                }
                "dereference-recursive" => {
                    o.dirs = Dirs::Recurse;
                    o.deref = true;
                }
                "include" => o.filters.push((v, true)),
                "exclude" => o.filters.push((v, false)),
                "exclude-from" => match crate::common::read_operand(ctx, &v) {
                    Ok(data) => {
                        for l in String::from_utf8_lossy(&data).lines() {
                            let l = l.trim_end_matches('\r');
                            if !l.is_empty() {
                                o.filters.push((l.to_string(), false));
                            }
                        }
                    }
                    Err(e) => {
                        let _ = writeln!(ctx.stderr, "{P}: {v}: {}", qcore::strerror(&e));
                        return 2;
                    }
                },
                "exclude-dir" => o.exclude_dir.push(v),
                "after-context" => after = Some(num_arg!(v, "invalid context length argument")),
                "before-context" => before = Some(num_arg!(v, "invalid context length argument")),
                "context" => context = Some(num_arg!(v, "invalid context length argument")),
                "color" | "colour" => {
                    color_mode = if v.is_empty() { "auto".to_string() } else { v };
                }
                "line-buffered" => o.flush = true,
                "binary" => o.text = false,
                "unix-byte-offsets" => {}
                "directories" => {
                    o.dirs = match v.as_str() {
                        "read" => Dirs::Read,
                        "skip" => Dirs::Skip,
                        "recurse" => Dirs::Recurse,
                        _ => return usage_err(ctx, &format!("invalid argument '{v}' for '--directories'")),
                    }
                }
                "devices" => {}
                "initial-tab" => o.initial_tab = true,
                "no-group-separator" => o.group_sep = None,
                "group-separator" => o.group_sep = Some(v),
                "help" => {
                    let _ = writeln!(ctx.stdout, "{USAGE}\nSearch for PATTERNS in each FILE.\nSee GNU grep documentation; supported: -EFGP -e -f -i -v -w -x -c -l -L -n -h -H -o -q -s -b -m -a -I -z -Z -r -R -A -B -C --color --include --exclude --exclude-dir --label");
                    return 0;
                }
                "version" => {
                    let _ = writeln!(ctx.stdout, "grep (qpsh qtext) 3.11");
                    return 0;
                }
                _ => {}
            }
            last_was_digit = false;
            continue;
        }
        if a.len() > 1 && a.starts_with('-') {
            let b = a.as_bytes();
            let mut j = 1;
            while j < b.len() {
                let c = b[j];
                j += 1;
                if c.is_ascii_digit() {
                    let d = (c - b'0') as usize;
                    digits = Some(if last_was_digit { digits.unwrap_or(0).saturating_mul(10).saturating_add(d) } else { d });
                    last_was_digit = true;
                    continue;
                }
                last_was_digit = false;
                let needs = matches!(c, b'e' | b'f' | b'm' | b'A' | b'B' | b'C' | b'd' | b'D' | b'X');
                let val = if needs {
                    if j < b.len() {
                        let v = String::from_utf8_lossy(&b[j..]).into_owned();
                        j = b.len();
                        v
                    } else if i < args.len() {
                        i += 1;
                        args[i - 1].clone()
                    } else {
                        return usage_err(ctx, &format!("option requires an argument -- '{}'", c as char));
                    }
                } else {
                    String::new()
                };
                match c {
                    b'E' => {
                        syntax = Syntax::Extended;
                        fixed = false;
                        perl = false;
                    }
                    b'F' => {
                        fixed = true;
                        perl = false;
                    }
                    b'G' => {
                        syntax = Syntax::Basic;
                        fixed = false;
                        perl = false;
                    }
                    b'P' => {
                        perl = true;
                        fixed = false;
                    }
                    b'e' => {
                        split_patterns(&qcore::bytes::raw(&val), &mut pats);
                        have_pats = true;
                    }
                    b'f' => match crate::common::read_operand(ctx, &val) {
                        Ok(data) => {
                            have_pats = true;
                            add_pattern_file(&data, &mut pats);
                        }
                        Err(e) => {
                            let _ = writeln!(ctx.stderr, "{P}: {val}: {}", qcore::strerror(&e));
                            return 2;
                        }
                    },
                    b'i' | b'y' => icase = true,
                    b'v' => o.invert = true,
                    b'w' => word = true,
                    b'x' => line = true,
                    b'c' => o.count = true,
                    b'l' => {
                        o.list = true;
                        o.list_non = false;
                    }
                    b'L' => {
                        o.list_non = true;
                        o.list = false;
                    }
                    b'q' => o.quiet = true,
                    b's' => o.no_messages = true,
                    b'n' => o.line_number = true,
                    b'b' => o.byte_offset = true,
                    b'o' => o.only = true,
                    b'h' => o.with_name = Some(false),
                    b'H' => o.with_name = Some(true),
                    b'a' => o.bin = BinMode::Text,
                    b'I' => o.bin = BinMode::WithoutMatch,
                    b'z' => o.eol = 0,
                    b'Z' => o.null = true,
                    b'r' => {
                        o.dirs = Dirs::Recurse;
                        o.deref = false;
                    }
                    b'R' => {
                        o.dirs = Dirs::Recurse;
                        o.deref = true;
                    }
                    b'T' => o.initial_tab = true,
                    b'U' => o.text = false,
                    b'u' => {}
                    b'V' => {
                        let _ = writeln!(ctx.stdout, "grep (qpsh qtext) 3.11");
                        return 0;
                    }
                    b'm' => {
                        o.max_count = match val.parse::<i64>() {
                            Ok(n) if n < 0 => None,
                            Ok(n) => Some(n as u64),
                            Err(_) => {
                                let _ = writeln!(ctx.stderr, "{P}: invalid max count");
                                return 2;
                            }
                        }
                    }
                    b'A' => after = Some(num_arg!(val, "invalid context length argument")),
                    b'B' => before = Some(num_arg!(val, "invalid context length argument")),
                    b'C' => context = Some(num_arg!(val, "invalid context length argument")),
                    b'd' => {
                        o.dirs = match val.as_str() {
                            "read" => Dirs::Read,
                            "skip" => Dirs::Skip,
                            "recurse" => Dirs::Recurse,
                            _ => return usage_err(ctx, &format!("invalid argument '{val}' for '--directories'")),
                        }
                    }
                    b'D' | b'X' => {}
                    _ => return usage_err(ctx, &format!("invalid option -- '{}'", c as char)),
                }
            }
            continue;
        }
        last_was_digit = false;
        operands.push(a.clone());
    }
    if context.is_none() {
        context = digits;
    }
    if !have_pats {
        if operands.is_empty() {
            let _ = writeln!(ctx.stderr, "{USAGE}\nTry 'grep --help' for more information.");
            return 2;
        }
        let p = operands.remove(0);
        split_patterns(&qcore::bytes::raw(&p), &mut pats);
    }
    // Offsets are those of the file, and a pattern with a CR is to find it.
    o.text &= !o.byte_offset && !pats.iter().any(|p| p.contains(&b'\r') || perl && qcore::crlf::asks_for_cr(p)) && !qcore::crlf::keep_cr(|k| ctx.var(k).map(|v| v.to_string()));
    o.after = after.or(context).unwrap_or(0);
    o.before = before.or(context).unwrap_or(0);
    o.context_on = after.is_some() || before.is_some() || context.is_some();
    let color = match color_mode.as_str() {
        "always" | "yes" | "force" => true,
        "never" | "no" | "none" => false,
        "auto" | "tty" | "if-tty" => ctx.stdout_tty && ctx.var("TERM") != Some("dumb"),
        _ => return usage_err(ctx, &format!("invalid argument '{color_mode}' for '--color'")),
    };
    if color {
        let mut c = Colors::default();
        if let Some(gc) = ctx.var("GREP_COLOR") {
            if !gc.is_empty() {
                c.ms = gc.to_string();
                c.mc = gc.to_string();
            }
        }
        if let Some(spec) = ctx.var("GREP_COLORS") {
            c.parse(spec);
        }
        o.color = Some(c);
    }

    if o.max_count == Some(0) && !o.list_non {
        return 1;
    }

    // Compile.
    let nl = o.eol == b'\n';
    let cfg = Config {
        syntax,
        fixed,
        icase,
        newline: nl,
        never_nl: nl,
        word: word && !line,
        line,
        anchor_nl: false,
        lines: nl,
        leading_repeat: qregex::LeadingRepeat::Ignored,
        c_escapes: perl,
        lone_paren: !perl,
        check_brackets: true,
        ..Config::default()
    };
    let re = match Regex::with_config(&pats, &cfg) {
        Ok(r) => r,
        Err(e) => {
            if perl {
                let tp: Vec<Vec<u8>> = pats.iter().map(|p| pcre_to_ere(p)).collect();
                let cfg2 = Config { syntax: Syntax::Extended, ..cfg };
                match Regex::with_config(&tp, &cfg2) {
                    Ok(r) => r,
                    Err(e2) => {
                        let _ = writeln!(ctx.stderr, "{P}: warning: -P is not supported; treating it as -E");
                        let _ = writeln!(ctx.stderr, "{P}: {e2}");
                        return 2;
                    }
                }
            } else {
                let _ = writeln!(ctx.stderr, "{P}: {e}");
                return 2;
            }
        }
    };
    let re = if perl && pats.iter().any(|p| p.windows(2).any(|w| w[0] == b'\\' && (w[1] == b'd' || w[1] == b'D'))) {
        // \d means digit in PCRE: retranslate.
        let tp: Vec<Vec<u8>> = pats.iter().map(|p| pcre_to_ere(p)).collect();
        Regex::with_config(&tp, &Config { syntax: Syntax::Extended, ..cfg }).unwrap_or(re)
    } else {
        re
    };
    let mode = if re.has_backrefs() || !nl {
        Mode::PerLine
    } else if let Some(l) = re.as_literal() {
        if l.contains(&o.eol) { Mode::Dfa } else { Mode::Literal(Finder::new(l)) }
    } else if re.required_literal().len() >= 2 && re.literal_prefix().len() < 2 {
        Mode::Required(Finder::new(re.required_literal()))
    } else {
        Mode::Dfa
    };
    let trim = o.text && o.eol == b'\n' && !matches!(mode, Mode::Dfa);
    let m = Matcher { re, mode, eol: o.eol, trim };

    let recursive = o.dirs == Dirs::Recurse;
    let no_operands = operands.is_empty();
    if no_operands {
        operands.push(if recursive { ".".to_string() } else { "-".to_string() });
    }
    let multi = operands.len() > 1;
    run(ctx, &o, &m, &operands, multi, recursive && no_operands)
}

fn add_pattern_file(data: &[u8], pats: &mut Vec<Vec<u8>>) {
    if data.is_empty() {
        return;
    }
    let d = data.strip_suffix(b"\n").unwrap_or(data);
    for l in d.split(|&b| b == b'\n') {
        let l = l.strip_suffix(b"\r").unwrap_or(l);
        pats.push(l.to_vec());
    }
}

struct Status {
    selected: bool,
    error: bool,
}

fn run(ctx: &mut Ctx, o: &Opts, m: &Matcher, ops: &[String], multi: bool, implicit_dot: bool) -> i32 {
    let mut st = Status { selected: false, error: false };
    let cwd = ctx.cwd.to_path_buf();
    let parallel = !o.quiet
        && !ops.iter().any(|op| op == "-" || qcore::special_dev(op).is_some())
        && (o.dirs == Dirs::Recurse || ops.len() >= 4);
    let r = if parallel {
        run_parallel(ctx, o, m, &cwd, ops, multi, implicit_dot, &mut st)
    } else {
        run_seq(ctx, o, m, &cwd, ops, multi, implicit_dot, &mut st)
    };
    if let Err(e) = r {
        if !qcore::is_broken_pipe(&e) {
            let _ = writeln!(ctx.stderr, "{P}: write error: {}", qcore::strerror(&e));
            return 2;
        }
    }
    if qcore::interrupted() {
        return 130;
    }
    if o.quiet && st.selected {
        0
    } else if st.error {
        2
    } else if st.selected {
        0
    } else {
        1
    }
}

#[allow(clippy::too_many_arguments)]
fn expand_ops(o: &Opts, cwd: &Path, ops: &[String], multi: bool, implicit_dot: bool, emit: &mut dyn FnMut(Item) -> bool) {
    if implicit_dot {
        walk(o, cwd, ".", true, emit);
    } else {
        expand(o, cwd, ops, multi, emit);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_seq(ctx: &mut Ctx, o: &Opts, m: &Matcher, cwd: &Path, ops: &[String], multi: bool, implicit_dot: bool, st: &mut Status) -> io::Result<()> {
    let mut items = Vec::new();
    expand_ops(o, cwd, ops, multi, implicit_dot, &mut |it| {
        items.push(it);
        true
    });
    let mut s = m.re.searcher();
    let mut buf = Vec::new();
    let sep = o.group_sep_line();
    let mut used = false;
    let mut out = BufWriter::with_capacity(ctx.out_buffer(OUTBUF), &mut *ctx.stdout);
    for it in items {
        if qcore::interrupted() {
            break;
        }
        let (name, path, show_name) = match it {
            Item::Err(msg) => {
                st.error = true;
                if !o.no_messages {
                    out.flush()?;
                    let _ = writeln!(ctx.stderr, "{msg}");
                }
                continue;
            }
            Item::Stdin { show_name } => (o.label.clone(), None, show_name),
            Item::File { display, path, show_name } => (display, Some(path), show_name),
        };
        let mut file;
        let mut size = None;
        let input: &mut dyn Read = match path {
            None => &mut *ctx.stdin,
            Some(p) => match open_file(Path::new(""), &p.to_string_lossy()) {
                Ok(f) => {
                    size = f.metadata().ok().map(|m| m.len());
                    file = qcore::signals::FileReader(f);
                    &mut file
                }
                Err(e) => {
                    st.error = true;
                    if !o.no_messages {
                        out.flush()?;
                        let _ = writeln!(ctx.stderr, "{P}: {name}: {}", qcore::strerror(&e));
                    }
                    continue;
                }
            },
        };
        match search_direct(o, m, &mut s, input, &name, show_name, size, &mut buf, &mut out, &sep, &mut used)? {
            Ok(res) => {
                if res.binary {
                    out.flush()?;
                    let _ = write!(ctx.stderr, "{}", binary_note(&name));
                }
                if res.count > 0 {
                    st.selected = true;
                    if o.quiet {
                        break;
                    }
                }
            }
            Err(e) => {
                st.error = true;
                if !o.no_messages {
                    out.flush()?;
                    let _ = writeln!(ctx.stderr, "{P}: {name}: {}", qcore::strerror(&e));
                }
            }
        }
    }
    out.flush()
}

/// Search one input, writing directly to `out` (sequential path). The outer
/// error is `out`'s, the inner one the input's.
#[allow(clippy::too_many_arguments)]
fn search_direct(
    o: &Opts,
    m: &Matcher,
    s: &mut Searcher,
    input: &mut dyn Read,
    name: &str,
    show_name: bool,
    size: Option<u64>,
    buf: &mut Vec<u8>,
    out: &mut dyn Write,
    sep: &Option<Vec<u8>>,
    used: &mut bool,
) -> io::Result<io::Result<FileRes>> {
    // Write through a small adapter that emits the group separator before
    // the first byte of this file's output when needed.
    struct SepW<'a> {
        inner: &'a mut dyn Write,
        pending: Option<&'a [u8]>,
        err: Option<io::Error>,
    }
    impl Write for SepW<'_> {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            if b.is_empty() {
                return Ok(0);
            }
            if let Some(p) = self.pending.take() {
                self.inner.write_all(p)?;
            }
            match self.inner.write_all(b) {
                Ok(()) => Ok(b.len()),
                Err(e) => {
                    let k = e.kind();
                    self.err = Some(e);
                    Err(io::Error::from(k))
                }
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            self.inner.flush()
        }
    }
    let pending = if *used && o.context_on && o.print_lines() { sep.as_deref() } else { None };
    let mut w = SepW { inner: out, pending, err: None };
    let r = grep_input(o, m, s, input, name, show_name, size, &mut w, buf);
    if let Some(e) = w.err.take() {
        return Err(e);
    }
    w.pending = None;
    match r {
        Ok(res) => {
            *used |= res.printed;
            trailer(o, name, show_name, &res, &mut w)?;
            Ok(Ok(res))
        }
        Err(e) if qcore::is_broken_pipe(&e) => Err(e),
        Err(e) => Ok(Err(e)),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_parallel(ctx: &mut Ctx, o: &Opts, m: &Matcher, cwd: &Path, ops: &[String], multi: bool, implicit_dot: bool, st: &mut Status) -> io::Result<()> {
    struct WorkQ {
        items: VecDeque<(usize, Item)>,
        done: bool,
    }
    struct Results {
        map: BTreeMap<usize, FileOut>,
        total: Option<usize>,
        next: usize,
    }
    const WINDOW: usize = 512;
    let queue = Mutex::new(WorkQ { items: VecDeque::new(), done: false });
    let cv_work = Condvar::new();
    let results = Mutex::new(Results { map: BTreeMap::new(), total: None, next: 0 });
    let cv_res = Condvar::new();
    let stop = AtomicBool::new(false);
    let nworkers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 16);
    let sep = o.group_sep_line();
    fn lk<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }
    let lock = lk::<WorkQ>;
    let lockr = lk::<Results>;

    std::thread::scope(|scope| -> io::Result<()> {
        // Walker.
        scope.spawn(|| {
            let mut seq = 0usize;
            expand_ops(o, cwd, ops, multi, implicit_dot, &mut |it| {
                if stop.load(Ordering::Relaxed) || qcore::interrupted() {
                    return false;
                }
                let mut q = lock(&queue);
                q.items.push_back((seq, it));
                seq += 1;
                drop(q);
                cv_work.notify_one();
                true
            });
            let mut q = lock(&queue);
            q.done = true;
            drop(q);
            cv_work.notify_all();
            let mut r = lockr(&results);
            r.total = Some(seq);
            drop(r);
            cv_res.notify_all();
        });
        // Workers.
        for _ in 0..nworkers {
            scope.spawn(|| {
                let mut s = m.re.searcher();
                let mut buf = Vec::new();
                loop {
                    let job = {
                        let mut q = lock(&queue);
                        loop {
                            if stop.load(Ordering::Relaxed) {
                                break None;
                            }
                            if let Some(j) = q.items.pop_front() {
                                break Some(j);
                            }
                            if q.done {
                                break None;
                            }
                            q = cv_work.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let (seq, item) = match job {
                        Some(j) => j,
                        None => break,
                    };
                    // Backpressure: don't run too far ahead of the writer.
                    {
                        let mut r = lockr(&results);
                        while seq > r.next + WINDOW && !stop.load(Ordering::Relaxed) {
                            r = cv_res.wait(r).unwrap_or_else(|e| e.into_inner());
                        }
                    }
                    let fo = match item {
                        Item::Err(msg) => FileOut {
                            out: Vec::new(),
                            err: if o.no_messages { Vec::new() } else { format!("{msg}\n").into_bytes() },
                            selected: false,
                            error: true,
                            printed: false,
                        },
                        Item::Stdin { .. } => FileOut { out: Vec::new(), err: Vec::new(), selected: false, error: false, printed: false },
                        Item::File { display, path, show_name } => {
                            if stop.load(Ordering::Relaxed) || qcore::interrupted() {
                                FileOut { out: Vec::new(), err: Vec::new(), selected: false, error: false, printed: false }
                            } else {
                                search_file(o, m, &mut s, &display, &path, show_name, &mut buf)
                            }
                        }
                    };
                    if buf.len() > 8 * CHUNK {
                        buf = Vec::new();
                    }
                    let mut r = lockr(&results);
                    r.map.insert(seq, fo);
                    drop(r);
                    cv_res.notify_all();
                }
            });
        }
        // Ordered writer (this thread).
        let mut used = false;
        let mut out = BufWriter::with_capacity(ctx.out_buffer(OUTBUF), &mut *ctx.stdout);
        let res: io::Result<()> = (|| {
            loop {
                let fo = {
                    let mut r = lockr(&results);
                    loop {
                        let k = r.next;
                        if let Some(fo) = r.map.remove(&k) {
                            r.next += 1;
                            break Some(fo);
                        }
                        if r.total == Some(r.next) || qcore::interrupted() {
                            break None;
                        }
                        r = cv_res.wait(r).unwrap_or_else(|e| e.into_inner());
                    }
                };
                cv_res.notify_all();
                let fo = match fo {
                    Some(f) => f,
                    None => break,
                };
                if fo.printed && used && o.context_on {
                    if let Some(g) = &sep {
                        out.write_all(g)?;
                    }
                }
                used |= fo.printed;
                out.write_all(&fo.out)?;
                if !fo.err.is_empty() {
                    out.flush()?;
                    let _ = ctx.stderr.write_all(&fo.err);
                }
                st.selected |= fo.selected;
                st.error |= fo.error;
            }
            out.flush()
        })();
        stop.store(true, Ordering::Relaxed);
        cv_work.notify_all();
        cv_res.notify_all();
        res
    })
}
