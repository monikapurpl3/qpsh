//! Interactive and everyday commands: clear/cls/reset, tput, less/more,
//! watch, pgrep/pkill/killall/pidof, free, uptime, file, tree,
//! dos2unix/unix2dos, cksum, iconv, cal, whereis.

use std::io::{BufWriter, Read, Write};
use std::path::Path;

use crate::common::*;
use crate::win;
use qcore::Ctx;

/// Format a Unix time in the shell's local zone (TZ or Windows zone).
fn local(ctx: &Ctx, secs: i64, fmt: &str) -> String {
    let zone = crate::time::zone_from_env(ctx.env);
    crate::time::strftime(fmt, &crate::time::to_tm(secs, 0, &zone))
}

fn now_secs() -> i64 {
    crate::time::now().0
}

pub const APPLETS: &[(&str, Applet)] = &[
    ("clear", clear),
    ("cls", clear),
    ("reset", reset),
    ("tput", tput),
    ("less", less),
    ("more", more),
    ("watch", watch),
    ("pgrep", pgrep),
    ("pkill", pkill),
    ("killall", killall),
    ("pidof", pidof),
    ("free", free),
    ("uptime", uptime),
    ("file", file),
    ("tree", tree),
    ("dos2unix", dos2unix),
    ("unix2dos", unix2dos),
    ("cksum", cksum),
    ("iconv", iconv),
    ("cal", cal),
    ("whereis", whereis),
];

// ------------------------------------------------------------ console

type H = *mut core::ffi::c_void;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Coord {
    x: i16,
    y: i16,
}

type Csbi = win::ConsoleScreenBufferInfo;
use win::GetConsoleScreenBufferInfo;

#[repr(C)]
#[derive(Clone, Copy)]
struct InputRecord {
    event_type: u16,
    _pad: u16,
    // KEY_EVENT_RECORD: bKeyDown, wRepeatCount, wVirtualKeyCode,
    // wVirtualScanCode, uChar, dwControlKeyState
    key_down: i32,
    repeat: u16,
    vk: u16,
    scan: u16,
    ch: u16,
    ctrl: u32,
}

#[repr(C)]
struct MemStatus {
    len: u32,
    load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page: u64,
    avail_page: u64,
    total_virt: u64,
    avail_virt: u64,
    avail_ext: u64,
}

#[repr(C)]
#[derive(Default)]
struct PerfInfo {
    cb: u32,
    commit_total: usize,
    commit_limit: usize,
    commit_peak: usize,
    phys_total: usize,
    phys_avail: usize,
    system_cache: usize,
    kernel_total: usize,
    kernel_paged: usize,
    kernel_nonpaged: usize,
    page_size: usize,
    handles: u32,
    processes: u32,
    threads: u32,
}

unsafe extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *mut core::ffi::c_void, disp: u32, flags: u32, tmpl: H) -> H;
    fn CloseHandle(h: H) -> i32;
    fn GetConsoleMode(h: H, mode: *mut u32) -> i32;
    fn SetConsoleMode(h: H, mode: u32) -> i32;
    fn FillConsoleOutputCharacterW(h: H, c: u16, len: u32, at: Coord, written: *mut u32) -> i32;
    fn FillConsoleOutputAttribute(h: H, a: u16, len: u32, at: Coord, written: *mut u32) -> i32;
    fn SetConsoleCursorPosition(h: H, at: Coord) -> i32;
    fn ReadConsoleInputW(h: H, buf: *mut InputRecord, len: u32, read: *mut u32) -> i32;
    fn WaitForSingleObject(h: H, ms: u32) -> u32;
    fn GetTickCount64() -> u64;
    fn GlobalMemoryStatusEx(m: *mut MemStatus) -> i32;
    fn K32GetPerformanceInfo(p: *mut PerfInfo, cb: u32) -> i32;
    fn MultiByteToWideChar(cp: u32, flags: u32, s: *const u8, n: i32, w: *mut u16, wn: i32) -> i32;
    fn WideCharToMultiByte(cp: u32, flags: u32, w: *const u16, wn: i32, s: *mut u8, n: i32, def: *const u8, used: *mut i32) -> i32;
}

fn memory() -> Option<MemStatus> {
    // SAFETY: plain numbers; the structure has its size in it.
    unsafe {
        let mut m: MemStatus = std::mem::zeroed();
        m.len = std::mem::size_of::<MemStatus>() as u32;
        (GlobalMemoryStatusEx(&mut m) != 0).then_some(m)
    }
}

/// Free and total physical memory, and what can still be committed.
pub(crate) fn free_memory() -> Option<(u64, u64, u64)> {
    memory().map(|m| (m.avail_phys, m.total_phys, m.avail_page))
}

const INVALID: H = -1isize as H;

struct Console {
    out: H,
    inp: H,
    out_mode: u32,
    in_mode: u32,
}

/// Columns and rows of the console, wherever the output goes.
pub(crate) fn console_size() -> Option<(usize, usize)> {
    let name: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
    let mut i = Csbi::default();
    // SAFETY: NUL-terminated name; the handle is closed after use.
    unsafe {
        let h = CreateFileW(name.as_ptr(), 0xC000_0000, 3, std::ptr::null_mut(), 3, 0, std::ptr::null_mut());
        if h == INVALID || h.is_null() {
            return None;
        }
        let ok = GetConsoleScreenBufferInfo(h, &mut i) != 0;
        CloseHandle(h);
        ok.then(|| ((i.right - i.left) as usize + 1, (i.bottom - i.top) as usize + 1))
    }
}

impl Console {
    fn open() -> Option<Console> {
        let w = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        // GENERIC_READ|GENERIC_WRITE, share read|write, OPEN_EXISTING
        let out = unsafe { CreateFileW(w("CONOUT$").as_ptr(), 0xC000_0000, 3, std::ptr::null_mut(), 3, 0, std::ptr::null_mut()) };
        if out == INVALID || out.is_null() {
            return None;
        }
        let inp = unsafe { CreateFileW(w("CONIN$").as_ptr(), 0xC000_0000, 3, std::ptr::null_mut(), 3, 0, std::ptr::null_mut()) };
        let mut c = Console { out, inp, out_mode: 0, in_mode: 0 };
        unsafe {
            GetConsoleMode(out, &mut c.out_mode);
            if inp != INVALID && !inp.is_null() {
                GetConsoleMode(inp, &mut c.in_mode);
            }
        }
        Some(c)
    }
    /// Turn on VT processing; false on consoles without it.
    fn vt(&self) -> bool {
        unsafe { SetConsoleMode(self.out, self.out_mode | 0x0004 | 0x0001) != 0 }
    }
    fn raw_input(&self) {
        if self.inp != INVALID && !self.inp.is_null() {
            // ENABLE_EXTENDED_FLAGS | ENABLE_WINDOW_INPUT; no line input, echo or Ctrl-C processing.
            unsafe { SetConsoleMode(self.inp, 0x0080 | 0x0008) };
        }
    }
    fn size(&self) -> (usize, usize) {
        let mut i = Csbi::default();
        if unsafe { GetConsoleScreenBufferInfo(self.out, &mut i) } != 0 {
            (((i.right - i.left) as i32 + 1).max(20) as usize, ((i.bottom - i.top) as i32 + 1).max(5) as usize)
        } else {
            (80, 25)
        }
    }
    /// Clear without VT sequences (very old consoles).
    fn clear_classic(&self) {
        let mut i = Csbi::default();
        unsafe {
            if GetConsoleScreenBufferInfo(self.out, &mut i) == 0 {
                return;
            }
            let n = i.size_x as u32 * i.size_y as u32;
            let mut w = 0;
            FillConsoleOutputCharacterW(self.out, b' ' as u16, n, Coord::default(), &mut w);
            FillConsoleOutputAttribute(self.out, i.attrs, n, Coord::default(), &mut w);
            SetConsoleCursorPosition(self.out, Coord::default());
        }
    }
    /// Next key: (virtual key, char, ctrl state). None when the wait times out.
    fn key(&self, timeout_ms: u32) -> Option<(u16, char, u32)> {
        if self.inp == INVALID || self.inp.is_null() {
            return None;
        }
        loop {
            if unsafe { WaitForSingleObject(self.inp, timeout_ms) } != 0 {
                return None;
            }
            let mut r: InputRecord = unsafe { std::mem::zeroed() };
            let mut n = 0;
            if unsafe { ReadConsoleInputW(self.inp, &mut r, 1, &mut n) } == 0 || n == 0 {
                return None;
            }
            if r.event_type == 1 && r.key_down != 0 {
                let c = char::from_u32(r.ch as u32).unwrap_or('\0');
                return Some((r.vk, c, r.ctrl));
            }
            if r.event_type == 4 {
                // Window resized: report as a pseudo key.
                return Some((0xFFFF, '\0', 0));
            }
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        unsafe {
            SetConsoleMode(self.out, self.out_mode);
            CloseHandle(self.out);
            if self.inp != INVALID && !self.inp.is_null() {
                SetConsoleMode(self.inp, self.in_mode);
                CloseHandle(self.inp);
            }
        }
    }
}

fn out(ctx: &mut Ctx, prog: &str, s: &str) -> i32 {
    match ctx.stdout.write_all(s.as_bytes()).and_then(|_| ctx.stdout.flush()) {
        Ok(()) => 0,
        Err(e) => write_failed(ctx.stderr, prog, &e),
    }
}

// ------------------------------------------------------------ clear / reset / tput

pub fn clear(args: &[String], ctx: &mut Ctx) -> i32 {
    let prog = if args[0] == "cls" { "cls" } else { "clear" };
    let mut keep = false;
    for a in &args[1..] {
        match a.as_str() {
            "-x" => keep = true,
            "-V" | "--version" => return version(ctx.stdout, prog),
            "--help" => return help(ctx.stdout, "Usage: clear [-x]\nClear the terminal screen (also: cls).\n\n  -x  keep the scrollback\n"),
            _ => {}
        }
    }
    if ctx.stdout_tty {
        if let Some(c) = Console::open() {
            if !c.vt() {
                c.clear_classic();
                return 0;
            }
        }
    }
    out(ctx, prog, if keep { "\x1b[H\x1b[2J" } else { "\x1b[H\x1b[2J\x1b[3J" })
}

pub fn reset(_args: &[String], ctx: &mut Ctx) -> i32 {
    if ctx.stdout_tty {
        if let Some(c) = Console::open() {
            if !c.vt() {
                c.clear_classic();
                return 0;
            }
        }
    }
    // Soft reset, normal attributes, visible cursor, main screen, clear.
    out(ctx, "reset", "\x1b[!p\x1b[0m\x1b[?25h\x1b[?1049l\x1b[H\x1b[2J\x1b[3J")
}

pub fn tput(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut a: Vec<&str> = args[1..].iter().map(|s| s.as_str()).collect();
    while a.first().is_some_and(|x| x.starts_with("-T") || *x == "-S") {
        if a[0] == "-T" {
            a.remove(0);
        }
        a.remove(0);
    }
    let Some(&cap) = a.first() else {
        err(ctx.stderr, "tput", "usage: tput [-T term] capname [parameters]");
        return 2;
    };
    let n = |i: usize| a.get(i).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
    let size = || Console::open().map(|c| c.size()).unwrap_or((80, 24));
    let color = |n: i64, base: i64| if n < 8 { format!("\x1b[{}m", base + n) } else { format!("\x1b[{};5;{}m", base + 8, n) };
    let s: String = match cap {
        "cols" => format!("{}\n", size().0),
        "lines" => format!("{}\n", size().1),
        "colors" => "256\n".into(),
        "longname" => "xterm with 256 colors".into(),
        "clear" => "\x1b[H\x1b[2J".into(),
        "sgr0" => "\x1b[0m".into(),
        "bold" => "\x1b[1m".into(),
        "dim" => "\x1b[2m".into(),
        "sitm" => "\x1b[3m".into(),
        "ritm" => "\x1b[23m".into(),
        "smul" => "\x1b[4m".into(),
        "rmul" => "\x1b[24m".into(),
        "rev" | "smso" => "\x1b[7m".into(),
        "rmso" => "\x1b[27m".into(),
        "blink" => "\x1b[5m".into(),
        "setaf" => color(n(1), 30),
        "setab" => color(n(1), 40),
        "cup" => format!("\x1b[{};{}H", n(1) + 1, n(2) + 1),
        "home" => "\x1b[H".into(),
        "el" => "\x1b[K".into(),
        "el1" => "\x1b[1K".into(),
        "ed" => "\x1b[J".into(),
        "civis" => "\x1b[?25l".into(),
        "cnorm" => "\x1b[?25h".into(),
        "smcup" => "\x1b[?1049h".into(),
        "rmcup" => "\x1b[?1049l".into(),
        "sc" => "\x1b7".into(),
        "rc" => "\x1b8".into(),
        "cuu1" => "\x1b[A".into(),
        "cud1" => "\n".into(),
        "cuf1" => "\x1b[C".into(),
        "cub1" => "\x08".into(),
        "cuu" => format!("\x1b[{}A", n(1)),
        "cud" => format!("\x1b[{}B", n(1)),
        "cuf" => format!("\x1b[{}C", n(1)),
        "cub" => format!("\x1b[{}D", n(1)),
        "hpa" => format!("\x1b[{}G", n(1) + 1),
        "bel" => "\x07".into(),
        "init" | "reset" => "\x1b[0m\x1b[?25h".into(),
        _ => {
            err(ctx.stderr, "tput", format!("unknown terminfo capability '{cap}'"));
            return 4;
        }
    };
    out(ctx, "tput", &s)
}

// ------------------------------------------------------------ less / more

struct PagerOpts {
    raw: bool,
    quit_if_one_screen: bool,
    no_alt: bool,
    icase: bool,
    quit_at_eof: bool,
    more_style: bool,
    line_numbers: bool,
}

fn parse_pager_flags(o: &mut PagerOpts, s: &str) {
    for c in s.trim_start_matches('-').chars() {
        match c {
            'R' | 'r' => o.raw = true,
            'F' => o.quit_if_one_screen = true,
            'X' => o.no_alt = true,
            'i' | 'I' => o.icase = true,
            'E' | 'e' => o.quit_at_eof = true,
            'N' => o.line_numbers = true,
            _ => {}
        }
    }
}

pub fn less(args: &[String], ctx: &mut Ctx) -> i32 {
    pager_main(args, ctx, false)
}

pub fn more(args: &[String], ctx: &mut Ctx) -> i32 {
    pager_main(args, ctx, true)
}

fn pager_main(args: &[String], ctx: &mut Ctx, more_style: bool) -> i32 {
    let prog = if more_style { "more" } else { "less" };
    let mut o = PagerOpts { raw: more_style, quit_if_one_screen: more_style, no_alt: more_style, icase: false, quit_at_eof: more_style, more_style, line_numbers: false };
    if !more_style {
        if let Some(env) = ctx.var("LESS") {
            parse_pager_flags(&mut o, env);
        }
    }
    let mut files = Vec::new();
    for a in &args[1..] {
        match a.as_str() {
            "--help" => return help(ctx.stdout, "Usage: less [-FRXiNE] [FILE]...\nPage through text. Keys: space/f/PgDn, b/PgUp, j/k/arrows, g/G, /pattern, ?pattern, n/N, :n/:p, q.\n"),
            "--version" | "-V" => return version(ctx.stdout, prog),
            s if s.starts_with('-') && s.len() > 1 => parse_pager_flags(&mut o, s),
            _ => files.push(a.clone()),
        }
    }
    let mut docs: Vec<(String, Vec<u8>)> = Vec::new();
    if files.is_empty() {
        let mut v = Vec::new();
        let _ = ctx.stdin.read_to_end(&mut v);
        docs.push((String::new(), v));
    } else {
        for f in &files {
            match read_input(ctx.stdin, ctx.cwd, f) {
                Ok(v) => docs.push((f.clone(), v)),
                Err(e) => {
                    file_err(ctx.stderr, prog, f, &e);
                    return 1;
                }
            }
        }
    }
    if !ctx.stdout_tty {
        for (_, d) in &docs {
            if let Err(e) = ctx.stdout.write_all(d) {
                return write_failed(ctx.stderr, prog, &e);
            }
        }
        return 0;
    }
    let Some(con) = Console::open() else {
        for (_, d) in &docs {
            let _ = ctx.stdout.write_all(d);
        }
        return 0;
    };
    con.vt();
    con.raw_input();
    let mut idx = 0;
    let mut st = 0;
    while idx < docs.len() {
        match page(ctx, &con, &docs[idx].0, &docs[idx].1, &o) {
            Nav::Quit => break,
            Nav::Next => idx = (idx + 1).min(docs.len()),
            Nav::Prev => idx = idx.saturating_sub(1),
            Nav::Error => {
                st = 1;
                break;
            }
        }
    }
    let _ = ctx.stdout.flush();
    st
}

enum Nav {
    Quit,
    Next,
    Prev,
    Error,
}

/// Length of the escape sequence `s` starts with, and whether it may go to
/// the terminal: colours (SGR) and links (OSC 8) as with `less -R`. A file
/// can't set the title or the clipboard, or move the cursor.
fn sequence(s: &str) -> Option<(usize, bool)> {
    let b = s.as_bytes();
    match b.get(1)? {
        b'[' => {
            let n = 2 + b[2..].iter().position(|c| !(0x20..0x40).contains(c))?;
            Some((n + 1, b[n] == b'm')).filter(|_| (0x40..0x7f).contains(&b[n]))
        }
        b']' => {
            let n = 2 + b[2..].iter().position(|&c| c < 0x20)?;
            let end = match b[n] {
                7 => n + 1,
                0x1b if b.get(n + 1) == Some(&b'\\') => n + 2,
                _ => return None,
            };
            Some((end, s.starts_with("\x1b]8;")))
        }
        _ => None,
    }
}

const LINK_END: &str = "\x1b]8;;\x07";

/// Split into display rows of `width` columns; returns (line number, text).
/// Escape sequences are only left in with `raw`, and only harmless ones.
fn layout(text: &str, width: usize, raw: bool) -> Vec<(usize, String)> {
    let mut rows = Vec::new();
    for (ln, line) in text.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.bytes().all(|b| (0x20..0x7f).contains(&b)) {
            let mut rest = line;
            while rest.len() > width {
                rows.push((ln, rest[..width].to_string()));
                rest = &rest[width..];
            }
            rows.push((ln, rest.to_string()));
            continue;
        }
        let mut cur = String::new();
        let mut col = 0;
        // Colours and the link in force, for the next row of the line.
        let (mut sgr, mut link) = (String::new(), "");
        let mut tmp = String::new();
        let mut i = 0;
        while let Some(c) = line[i..].chars().next() {
            if c == '\x1b' && raw {
                if let Some((n, pass)) = sequence(&line[i..]) {
                    let seq = &line[i..i + n];
                    i += n;
                    if pass {
                        cur.push_str(seq);
                        if seq.starts_with("\x1b]") {
                            // 8;PARAMS;URL: no URL ends the link.
                            let url = seq[4..].split_once(';').map_or("", |x| x.1);
                            link = if url.starts_with(['\x07', '\x1b']) { "" } else { seq };
                        } else if matches!(seq, "\x1b[m" | "\x1b[0m") {
                            sgr.clear();
                        } else {
                            sgr.push_str(seq);
                            if sgr.len() > 200 {
                                sgr.drain(..sgr.find('m').map_or(0, |i| i + 1));
                            }
                        }
                    } else if !seq.ends_with('K') {
                        // (GNU grep ends its colours with "erase to the end
                        // of the line".)
                        let shown = format!("ESC{}", seq[1..].replace(char::is_control, "?"));
                        col += shown.len();
                        cur.push_str(&shown);
                    }
                    continue;
                }
            }
            i += c.len_utf8();
            tmp.clear();
            let w = match c {
                '\x1b' => {
                    tmp.push_str("ESC");
                    3
                }
                '\t' => {
                    let n = 8 - col % 8;
                    tmp.extend(std::iter::repeat_n(' ', n));
                    n
                }
                '\0'..='\x1f' | '\x7f' => {
                    tmp.push('^');
                    tmp.push((c as u8 ^ 64) as char);
                    2
                }
                '\u{80}'..='\u{9f}' => {
                    tmp.push_str(&format!("<U+{:04X}>", c as u32));
                    8
                }
                c => {
                    tmp.push(c);
                    qcore::width::char_width(c)
                }
            };
            if col + w > width {
                if !link.is_empty() {
                    cur.push_str(LINK_END);
                }
                rows.push((ln, std::mem::replace(&mut cur, format!("{sgr}{link}"))));
                col = 0;
            }
            cur.push_str(&tmp);
            col += w;
        }
        if !link.is_empty() {
            cur.push_str(LINK_END);
        }
        rows.push((ln, cur));
    }
    if text.ends_with('\n') {
        rows.pop();
    }
    rows
}

/// A row's text without sequences, and where in it each of them was.
fn split_sequences(row: &str) -> (String, Vec<(usize, &str)>) {
    let (mut text, mut seqs) = (String::new(), Vec::new());
    let mut i = 0;
    while let Some(k) = row[i..].find('\x1b') {
        text.push_str(&row[i..i + k]);
        i += k;
        let n = sequence(&row[i..]).map_or(1, |x| x.0);
        seqs.push((text.len(), &row[i..i + n]));
        i += n;
    }
    text.push_str(&row[i..]);
    (text, seqs)
}

fn read_prompt(ctx: &mut Ctx, con: &Console, rows: usize, prefix: char) -> Option<String> {
    let mut s = String::new();
    loop {
        let _ = write!(ctx.stdout, "\x1b[{rows};1H\x1b[K{prefix}{s}");
        let _ = ctx.stdout.flush();
        let (vk, c, _) = con.key(u32::MAX)?;
        match vk {
            0x0D => return Some(s),
            0x1B => return None,
            0x08 => {
                if s.pop().is_none() {
                    return None;
                }
            }
            _ if c != '\0' && !c.is_control() => s.push(c),
            _ => {}
        }
    }
}

fn page(ctx: &mut Ctx, con: &Console, name: &str, data: &[u8], o: &PagerOpts) -> Nav {
    let text = String::from_utf8_lossy(data).into_owned();
    let (mut w, mut h) = con.size();
    let gutter = if o.line_numbers { 8 } else { 0 };
    let mut rows = layout(&text, w.saturating_sub(gutter).max(10), o.raw);
    if o.quit_if_one_screen && rows.len() < h {
        // Whole lines, which the terminal wraps itself.
        for (_, l) in layout(&text, usize::MAX, o.raw) {
            let _ = writeln!(ctx.stdout, "{l}");
        }
        let _ = ctx.stdout.flush();
        return Nav::Next;
    }
    if !o.no_alt {
        let _ = write!(ctx.stdout, "\x1b[?1049h");
    }
    let mut top = 0usize;
    let mut search: Option<(qregex::Regex, bool)> = None;
    let mut msg = String::new();
    let result;
    loop {
        let body = h - 1;
        let maxtop = rows.len().saturating_sub(body);
        top = top.min(maxtop);
        let mut screen = String::from("\x1b[H");
        for r in 0..body {
            if let Some((ln, s)) = rows.get(top + r) {
                if o.line_numbers {
                    screen.push_str(&format!("\x1b[2m{:>7}\x1b[0m ", ln + 1));
                }
                let line = match &search {
                    Some((re, _)) => highlight(s, re),
                    None => s.clone(),
                };
                screen.push_str(&line);
                if o.raw {
                    screen.push_str("\x1b[0m");
                }
            } else if !o.more_style {
                screen.push('~');
            }
            screen.push_str("\x1b[K\r\n");
        }
        let at_end = top >= maxtop;
        let status = if !msg.is_empty() {
            std::mem::take(&mut msg)
        } else if o.more_style {
            format!("--More--({}%)", ((top + body).min(rows.len()) * 100) / rows.len().max(1))
        } else if at_end {
            "(END)".to_string()
        } else if top == 0 && !name.is_empty() {
            name.to_string()
        } else {
            ":".to_string()
        };
        screen.push_str(&format!("\x1b[7m{status}\x1b[0m\x1b[K"));
        let _ = ctx.stdout.write_all(screen.as_bytes());
        let _ = ctx.stdout.flush();
        if at_end && o.quit_at_eof {
            let _ = write!(ctx.stdout, "\r\x1b[K");
            result = Nav::Next;
            break;
        }
        let Some((vk, c, ctrl)) = con.key(u32::MAX) else {
            result = Nav::Error;
            break;
        };
        let ctrl_down = ctrl & 0x0C != 0;
        match (vk, c) {
            (0xFFFF, _) => {
                (w, h) = con.size();
                rows = layout(&text, w.saturating_sub(gutter).max(10), o.raw);
            }
            (_, 'q') | (_, 'Q') | (0x1B, _) => {
                result = Nav::Quit;
                break;
            }
            (_, 'c') if ctrl_down => {
                result = Nav::Quit;
                break;
            }
            (0x22, _) | (_, ' ') | (_, 'f') => top += body,
            (0x21, _) | (_, 'b') => top = top.saturating_sub(body),
            (_, 'd') => top += body / 2,
            (_, 'u') => top = top.saturating_sub(body / 2),
            (0x28, _) | (0x0D, _) | (_, 'j') | (_, 'e') => top += 1,
            (0x26, _) | (_, 'k') | (_, 'y') => top = top.saturating_sub(1),
            (0x24, _) | (_, 'g') | (_, '<') => top = 0,
            (0x23, _) | (_, 'G') | (_, '>') => top = maxtop,
            (_, '/') | (_, '?') => {
                let fwd = c == '/';
                if let Some(p) = read_prompt(ctx, con, h, c) {
                    let flags = qregex::Flags { icase: o.icase, ..Default::default() };
                    match qregex::Regex::with_flags(&p, qregex::Syntax::Extended, flags) {
                        Ok(re) => {
                            search = Some((re, fwd));
                            match find_row(&rows, &search, top, fwd, true) {
                                Some(r) => top = r,
                                None => msg = "Pattern not found".into(),
                            }
                        }
                        Err(e) => msg = format!("{e}"),
                    }
                }
            }
            (_, 'n') | (_, 'N') => {
                if let Some((_, fwd)) = &search {
                    let dir = if c == 'n' { *fwd } else { !*fwd };
                    match find_row(&rows, &search, top, dir, false) {
                        Some(r) => top = r,
                        None => msg = "Pattern not found".into(),
                    }
                }
            }
            (_, ':') => {
                if let Some(cmd) = read_prompt(ctx, con, h, ':') {
                    match cmd.trim() {
                        "n" => {
                            result = Nav::Next;
                            break;
                        }
                        "p" => {
                            result = Nav::Prev;
                            break;
                        }
                        "q" => {
                            result = Nav::Quit;
                            break;
                        }
                        _ => {}
                    }
                }
            }
            (_, 'h') => msg = "space/b page, j/k line, g/G top/end, /? search, n/N again, :n/:p file, q quit".into(),
            _ => {}
        }
    }
    if !o.no_alt {
        let _ = write!(ctx.stdout, "\x1b[?1049l");
    } else {
        let _ = write!(ctx.stdout, "\r\x1b[K");
    }
    let _ = ctx.stdout.flush();
    result
}

fn find_row(rows: &[(usize, String)], search: &Option<(qregex::Regex, bool)>, top: usize, fwd: bool, include_top: bool) -> Option<usize> {
    let (re, _) = search.as_ref()?;
    let hit = |i: &usize| {
        let row = &rows[*i].1;
        if row.contains('\x1b') { re.is_match(split_sequences(row).0.as_bytes()) } else { re.is_match(row.as_bytes()) }
    };
    if fwd {
        let start = if include_top { top } else { top + 1 };
        (start..rows.len()).find(hit)
    } else {
        (0..top).rev().find(hit)
    }
}

fn highlight(row: &str, re: &qregex::Regex) -> String {
    let (text, seqs) = split_sequences(row);
    let mut out = String::new();
    let mut seqs = seqs.into_iter().peekable();
    // Text up to `to`, with the sequences in it. A colour inside a match
    // may switch its highlighting off: switch it on again.
    let mut copy = |out: &mut String, from: usize, to: usize, on: bool| {
        let mut pos = from;
        while let Some((at, seq)) = seqs.next_if(|x| x.0 < to || (!on && x.0 == to)) {
            out.push_str(&text[pos..at]);
            out.push_str(seq);
            if on {
                out.push_str("\x1b[7m");
            }
            pos = at;
        }
        out.push_str(&text[pos..to]);
    };
    let mut pos = 0;
    while let Some((a, e)) = re.find_at(text.as_bytes(), pos).filter(|m| m.1 > m.0) {
        copy(&mut out, pos, a, false);
        out.push_str("\x1b[7m");
        copy(&mut out, a, e, true);
        out.push_str("\x1b[27m");
        pos = e;
    }
    copy(&mut out, pos, text.len(), false);
    out
}

// ------------------------------------------------------------ watch

pub fn watch(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut interval = 2.0f64;
    let (mut no_title, mut diff, mut errexit, mut chgexit) = (false, false, false, false);
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-n" | "--interval" => {
                i += 1;
                interval = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(2.0);
            }
            "-t" | "--no-title" => no_title = true,
            "-d" | "--differences" => diff = true,
            "-e" | "--errexit" => errexit = true,
            "-g" | "--chgexit" => chgexit = true,
            "-x" | "--exec" | "-c" | "--color" => {}
            "--help" => return help(ctx.stdout, "Usage: watch [-n SECS] [-t] [-d] [-e] [-g] COMMAND\nRun COMMAND repeatedly, showing its output full-screen. Ctrl-C ends.\n"),
            "--version" => return version(ctx.stdout, "watch"),
            s if s.starts_with("-n") && s.len() > 2 => interval = s[2..].parse().unwrap_or(2.0),
            _ => break,
        }
        i += 1;
    }
    let cmd = args[i.min(args.len())..].join(" ");
    if cmd.is_empty() {
        err(ctx.stderr, "watch", "no command given");
        return 1;
    }
    let interval = interval.max(0.1);
    let con = if ctx.stdout_tty { Console::open() } else { None };
    if let Some(c) = &con {
        c.vt();
    }
    let _ = write!(ctx.stdout, "\x1b[?1049h\x1b[?25l");
    let host = win::computer_name(1);
    let mut prev: Option<String> = None;
    let mut status = 0;
    loop {
        let _ = ctx.stdout.flush();
        let (output, st) = match ctx.host.popen_read(&format!("{cmd} 2>&1")) {
            Ok(mut r) => {
                let mut s = String::new();
                let _ = r.read_to_string(&mut s);
                (s, r.wait())
            }
            Err(e) => (format!("watch: {e}\n"), 1),
        };
        if qcore::interrupted() {
            status = 130;
            break;
        }
        let (w, h) = con.as_ref().map(|c| c.size()).unwrap_or((80, 24));
        let mut screen = String::from("\x1b[H\x1b[2J");
        let mut used = 0;
        if !no_title {
            let left = format!("Every {interval:.1}s: {cmd}");
            let right = format!("{host}: {}", local(ctx, now_secs(), "%a %b %e %H:%M:%S %Y"));
            let pad = w.saturating_sub(left.chars().count() + right.chars().count()).max(1);
            screen.push_str(&format!("{left}{}{right}\r\n\r\n", " ".repeat(pad)));
            used = 2;
        }
        let old: Vec<&str> = prev.as_deref().map(|p| p.lines().collect()).unwrap_or_default();
        for (k, line) in output.lines().take(h.saturating_sub(used)).enumerate() {
            let line: String = line.chars().take(w).collect();
            if diff && old.get(k).is_some_and(|o| *o != line) || diff && prev.is_some() && k >= old.len() {
                screen.push_str(&format!("\x1b[7m{line}\x1b[0m\r\n"));
            } else {
                screen.push_str(&format!("{line}\r\n"));
            }
        }
        let _ = ctx.stdout.write_all(screen.as_bytes());
        let _ = ctx.stdout.flush();
        if errexit && st != 0 {
            status = st;
            break;
        }
        if chgexit && prev.as_ref().is_some_and(|p| *p != output) {
            break;
        }
        prev = Some(output);
        let end = std::time::Instant::now() + std::time::Duration::from_secs_f64(interval);
        while std::time::Instant::now() < end {
            if qcore::interrupted() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if qcore::interrupted() {
            status = 130;
            break;
        }
    }
    let _ = write!(ctx.stdout, "\x1b[?25h\x1b[?1049l");
    let _ = ctx.stdout.flush();
    status
}

// ------------------------------------------------------------ processes

struct ProcMatch {
    exact: bool,
    icase: bool,
    full: bool,
    invert: bool,
}

fn match_procs(pattern: &str, m: &ProcMatch, ctx: &mut Ctx, prog: &str) -> Result<Vec<win::ProcInfo>, i32> {
    let own = std::process::id();
    let pat = if m.exact { format!("^({pattern})$") } else { pattern.to_string() };
    let re = qregex::Regex::with_flags(&pat, qregex::Syntax::Extended, qregex::Flags { icase: m.icase, ..Default::default() }).map_err(|e| {
        err(ctx.stderr, prog, e);
        2
    })?;
    Ok(win::processes()
        .into_iter()
        .filter(|p| p.pid != own && p.pid != 0)
        .filter(|p| {
            let stem = p.exe.strip_suffix(".exe").or_else(|| p.exe.strip_suffix(".EXE")).unwrap_or(&p.exe);
            let hit = re.is_match(stem.as_bytes()) || (m.full || !m.exact) && re.is_match(p.exe.as_bytes());
            hit != m.invert
        })
        .collect())
}

fn proc_args(args: &[String], ctx: &mut Ctx, prog: &str, kill: bool) -> Result<(ProcMatch, Vec<String>, bool, String, bool), i32> {
    let mut m = ProcMatch { exact: false, icase: false, full: false, invert: false };
    let (mut list, mut count, mut delim) = (false, false, "\n".to_string());
    let mut rest = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-x" | "--exact" => m.exact = true,
            "-i" | "--ignore-case" => m.icase = true,
            "-f" | "--full" => m.full = true,
            "-v" | "--inverse" => m.invert = true,
            "-l" | "--list-name" | "-a" => list = true,
            "-c" | "--count" => count = true,
            "-d" | "--delimiter" => {
                i += 1;
                delim = args.get(i).cloned().unwrap_or_default();
            }
            "--help" => {
                let _ = help(ctx.stdout, &format!("Usage: {prog} [-xifvlc] PATTERN\nFind{} processes by name (extended regex).\n", if kill { " and terminate" } else { "" }));
                return Err(0);
            }
            "--version" | "-V" => {
                let _ = version(ctx.stdout, prog);
                return Err(0);
            }
            s if kill && s.starts_with('-') && s.len() > 1 => {} // -SIGNAL: Windows terminates
            s if s.starts_with('-') && s.len() > 1 => {
                usage_err(ctx.stderr, prog, format!("invalid option -- '{}'", &s[1..]));
                return Err(2);
            }
            _ => rest.push(a.to_string()),
        }
        i += 1;
    }
    Ok((m, rest, list, delim, count))
}

pub fn pgrep(args: &[String], ctx: &mut Ctx) -> i32 {
    let (m, pats, list, delim, count) = match proc_args(args, ctx, "pgrep", false) {
        Ok(x) => x,
        Err(c) => return c,
    };
    let Some(p) = pats.first() else {
        err(ctx.stderr, "pgrep", "no matching criteria specified");
        return 2;
    };
    let found = match match_procs(p, &m, ctx, "pgrep") {
        Ok(v) => v,
        Err(c) => return c,
    };
    let mut o = String::new();
    if count {
        o = format!("{}\n", found.len());
    } else {
        let items: Vec<String> = found.iter().map(|p| if list { format!("{} {}", p.pid, p.exe) } else { p.pid.to_string() }).collect();
        if !items.is_empty() {
            o = items.join(&delim);
            o.push('\n');
        }
    }
    out(ctx, "pgrep", &o);
    if found.is_empty() { 1 } else { 0 }
}

pub fn pkill(args: &[String], ctx: &mut Ctx) -> i32 {
    let (m, pats, list, _, count) = match proc_args(args, ctx, "pkill", true) {
        Ok(x) => x,
        Err(c) => return c,
    };
    let Some(p) = pats.first() else {
        err(ctx.stderr, "pkill", "no matching criteria specified");
        return 2;
    };
    let found = match match_procs(p, &m, ctx, "pkill") {
        Ok(v) => v,
        Err(c) => return c,
    };
    let mut killed = 0;
    for pr in &found {
        match win::kill_process(pr.pid, 1, false) {
            Ok(()) => {
                killed += 1;
                if list {
                    let _ = writeln!(ctx.stdout, "{} killed (pid {})", pr.exe, pr.pid);
                }
            }
            Err(e) => err(ctx.stderr, "pkill", format!("killing pid {} failed: {e}", pr.pid)),
        }
    }
    if count {
        let _ = writeln!(ctx.stdout, "{killed}");
    }
    if killed == 0 { 1 } else { 0 }
}

pub fn killall(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut quiet = false;
    let mut names = Vec::new();
    for a in &args[1..] {
        match a.as_str() {
            "-q" | "--quiet" => quiet = true,
            "--help" => return help(ctx.stdout, "Usage: killall [-q] NAME...\nTerminate processes by exact name (with or without .exe).\n"),
            s if s.starts_with('-') => {}
            _ => names.push(a.to_ascii_lowercase()),
        }
    }
    if names.is_empty() {
        err(ctx.stderr, "killall", "no process name given");
        return 1;
    }
    let own = std::process::id();
    let mut st = 0;
    for n in &names {
        let want = n.strip_suffix(".exe").unwrap_or(n).to_string();
        let hits: Vec<_> = win::processes().into_iter().filter(|p| p.pid != own && p.exe.to_ascii_lowercase().strip_suffix(".exe").unwrap_or(&p.exe.to_ascii_lowercase()) == want).collect();
        if hits.is_empty() {
            if !quiet {
                let _ = writeln!(ctx.stderr, "{n}: no process found");
            }
            st = 1;
        }
        for p in hits {
            if let Err(e) = win::kill_process(p.pid, 1, false) {
                err(ctx.stderr, "killall", format!("{}({}): {e}", p.exe, p.pid));
                st = 1;
            }
        }
    }
    st
}

pub fn pidof(args: &[String], ctx: &mut Ctx) -> i32 {
    let names: Vec<String> = args[1..].iter().filter(|a| !a.starts_with('-')).map(|a| a.to_ascii_lowercase()).collect();
    let procs = win::processes();
    let mut pids = Vec::new();
    for n in &names {
        let base = n.rsplit(['/', '\\']).next().unwrap_or(n);
        let want = base.strip_suffix(".exe").unwrap_or(base);
        for p in &procs {
            let e = p.exe.to_ascii_lowercase();
            if e.strip_suffix(".exe").unwrap_or(&e) == want {
                pids.push(p.pid.to_string());
            }
        }
    }
    if pids.is_empty() {
        return 1;
    }
    out(ctx, "pidof", &format!("{}\n", pids.join(" ")))
}

// ------------------------------------------------------------ free / uptime

pub fn free(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut unit = 1024u64;
    let mut human = false;
    let mut total_line = false;
    for a in &args[1..] {
        match a.as_str() {
            "-b" | "--bytes" => unit = 1,
            "-k" | "--kibi" => unit = 1024,
            "-m" | "--mebi" => unit = 1 << 20,
            "-g" | "--gibi" => unit = 1 << 30,
            "-h" | "--human" => human = true,
            "-t" | "--total" => total_line = true,
            "-w" | "--wide" => {}
            "--help" => return help(ctx.stdout, "Usage: free [-b|-k|-m|-g|-h] [-t]\nShow memory and page file usage.\n"),
            _ => {}
        }
    }
    let Some(m) = memory() else {
        err(ctx.stderr, "free", "cannot read memory status");
        return 1;
    };
    let mut p = PerfInfo { cb: std::mem::size_of::<PerfInfo>() as u32, ..Default::default() };
    let cache = if unsafe { K32GetPerformanceInfo(&mut p, p.cb) } != 0 { (p.system_cache * p.page_size) as u64 } else { 0 };
    let total = m.total_phys;
    let avail = m.avail_phys;
    let used = total - avail;
    let free_ = avail.saturating_sub(cache);
    let swap_total = m.total_page.saturating_sub(m.total_phys);
    let swap_used = (m.total_page - m.avail_page).saturating_sub(used).min(swap_total);
    let f = |v: u64| if human { free_human(v) } else { (v / unit).to_string() };
    let row = |label: &str, vals: &[u64]| {
        let mut r = format!("{label:<9}{:>11}", f(vals[0]));
        for v in &vals[1..] {
            r.push_str(&format!(" {:>11}", f(*v)));
        }
        r.push('\n');
        r
    };
    let mut s = String::from("               total        used        free      shared  buff/cache   available\n");
    s.push_str(&row("Mem:", &[total, used, free_, 0, cache, avail]));
    s.push_str(&row("Swap:", &[swap_total, swap_used, swap_total - swap_used]));
    if total_line {
        s.push_str(&row("Total:", &[total + swap_total, used + swap_used, free_ + swap_total - swap_used]));
    }
    out(ctx, "free", &s)
}

/// procps `free -h` sizes: 3 significant digits, Ki/Mi/Gi/Ti suffixes.
fn free_human(v: u64) -> String {
    if v < 1024 {
        return format!("{v}B");
    }
    let mut x = v as f64;
    for u in ["Ki", "Mi", "Gi", "Ti", "Pi"] {
        x /= 1024.0;
        if x < 1024.0 || u == "Pi" {
            return if x < 10.0 { format!("{x:.1}{u}") } else { format!("{}{u}", x as u64) };
        }
    }
    unreachable!()
}

pub fn uptime(args: &[String], ctx: &mut Ctx) -> i32 {
    let ms = unsafe { GetTickCount64() };
    let secs = ms / 1000;
    let (d, h, m) = (secs / 86400, secs % 86400 / 3600, secs % 3600 / 60);
    let pretty = || {
        let mut parts = Vec::new();
        if d > 0 {
            parts.push(format!("{d} day{}", if d == 1 { "" } else { "s" }));
        }
        if h > 0 {
            parts.push(format!("{h} hour{}", if h == 1 { "" } else { "s" }));
        }
        parts.push(format!("{m} minute{}", if m == 1 { "" } else { "s" }));
        format!("up {}", parts.join(", "))
    };
    match args.get(1).map(|s| s.as_str()) {
        Some("-p") | Some("--pretty") => out(ctx, "uptime", &format!("{}\n", pretty())),
        Some("-s") | Some("--since") => {
            let t = now_secs() - (ms / 1000) as i64;
            let s = local(ctx, t, "%Y-%m-%d %H:%M:%S");
            out(ctx, "uptime", &format!("{s}\n"))
        }
        Some("--help") => help(ctx.stdout, "Usage: uptime [-p|-s]\nHow long the system has been running. (Windows has no load average.)\n"),
        _ => {
            let now = local(ctx, now_secs(), "%H:%M:%S");
            let days = if d > 0 { format!("{d} day{}, ", if d == 1 { "" } else { "s" }) } else { String::new() };
            let up = if h > 0 { format!("{days}{h:2}:{m:02}") } else { format!("{days}{m} min") };
            out(ctx, "uptime", &format!(" {now} up {up},  1 user\n"))
        }
    }
}

// ------------------------------------------------------------ file

fn describe_bytes(b: &[u8]) -> (String, &'static str) {
    let starts = |p: &[u8]| b.starts_with(p);
    if b.is_empty() {
        return ("empty".into(), "inode/x-empty");
    }
    if starts(b"MZ") && b.len() >= 0x40 {
        let off = u32::from_le_bytes([b[0x3c], b[0x3d], b[0x3e], b[0x3f]]) as usize;
        if off + 24 <= b.len() && &b[off..off + 4] == b"PE\0\0" {
            let machine = u16::from_le_bytes([b[off + 4], b[off + 5]]);
            let chars = u16::from_le_bytes([b[off + 22], b[off + 23]]);
            let opt = off + 24;
            let magic = if opt + 2 <= b.len() { u16::from_le_bytes([b[opt], b[opt + 1]]) } else { 0 };
            let sub_off = opt + 68;
            let subsystem = if sub_off + 2 <= b.len() { u16::from_le_bytes([b[sub_off], b[sub_off + 1]]) } else { 0 };
            let kind = if magic == 0x20b { "PE32+" } else { "PE32" };
            let rd16 = |o: usize| if o + 2 <= b.len() { u16::from_le_bytes([b[o], b[o + 1]]) } else { 0 };
            let (vmaj, vmin) = (rd16(opt + 48), rd16(opt + 50));
            let sections = rd16(off + 6);
            let ui = if chars & 0x2000 != 0 {
                "(DLL)"
            } else {
                match subsystem {
                    1 => "(native)",
                    2 => "(GUI)",
                    3 => "(console)",
                    10 => "(EFI application)",
                    _ => "(unknown subsystem)",
                }
            };
            let arch = match machine {
                0x8664 => "x86-64",
                0x14c => "Intel i386",
                0xaa64 => "Aarch64",
                0x1c4 => "ARMv7 Thumb",
                _ => "unknown processor",
            };
            return (format!("{kind} executable for MS Windows {vmaj}.{vmin:02} {ui}, {arch}, {sections} sections"), "application/vnd.microsoft.portable-executable");
        }
        return ("MS-DOS executable".into(), "application/x-dosexec");
    }
    let table: &[(&[u8], &str, &str)] = &[
        (b"\x7fELF", "ELF executable", "application/x-executable"),
        (b"%PDF-", "PDF document", "application/pdf"),
        (b"\x89PNG\r\n\x1a\n", "PNG image data", "image/png"),
        (b"\xff\xd8\xff", "JPEG image data", "image/jpeg"),
        (b"GIF87a", "GIF image data, version 87a", "image/gif"),
        (b"GIF89a", "GIF image data, version 89a", "image/gif"),
        (b"BM", "PC bitmap", "image/bmp"),
        (b"PK\x03\x04", "Zip archive data", "application/zip"),
        (b"PK\x05\x06", "Zip archive data (empty)", "application/zip"),
        (b"\x1f\x8b", "gzip compressed data", "application/gzip"),
        (b"BZh", "bzip2 compressed data", "application/x-bzip2"),
        (b"\xfd7zXZ\x00", "XZ compressed data", "application/x-xz"),
        (b"\x28\xb5\x2f\xfd", "Zstandard compressed data", "application/zstd"),
        (b"7z\xbc\xaf\x27\x1c", "7-zip archive data", "application/x-7z-compressed"),
        (b"Rar!\x1a\x07", "RAR archive data", "application/x-rar"),
        (b"\x00asm", "WebAssembly (wasm) binary module", "application/wasm"),
        (b"OggS", "Ogg data", "audio/ogg"),
        (b"fLaC", "FLAC audio bitstream data", "audio/flac"),
        (b"ID3", "Audio file with ID3 version 2 tag", "audio/mpeg"),
        (b"SQLite format 3\0", "SQLite 3.x database", "application/vnd.sqlite3"),
        (b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1", "Composite Document File V2 Document", "application/x-ole-storage"),
        (b"!<arch>\n", "current ar archive", "application/x-archive"),
        (b"MSCF", "Microsoft Cabinet archive data", "application/vnd.ms-cab-compressed"),
    ];
    for (magic, d, mime) in table {
        if starts(magic) {
            return (d.to_string(), mime);
        }
    }
    if b.len() > 12 && &b[0..4] == b"RIFF" {
        let t = &b[8..12];
        return (
            match t {
                b"WAVE" => "RIFF (little-endian) data, WAVE audio",
                b"AVI " => "RIFF (little-endian) data, AVI",
                b"WEBP" => "RIFF (little-endian) data, Web/P image",
                _ => "RIFF (little-endian) data",
            }
            .into(),
            "application/octet-stream",
        );
    }
    if b.len() > 12 && &b[4..8] == b"ftyp" {
        return ("ISO Media".into(), "video/mp4");
    }
    if b.len() > 262 && &b[257..262] == b"ustar" {
        return ("POSIX tar archive".into(), "application/x-tar");
    }
    // Text?
    let (bom, body, enc) = if b.starts_with(b"\xef\xbb\xbf") {
        (true, &b[3..], "UTF-8 Unicode (with BOM)")
    } else if b.starts_with(b"\xff\xfe") {
        return ("Unicode text, UTF-16, little-endian text".into(), "text/plain");
    } else if b.starts_with(b"\xfe\xff") {
        return ("Unicode text, UTF-16, big-endian text".into(), "text/plain");
    } else {
        (false, b, "")
    };
    let sample = &body[..body.len().min(65536)];
    if sample.contains(&0) {
        return ("data".into(), "application/octet-stream");
    }
    let utf8 = std::str::from_utf8(sample).is_ok() || std::str::from_utf8(&sample[..sample.len().saturating_sub(3)]).is_ok();
    let ascii = sample.iter().all(|&c| c < 0x80);
    let mut desc = if bom {
        enc.to_string()
    } else if ascii {
        "ASCII".into()
    } else if utf8 {
        "Unicode text, UTF-8".into()
    } else {
        "ISO-8859".into()
    };
    let crlf = sample.windows(2).any(|w| w == b"\r\n");
    if sample.starts_with(b"#!") {
        let first = sample.split(|&c| c == b'\n').next().unwrap_or(b"");
        let interp = String::from_utf8_lossy(first);
        let lang = if interp.contains("python") {
            "Python script"
        } else if interp.contains("perl") {
            "Perl script"
        } else if interp.contains("bash") {
            "Bourne-Again shell script"
        } else if interp.contains("sh") {
            "POSIX shell script"
        } else {
            "script"
        };
        desc = format!("{lang}, {desc} text executable");
    } else if !desc.contains("text") {
        desc.push_str(" text");
    }
    if crlf {
        desc.push_str(", with CRLF line terminators");
    }
    (desc, "text/plain")
}

pub fn file(args: &[String], ctx: &mut Ctx) -> i32 {
    let (mut brief, mut mime) = (false, false);
    let mut names = Vec::new();
    for a in &args[1..] {
        match a.as_str() {
            "-b" | "--brief" => brief = true,
            "-i" | "--mime" | "--mime-type" => mime = true,
            "-L" | "--dereference" | "-z" => {}
            "--help" => return help(ctx.stdout, "Usage: file [-b] [-i] FILE...\nDetermine file type.\n"),
            "--version" | "-v" => return version(ctx.stdout, "file"),
            _ => names.push(a.clone()),
        }
    }
    if names.is_empty() {
        usage_err(ctx.stderr, "file", "missing file operand");
        return 1;
    }
    let mut o = BufWriter::with_capacity(ctx.out_buffer(8192), &mut *ctx.stdout);
    let mut st = 0;
    for n in &names {
        let p = resolve(ctx.cwd, n);
        let (d, m) = if n == "-" {
            let mut v = Vec::new();
            let _ = ctx.stdin.read_to_end(&mut v);
            describe_bytes(&v)
        } else if p.is_dir() {
            ("directory".to_string(), "inode/directory")
        } else {
            match std::fs::File::open(&p) {
                Ok(mut f) => {
                    let mut v = vec![0u8; 65536];
                    let k = f.read(&mut v).unwrap_or(0);
                    v.truncate(k);
                    describe_bytes(&v)
                }
                Err(e) => {
                    st = 1;
                    (format!("cannot open `{n}' ({e})"), "")
                }
            }
        };
        let text = if !mime {
            d
        } else if m.starts_with("text/") {
            let cs = if d.starts_with("ASCII") || d.contains(", ASCII") { "us-ascii" } else if d.contains("UTF-8") { "utf-8" } else if d.contains("UTF-16") { "utf-16le" } else { "iso-8859-1" };
            format!("{m}; charset={cs}")
        } else if m.starts_with("inode/") {
            format!("{m}; charset=binary")
        } else {
            format!("{m}; charset=binary")
        };
        let _ = if brief { writeln!(o, "{text}") } else { writeln!(o, "{n}: {text}") };
    }
    let _ = o.flush();
    st
}

// ------------------------------------------------------------ tree

struct TreeOpts {
    all: bool,
    dirs_only: bool,
    max_depth: usize,
    ignore: Vec<String>,
    dirs_first: bool,
    full: bool,
    ascii: bool,
    noreport: bool,
    links: bool,
}

pub fn tree(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut o = TreeOpts { all: false, dirs_only: false, max_depth: usize::MAX, ignore: vec![], dirs_first: false, full: false, ascii: false, noreport: false, links: false };
    let mut roots = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-a" => o.all = true,
            "-d" => o.dirs_only = true,
            "-L" => {
                i += 1;
                o.max_depth = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);
            }
            "-I" => {
                i += 1;
                if let Some(p) = args.get(i) {
                    o.ignore.extend(p.split('|').map(|s| s.to_string()));
                }
            }
            "--dirsfirst" => o.dirs_first = true,
            "-f" => o.full = true,
            "-A" | "--charset=ascii" => o.ascii = true,
            "--noreport" => o.noreport = true,
            "--hyperlink" => o.links = true,
            "--help" => return help(ctx.stdout, "Usage: tree [-a] [-d] [-L LEVEL] [-I PATTERN] [--dirsfirst] [-f] [--noreport] [--hyperlink] [DIR]...\n"),
            "--version" => return version(ctx.stdout, "tree"),
            s => roots.push(s.to_string()),
        }
        i += 1;
    }
    if roots.is_empty() {
        roots.push(".".into());
    }
    let mut w = BufWriter::with_capacity(ctx.out_buffer(8192), &mut *ctx.stdout);
    let (mut nd, mut nf) = (0usize, 0usize);
    for r in &roots {
        let _ = writeln!(w, "{}", tree_name(&resolve(ctx.cwd, r), r, &o));
        walk_tree(&resolve(ctx.cwd, r), r, "", 1, &o, &mut w, &mut nd, &mut nf);
    }
    if !o.noreport {
        let _ = writeln!(w, "\n{nd} director{}{}", if nd == 1 { "y" } else { "ies" }, if o.dirs_only { String::new() } else { format!(", {nf} file{}", if nf == 1 { "" } else { "s" }) });
    }
    let _ = w.flush();
    0
}

/// A name in the tree, which can be a link and has no control characters
/// for the terminal.
fn tree_name<'a>(path: &Path, name: &'a str, o: &TreeOpts) -> std::borrow::Cow<'a, str> {
    if o.links {
        qcore::term::link(&qcore::term::file_url(&path.to_string_lossy()), &name.replace(char::is_control, "?")).into()
    } else if name.contains(char::is_control) {
        name.replace(char::is_control, "?").into()
    } else {
        name.into()
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_tree(dir: &Path, disp: &str, prefix: &str, depth: usize, o: &TreeOpts, w: &mut dyn Write, nd: &mut usize, nf: &mut usize) {
    if depth > o.max_depth {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut ents: Vec<(String, bool)> = rd
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.file_type().map(|t| t.is_dir()).unwrap_or(false)))
        .filter(|(n, d)| (o.all || !n.starts_with('.')) && (!o.dirs_only || *d) && !o.ignore.iter().any(|p| qcore::fnmatch(p, n, qcore::FnmatchFlags::default())))
        .collect();
    ents.sort_by(|a, b| if o.dirs_first { b.1.cmp(&a.1).then(a.0.to_lowercase().cmp(&b.0.to_lowercase())) } else { a.0.to_lowercase().cmp(&b.0.to_lowercase()) });
    let (tee, last, bar) = if o.ascii { ("|-- ", "`-- ", "|   ") } else { ("├── ", "└── ", "│   ") };
    for (k, (name, is_dir)) in ents.iter().enumerate() {
        let is_last = k + 1 == ents.len();
        let shown = if o.full { format!("{}/{name}", disp.trim_end_matches('/')) } else { name.clone() };
        let shown = tree_name(&dir.join(name), &shown, o);
        let _ = writeln!(w, "{prefix}{}{shown}", if is_last { last } else { tee });
        if *is_dir {
            *nd += 1;
            let np = format!("{prefix}{}", if is_last { "    " } else { bar });
            walk_tree(&dir.join(name), &format!("{}/{name}", disp.trim_end_matches('/')), &np, depth + 1, o, w, nd, nf);
        } else {
            *nf += 1;
        }
    }
}

// ------------------------------------------------------------ dos2unix / unix2dos

pub fn dos2unix(args: &[String], ctx: &mut Ctx) -> i32 {
    line_endings(args, ctx, "dos2unix", false)
}

pub fn unix2dos(args: &[String], ctx: &mut Ctx) -> i32 {
    line_endings(args, ctx, "unix2dos", true)
}

fn convert_eol(d: &[u8], to_dos: bool) -> Vec<u8> {
    let mut o = Vec::with_capacity(d.len() + d.len() / 32);
    let mut i = 0;
    while i < d.len() {
        let c = d[i];
        if to_dos {
            if c == b'\n' && (i == 0 || d[i - 1] != b'\r') {
                o.push(b'\r');
            }
            o.push(c);
        } else if !(c == b'\r' && d.get(i + 1) == Some(&b'\n')) {
            o.push(c);
        }
        i += 1;
    }
    o
}

fn line_endings(args: &[String], ctx: &mut Ctx, prog: &str, to_dos: bool) -> i32 {
    let (mut quiet, mut keep_date, mut force) = (false, false, false);
    let mut files = Vec::new();
    let mut newfile: Option<(String, String)> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-q" | "--quiet" => quiet = true,
            "-k" | "--keepdate" => keep_date = true,
            "-f" | "--force" => force = true,
            "-n" | "--newfile" => {
                if i + 2 < args.len() {
                    newfile = Some((args[i + 1].clone(), args[i + 2].clone()));
                }
                i += 2;
            }
            "--help" => return help(ctx.stdout, &format!("Usage: {prog} [-q] [-k] [-f] [-n IN OUT] [FILE]...\nConvert line endings{}.\n", if to_dos { " to CRLF" } else { " to LF" })),
            s if s.starts_with('-') && s.len() > 1 => {}
            s => files.push(s.to_string()),
        }
        i += 1;
    }
    let target = if to_dos { "DOS" } else { "Unix" };
    if let Some((inp, outp)) = newfile {
        let d = match std::fs::read(resolve(ctx.cwd, &inp)) {
            Ok(d) => d,
            Err(e) => {
                file_err(ctx.stderr, prog, &inp, &e);
                return 2;
            }
        };
        if let Err(e) = std::fs::write(resolve(ctx.cwd, &outp), convert_eol(&d, to_dos)) {
            file_err(ctx.stderr, prog, &outp, &e);
            return 2;
        }
        if !quiet {
            let _ = writeln!(ctx.stderr, "{prog}: converting file {inp} to file {outp} in {target} format...");
        }
        return 0;
    }
    if files.is_empty() {
        let mut d = Vec::new();
        let _ = ctx.stdin.read_to_end(&mut d);
        return match ctx.stdout.write_all(&convert_eol(&d, to_dos)) {
            Ok(()) => 0,
            Err(e) => write_failed(ctx.stderr, prog, &e),
        };
    }
    let mut st = 0;
    for f in &files {
        let p = resolve(ctx.cwd, f);
        let d = match std::fs::read(&p) {
            Ok(d) => d,
            Err(e) => {
                file_err(ctx.stderr, prog, f, &e);
                st = 2;
                continue;
            }
        };
        if !force && d[..d.len().min(65536)].contains(&0) {
            if !quiet {
                let _ = writeln!(ctx.stderr, "{prog}: Skipping binary file {f}");
            }
            continue;
        }
        let mtime = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
        if let Err(e) = std::fs::write(&p, convert_eol(&d, to_dos)) {
            file_err(ctx.stderr, prog, f, &e);
            st = 2;
            continue;
        }
        if keep_date {
            if let (Some(t), Ok(fh)) = (mtime, std::fs::OpenOptions::new().write(true).open(&p)) {
                let _ = fh.set_modified(t);
            }
        }
        if !quiet {
            let _ = writeln!(ctx.stderr, "{prog}: converting file {f} to {target} format...");
        }
    }
    st
}

// ------------------------------------------------------------ cksum

/// The generator polynomial of the POSIX CRC, without its x^32.
const CRC_POLY: u32 = 0x04C1_1DB7;

/// x^n modulo the polynomial.
const fn x_to_the(n: u32) -> u32 {
    let mut c = 1u32;
    let mut i = 0;
    while i < n {
        c = if c & 0x8000_0000 != 0 { (c << 1) ^ CRC_POLY } else { c << 1 };
        i += 1;
    }
    c
}

const CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            c = if c & 0x8000_0000 != 0 { (c << 1) ^ CRC_POLY } else { c << 1 };
            bit += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

fn crc_bytes(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = (crc << 8) ^ CRC_TABLE[usize::from((crc >> 24) as u8 ^ b)];
    }
    crc
}

/// Continue the CRC, 64 bytes at a time with carry-less multiplication, as
/// GNU cksum does.
fn crc_update(crc: u32, data: &[u8]) -> u32 {
    #[cfg(target_arch = "x86_64")]
    if data.len() >= 128 && is_x86_feature_detected!("pclmulqdq") && is_x86_feature_detected!("ssse3") {
        let (whole, rest) = data.split_at(data.len() & !63);
        // SAFETY: the processor has the instructions.
        return crc_bytes(unsafe { crc_fold(crc, whole) }, rest);
    }
    crc_bytes(crc, data)
}

/// `data` is a multiple of 64 bytes, at least 64. The 512 bits held are
/// moved on by multiplying their halves with x^n modulo the polynomial.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "pclmulqdq,ssse3")]
fn crc_fold(crc: u32, data: &[u8]) -> u32 {
    use std::arch::x86_64::*;
    let swap = _mm_set_epi8(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
    let load = |b: &[u8]| {
        let b: &[u8; 16] = b.try_into().unwrap();
        // SAFETY: 16 bytes, read without alignment.
        _mm_shuffle_epi8(unsafe { _mm_loadu_si128(b.as_ptr().cast()) }, swap)
    };
    let by = |bits: u32| _mm_set_epi64x(i64::from(x_to_the(bits + 64)), i64::from(x_to_the(bits)));
    let fold = |x: __m128i, k: __m128i, next: __m128i| {
        _mm_xor_si128(_mm_xor_si128(_mm_clmulepi64_si128::<0x11>(x, k), _mm_clmulepi64_si128::<0x00>(x, k)), next)
    };
    let (far, near) = (by(512), by(128));
    let mut blocks = data.chunks_exact(64);
    let first = blocks.next().unwrap_or(&[0; 64]);
    let mut x = [load(&first[..16]), load(&first[16..32]), load(&first[32..48]), load(&first[48..])];
    x[0] = _mm_xor_si128(x[0], _mm_set_epi32(crc as i32, 0, 0, 0));
    for b in blocks {
        x = [fold(x[0], far, load(&b[..16])), fold(x[1], far, load(&b[16..32])), fold(x[2], far, load(&b[32..48])), fold(x[3], far, load(&b[48..]))];
    }
    let one = fold(fold(fold(x[0], near, x[1]), near, x[2]), near, x[3]);
    let mut last = [0u8; 16];
    // SAFETY: 16 bytes, written without alignment.
    unsafe { _mm_storeu_si128(last.as_mut_ptr().cast(), _mm_shuffle_epi8(one, swap)) };
    crc_bytes(0, &last)
}

/// The CRC goes over the length too, as few bytes as it needs.
fn crc_end(crc: u32, len: u64) -> u32 {
    let bytes = 8 - len.leading_zeros() as usize / 8;
    !crc_bytes(crc, &len.to_le_bytes()[..bytes])
}

pub fn cksum(args: &[String], ctx: &mut Ctx) -> i32 {
    let mut algo = "crc".to_string();
    let mut files = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let a = &args[i];
        if a == "-a" || a == "--algorithm" {
            i += 1;
            algo = args.get(i).cloned().unwrap_or_default();
        } else if let Some(v) = a.strip_prefix("--algorithm=") {
            algo = v.to_string();
        } else if a == "--help" {
            return help(ctx.stdout, "Usage: cksum [-a ALGORITHM] [FILE]...\nPOSIX CRC and size (or md5, sha1, sha224, sha256, sha384, sha512).\n");
        } else if a == "--version" {
            return version(ctx.stdout, "cksum");
        } else {
            files.push(a.clone());
        }
        i += 1;
    }
    let delegate: Option<Applet> = match algo.as_str() {
        "md5" => Some(crate::hash::md5sum),
        "sha1" => Some(crate::hash::sha1sum),
        "sha224" => Some(crate::hash::sha224sum),
        "sha256" => Some(crate::hash::sha256sum),
        "sha384" => Some(crate::hash::sha384sum),
        "sha512" => Some(crate::hash::sha512sum),
        "crc" => None,
        other => {
            err(ctx.stderr, "cksum", format!("invalid argument '{other}' for '--algorithm'"));
            return 1;
        }
    };
    if let Some(f) = delegate {
        let mut a = vec![format!("{algo}sum"), "--tag".to_string()];
        a.extend(files);
        return f(&a, ctx);
    }
    if files.is_empty() {
        files.push("-".into());
    }
    let mut st = 0;
    let mut buf = vec![0u8; 256 << 10];
    for f in &files {
        let sum = open_input(ctx.stdin, ctx.cwd, f).and_then(|mut r| {
            let (mut crc, mut len) = (0, 0);
            loop {
                match r.read(&mut buf) {
                    _ if qcore::interrupted() => return Ok(None),
                    Ok(0) => return Ok(Some((crc_end(crc, len), len))),
                    Ok(n) => {
                        crc = crc_update(crc, &buf[..n]);
                        len += n as u64;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
        });
        match sum {
            Ok(None) => return 130,
            Ok(Some((crc, len))) => {
                let line = if f == "-" { format!("{crc} {len}\n") } else { format!("{crc} {len} {f}\n") };
                let _ = ctx.stdout.write_all(line.as_bytes());
            }
            Err(e) => {
                file_err(ctx.stderr, "cksum", f, &e);
                st = 1;
            }
        }
    }
    st
}

// ------------------------------------------------------------ iconv

/// Windows code page for an encoding name (UTF-16/32 handled separately).
fn codepage(name: &str) -> Option<u32> {
    let n = name.to_ascii_uppercase().replace('_', "-");
    let n = n.as_str();
    Some(match n {
        "UTF-8" | "UTF8" => 65001,
        "ASCII" | "US-ASCII" | "ANSI_X3.4-1968" => 20127,
        "LATIN1" | "ISO-8859-1" | "ISO8859-1" | "L1" => 28591,
        "LATIN2" | "ISO-8859-2" => 28592,
        "ISO-8859-3" => 28593,
        "ISO-8859-4" => 28594,
        "ISO-8859-5" | "CYRILLIC" => 28595,
        "ISO-8859-6" | "ARABIC" => 28596,
        "ISO-8859-7" | "GREEK" => 28597,
        "ISO-8859-8" | "HEBREW" => 28598,
        "ISO-8859-9" | "LATIN5" => 28599,
        "ISO-8859-13" => 28603,
        "ISO-8859-15" | "LATIN-9" | "LATIN9" => 28605,
        "KOI8-R" => 20866,
        "KOI8-U" => 21866,
        "SHIFT-JIS" | "SHIFT_JIS" | "SJIS" | "MS932" | "CP932" => 932,
        "EUC-JP" => 51932,
        "GBK" | "CP936" | "GB2312" | "MS936" => 936,
        "GB18030" => 54936,
        "BIG5" | "BIG-5" | "CP950" => 950,
        "EUC-KR" | "CP949" | "UHC" => 949,
        "MACINTOSH" | "MAC" | "MACROMAN" => 10000,
        _ => {
            for pfx in ["WINDOWS-", "CP", "IBM", "MS-"] {
                if let Some(num) = n.strip_prefix(pfx) {
                    if let Ok(v) = num.parse() {
                        return Some(v);
                    }
                }
            }
            return None;
        }
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Enc {
    Cp(u32),
    Utf16(bool, bool), // (big endian, BOM)
    Utf32(bool, bool),
}

fn parse_enc(name: &str) -> Option<Enc> {
    let base = name.split("//").next().unwrap_or(name).to_ascii_uppercase();
    Some(match base.as_str() {
        "UTF-16" | "UTF16" => Enc::Utf16(false, true),
        "UTF-16LE" | "UCS-2LE" | "UCS-2" => Enc::Utf16(false, false),
        "UTF-16BE" | "UCS-2BE" => Enc::Utf16(true, false),
        "UTF-32" | "UCS-4" => Enc::Utf32(false, true),
        "UTF-32LE" | "UCS-4LE" => Enc::Utf32(false, false),
        "UTF-32BE" | "UCS-4BE" => Enc::Utf32(true, false),
        _ => Enc::Cp(codepage(&base)?),
    })
}

fn decode(d: &[u8], e: Enc) -> Result<Vec<u16>, usize> {
    match e {
        Enc::Utf16(be, _) => {
            let (body, be) = if d.starts_with(b"\xff\xfe") {
                (&d[2..], false)
            } else if d.starts_with(b"\xfe\xff") {
                (&d[2..], true)
            } else {
                (d, be)
            };
            if body.len() % 2 != 0 {
                return Err(body.len() - 1);
            }
            Ok(body.chunks(2).map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }).collect())
        }
        Enc::Utf32(be, _) => {
            let (body, be) = if d.starts_with(b"\xff\xfe\x00\x00") {
                (&d[4..], false)
            } else if d.starts_with(b"\x00\x00\xfe\xff") {
                (&d[4..], true)
            } else {
                (d, be)
            };
            let mut s = String::new();
            for (k, c) in body.chunks(4).enumerate() {
                if c.len() < 4 {
                    return Err(k * 4);
                }
                let v = if be { u32::from_be_bytes([c[0], c[1], c[2], c[3]]) } else { u32::from_le_bytes([c[0], c[1], c[2], c[3]]) };
                s.push(char::from_u32(v).ok_or(k * 4)?);
            }
            Ok(s.encode_utf16().collect())
        }
        Enc::Cp(65001) => match std::str::from_utf8(d) {
            Ok(s) => Ok(s.trim_start_matches('\u{feff}').encode_utf16().collect()),
            Err(e) => Err(e.valid_up_to()),
        },
        Enc::Cp(cp) => {
            if d.is_empty() {
                return Ok(Vec::new());
            }
            // MB_ERR_INVALID_CHARS
            let n = unsafe { MultiByteToWideChar(cp, 8, d.as_ptr(), d.len() as i32, std::ptr::null_mut(), 0) };
            if n <= 0 {
                return Err(0);
            }
            let mut w = vec![0u16; n as usize];
            unsafe { MultiByteToWideChar(cp, 8, d.as_ptr(), d.len() as i32, w.as_mut_ptr(), n) };
            Ok(w)
        }
    }
}

fn encode(w: &[u16], e: Enc, lossy: bool) -> Result<Vec<u8>, usize> {
    match e {
        Enc::Utf16(be, bom) => {
            let mut o = Vec::with_capacity(w.len() * 2 + 2);
            if bom {
                o.extend_from_slice(if be { b"\xfe\xff" } else { b"\xff\xfe" });
            }
            for &c in w {
                o.extend_from_slice(&if be { c.to_be_bytes() } else { c.to_le_bytes() });
            }
            Ok(o)
        }
        Enc::Utf32(be, bom) => {
            let mut o = Vec::new();
            if bom {
                o.extend_from_slice(if be { b"\x00\x00\xfe\xff" } else { b"\xff\xfe\x00\x00" });
            }
            for c in char::decode_utf16(w.iter().copied()) {
                let v = c.map(|c| c as u32).unwrap_or(0xFFFD);
                o.extend_from_slice(&if be { v.to_be_bytes() } else { v.to_le_bytes() });
            }
            Ok(o)
        }
        Enc::Cp(65001) => Ok(String::from_utf16_lossy(w).into_bytes()),
        Enc::Cp(cp) => {
            if w.is_empty() {
                return Ok(Vec::new());
            }
            let mut used = 0i32;
            // WC_NO_BEST_FIT_CHARS unless transliterating.
            let flags = if lossy { 0 } else { 0x400 };
            let n = unsafe { WideCharToMultiByte(cp, flags, w.as_ptr(), w.len() as i32, std::ptr::null_mut(), 0, std::ptr::null(), std::ptr::null_mut()) };
            if n <= 0 {
                return Err(0);
            }
            let mut o = vec![0u8; n as usize];
            let used_ptr = if lossy || cp == 65000 || cp == 65001 { std::ptr::null_mut() } else { &mut used as *mut i32 };
            unsafe { WideCharToMultiByte(cp, flags, w.as_ptr(), w.len() as i32, o.as_mut_ptr(), n, std::ptr::null(), used_ptr) };
            if used != 0 && !lossy {
                return Err(0);
            }
            Ok(o)
        }
    }
}

pub fn iconv(args: &[String], ctx: &mut Ctx) -> i32 {
    let (mut from, mut to) = ("UTF-8".to_string(), "UTF-8".to_string());
    let mut omit = false;
    let mut files = Vec::new();
    let mut outfile: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-f" | "--from-code" => {
                i += 1;
                from = args.get(i).cloned().unwrap_or_default();
            }
            "-t" | "--to-code" => {
                i += 1;
                to = args.get(i).cloned().unwrap_or_default();
            }
            "-o" | "--output" => {
                i += 1;
                outfile = args.get(i).cloned();
            }
            "-c" => omit = true,
            "-s" | "--silent" => {}
            "-l" | "--list" => {
                return out(ctx, "iconv", "UTF-8 UTF-16 UTF-16LE UTF-16BE UTF-32 UTF-32LE UTF-32BE ASCII ISO-8859-1..15 WINDOWS-1250..1258 CP437 CP850 CP866 KOI8-R KOI8-U SHIFT_JIS EUC-JP GBK GB18030 BIG5 EUC-KR MACINTOSH (and any Windows code page as CPnnn)\n");
            }
            "--help" => return help(ctx.stdout, "Usage: iconv -f FROM -t TO[//TRANSLIT|//IGNORE] [-c] [-o OUT] [FILE]...\n"),
            "--version" => return version(ctx.stdout, "iconv"),
            s if s.starts_with("--from-code=") => from = s[12..].to_string(),
            s if s.starts_with("--to-code=") => to = s[10..].to_string(),
            s if s.starts_with("-f") && s.len() > 2 => from = s[2..].to_string(),
            s if s.starts_with("-t") && s.len() > 2 => to = s[2..].to_string(),
            s => files.push(s.to_string()),
        }
        i += 1;
    }
    let translit = to.to_ascii_uppercase().contains("//TRANSLIT");
    let ignore = omit || to.to_ascii_uppercase().contains("//IGNORE");
    let (Some(fe), Some(te)) = (parse_enc(&from), parse_enc(&to)) else {
        err(ctx.stderr, "iconv", format!("conversion from '{from}' to '{to}' is not supported"));
        return 1;
    };
    if files.is_empty() {
        files.push("-".into());
    }
    let mut result = Vec::new();
    for f in &files {
        let d = match read_input(ctx.stdin, ctx.cwd, f) {
            Ok(d) => d,
            Err(e) => {
                file_err(ctx.stderr, "iconv", f, &e);
                return 1;
            }
        };
        let w = match decode(&d, fe) {
            Ok(w) => w,
            Err(pos) if ignore => {
                // Decode the valid prefix only.
                decode(&d[..pos], fe).unwrap_or_default()
            }
            Err(pos) => {
                err(ctx.stderr, "iconv", format!("illegal input sequence at position {pos}"));
                return 1;
            }
        };
        match encode(&w, te, translit || ignore) {
            Ok(b) => result.extend_from_slice(&b),
            Err(_) => {
                err(ctx.stderr, "iconv", "cannot convert: a character has no representation in the target encoding");
                return 1;
            }
        }
    }
    match outfile {
        Some(o) => match std::fs::write(resolve(ctx.cwd, &o), &result) {
            Ok(()) => 0,
            Err(e) => {
                file_err(ctx.stderr, "iconv", &o, &e);
                1
            }
        },
        None => match ctx.stdout.write_all(&result) {
            Ok(()) => 0,
            Err(e) => write_failed(ctx.stderr, "iconv", &e),
        },
    }
}

// ------------------------------------------------------------ cal

/// Gregorian from 14 September 1752 (the British reform, as util-linux
/// cal); Julian before.
fn gregorian(y: i64, m: u32, d: u32) -> bool {
    (y, m, d) >= (1752, 9, 14)
}

fn days_in(y: i64, m: u32) -> u32 {
    match m {
        2 => {
            let leap = if y < 1752 { y % 4 == 0 } else { (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 };
            if leap { 29 } else { 28 }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Day numbers shown for a month (September 1752 lost the 3rd to 13th).
fn month_days(y: i64, m: u32) -> Vec<u32> {
    (1..=days_in(y, m)).filter(|&d| !(y == 1752 && m == 9 && (3..=13).contains(&d))).collect()
}

/// 0 = Sunday
fn weekday(y: i64, m: u32, d: u32) -> u32 {
    let a = (14 - m as i64) / 12;
    let yy = y + 4800 - a;
    let mm = m as i64 + 12 * a - 3;
    let base = d as i64 + (153 * mm + 2) / 5 + 365 * yy + yy / 4;
    let jdn = if gregorian(y, m, d) { base - yy / 100 + yy / 400 - 32045 } else { base - 32083 };
    ((jdn + 1).rem_euclid(7)) as u32
}

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// Centre `s` in `w` columns, the extra space on the left (util-linux).
fn centre(s: &str, w: usize) -> String {
    let n = s.chars().count();
    let total = w.saturating_sub(n);
    let left = total.div_ceil(2);
    format!("{}{s}{}", " ".repeat(left), " ".repeat(total - left))
}

/// One month as 8 lines of exactly 20 visible columns: title, weekday
/// header, and always 6 week rows.
fn month_lines(y: i64, m: u32, monday: bool, today: Option<u32>, with_year: bool) -> Vec<String> {
    let name = MONTHS[(m - 1) as usize];
    let title = if with_year { format!("{name} {y:04}") } else { name.to_string() };
    let mut v = vec![centre(&title, 20)];
    v.push(if monday { "Mo Tu We Th Fr Sa Su".into() } else { "Su Mo Tu We Th Fr Sa".into() });
    let first = ((weekday(y, m, 1) + if monday { 6 } else { 0 }) % 7) as usize;
    let mut cells: Vec<String> = vec!["  ".to_string(); first];
    for d in month_days(y, m) {
        cells.push(if Some(d) == today { format!("\x1b[7m{d:>2}\x1b[0m") } else { format!("{d:>2}") });
    }
    cells.resize(42, "  ".to_string());
    for w in cells.chunks(7) {
        v.push(w.join(" "));
    }
    v
}

fn join_blocks(blocks: &[Vec<String>], sep: &str, s: &mut String) {
    for l in 0..8 {
        let line: Vec<&str> = blocks.iter().map(|b| b[l].as_str()).collect();
        s.push_str(&line.join(sep));
        s.push('\n');
    }
}

pub fn cal(args: &[String], ctx: &mut Ctx) -> i32 {
    let today_s = local(ctx, now_secs(), "%Y %m %d");
    let t: Vec<i64> = today_s.split(' ').filter_map(|x| x.parse().ok()).collect();
    let (ty, tm, td) = (t.first().copied().unwrap_or(1970), t.get(1).copied().unwrap_or(1) as u32, t.get(2).copied().unwrap_or(1) as u32);
    let (mut monday, mut three, mut year_view) = (false, false, false);
    let mut nums = Vec::new();
    for a in &args[1..] {
        match a.as_str() {
            "-m" | "--monday" => monday = true,
            "-s" | "--sunday" => monday = false,
            "-3" | "--three" => three = true,
            "-y" | "--year" => year_view = true,
            "--help" => return help(ctx.stdout, "Usage: cal [-m] [-3] [-y] [[MONTH] YEAR]\n"),
            s => match s.parse::<i64>() {
                Ok(n) => nums.push(n),
                Err(_) => {
                    err(ctx.stderr, "cal", format!("invalid argument: {s}"));
                    return 1;
                }
            },
        }
    }
    let hl = ctx.stdout_tty;
    let (y, m) = match nums.as_slice() {
        [] => (ty, tm),
        [yy] => {
            year_view = true;
            (*yy, 1)
        }
        [mm, yy, ..] => (*yy, (*mm).clamp(1, 12) as u32),
    };
    let today = |yy: i64, mm: u32| if hl && yy == ty && mm == tm { Some(td) } else { None };
    let mut s = String::new();
    if year_view {
        s.push_str(&centre(&format!("{y:04}"), 66));
        s.push_str("\n\n");
        for row in 0..4 {
            let blocks: Vec<Vec<String>> = (0..3).map(|c| month_lines(y, row * 3 + c + 1, monday, today(y, row * 3 + c + 1), false)).collect();
            join_blocks(&blocks, "   ", &mut s);
        }
    } else if three {
        let prev = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
        let next = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
        let blocks: Vec<Vec<String>> = [prev, (y, m), next].iter().map(|&(yy, mm)| month_lines(yy, mm, monday, today(yy, mm), true)).collect();
        join_blocks(&blocks, "  ", &mut s);
    } else {
        join_blocks(&[month_lines(y, m, monday, today(y, m), true)], "", &mut s);
    }
    out(ctx, "cal", &s)
}

// ------------------------------------------------------------ whereis

pub fn whereis(args: &[String], ctx: &mut Ctx) -> i32 {
    let path = ctx.var("PATH").unwrap_or_default().to_string();
    let exts = ctx.var("PATHEXT").unwrap_or(".COM;.EXE;.BAT;.CMD").to_string();
    let dirs: Vec<String> = path.split(';').filter(|d| !d.is_empty()).map(|s| s.to_string()).collect();
    let mut o = String::new();
    for name in args[1..].iter().filter(|a| !a.starts_with('-')) {
        let mut hits: Vec<String> = Vec::new();
        for d in &dirs {
            let base = Path::new(d);
            let mut cands = vec![base.join(name)];
            for e in exts.split(';').filter(|e| !e.is_empty()) {
                cands.push(base.join(format!("{name}{}", e.to_ascii_lowercase())));
            }
            for c in cands {
                if c.is_file() {
                    let s = qcore::display_path(&c);
                    if !hits.iter().any(|h| h.eq_ignore_ascii_case(&s)) {
                        hits.push(s);
                    }
                }
            }
        }
        o.push_str(&format!("{name}:{}\n", hits.iter().map(|h| format!(" {h}")).collect::<String>()));
    }
    out(ctx, "whereis", &o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pager_rows() {
        let show = |t: &str, w: usize, raw: bool| layout(t, w, raw).into_iter().map(|(n, r)| format!("{n}:{}", r.replace('\x1b', "~").replace('\x07', "!"))).collect::<Vec<_>>();
        assert_eq!(show("abcdef\r\n\nxyz\n", 4, false), ["0:abcd", "0:ef", "1:", "2:xyz"]);
        assert_eq!(show("a\tb\x01\x7f\u{9b}", 80, false), ["0:a       b^A^?<U+009B>"]);
        assert_eq!(show("\x1b[1mx", 80, false), ["0:ESC[1mx"]);
        // Wide characters take two columns, combining ones none.
        assert_eq!(show("日本語e\u{301}x", 4, false), ["0:日本", "0:語e\u{301}x"]);
        // A colour and a link go on in the next row.
        let link = "\x1b]8;;http://x\x1b\\";
        assert_eq!(show(&format!("\x1b[1m\x1b[31mab{link}cd\x1b]8;;\x07e\x1b[mf"), 3, true), [
            "0:~[1m~[31mab~]8;;http://x~\\c~]8;;!",
            "0:~[1m~[31m~]8;;http://x~\\d~]8;;!e~[mf",
        ]);
        assert_eq!(show(&format!("{link}a\nb"), 9, true), ["0:~]8;;http://x~\\a~]8;;!", "1:b"]);
        // Titles, the clipboard and the cursor are not a file's business.
        assert_eq!(show("\x1b]0;t\x07\x1b]52;c;eA==\x1b\\\x1b[2Ja\x1b[Kb\x1b(0\x1b", 80, true), ["0:ESC]0;t?ESC]52;c;eA==?\\ESC[2JabESC(0ESC"]);
        let re = qregex::Regex::with_flags("bc|e", qregex::Syntax::Extended, Default::default()).unwrap();
        let row = format!("a\x1b[31mb\x1b[0mc{link}de");
        assert_eq!(highlight(&row, &re).replace('\x1b', "~"), "a~[31m~[7mb~[0m~[7mc~[27m~]8;;http://x~\\d~[7me~[27m");
        assert_eq!(find_row(&[(0, "a".into()), (1, row)], &Some((re, true)), 0, true, true), Some(1));
    }

    #[test]
    fn tree_links() {
        let d = std::env::temp_dir().join(format!("qpsh-tree-{}", std::process::id()));
        std::fs::create_dir_all(d.join("a b")).unwrap();
        let r = crate::common::testing::run_in(tree, &["tree", "--hyperlink", "--noreport", "."], b"", &d);
        let url = qcore::term::file_url(&d.to_string_lossy());
        assert_eq!(r.out(), format!("\x1b]8;;{url}\x07.\x1b]8;;\x07\n└── \x1b]8;;{url}/a%20b\x07a b\x1b]8;;\x07\n"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn posix_cksum() {
        // `printf 'hello\n' | cksum` -> 3015617425 6
        let sum = |d: &[u8]| crc_end(crc_update(0, d), d.len() as u64);
        assert_eq!(sum(b"hello\n"), 3015617425);
        assert_eq!(sum(b""), 4294967295);
        // The fast way gives what the table does, at every length.
        let d: Vec<u8> = (0..1000u32).map(|i| (i * i >> 3) as u8).collect();
        for n in 0..d.len() {
            assert_eq!(crc_update(0x1234_5678, &d[..n]), crc_bytes(0x1234_5678, &d[..n]), "{n}");
        }
    }

    #[test]
    fn calendar() {
        assert_eq!(weekday(2026, 12, 16), 3); // Wednesday
        assert_eq!(days_in(2024, 2), 29);
        assert_eq!(days_in(1900, 2), 28);
        let l = month_lines(2026, 12, false, None, true);
        assert_eq!(l[0], "    December 2026   ");
        assert_eq!(l[2], "       1  2  3  4  5");
        assert_eq!(l.len(), 8);
    }

    #[test]
    fn eol_and_types() {
        assert_eq!(convert_eol(b"a\r\nb\n", false), b"a\nb\n");
        assert_eq!(convert_eol(b"a\nb\r\n", true), b"a\r\nb\r\n");
        assert_eq!(describe_bytes(b"#!/bin/sh\necho hi\n").0, "POSIX shell script, ASCII text executable");
        assert_eq!(describe_bytes(b"plain\r\n").0, "ASCII text, with CRLF line terminators");
        assert_eq!(describe_bytes(b"\x1f\x8b\x08").0, "gzip compressed data");
    }
}
