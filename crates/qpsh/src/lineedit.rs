//! Interactive line editor on the Windows console: raw key events from
//! `ReadConsoleInputW`, rendering with VT sequences. Emacs keys, history
//! with prefix search, Ctrl-R incremental search, Tab completion.

use crate::highlight::{self, Class, Colors};
use crate::sys;
use std::cell::{Cell, RefCell};
use std::io;

pub enum ReadResult {
    Line(String),
    Eof,
    Interrupted,
}

/// What completion needs from the shell.
pub trait Completer {
    /// Candidates for the word `word`; `first` is true in command position.
    /// Returns (replacement candidates, whether they are final words).
    fn complete(&mut self, line: &str, word_start: usize, word: &str, first: bool) -> Vec<String>;
    /// True when the last completion asked for no space after a unique
    /// match (`complete -o nospace`).
    fn no_space(&self) -> bool {
        false
    }
    /// Is there a command of this name? None if that can't be said at once.
    /// Asked for each key, so it mustn't look at a disk.
    fn known(&self, _name: &str) -> Option<bool> {
        None
    }
}

use std::time::{Duration, Instant};

const ENABLE_PROCESSED_INPUT: u32 = 0x1;
const ENABLE_LINE_INPUT: u32 = 0x2;
const ENABLE_ECHO_INPUT: u32 = 0x4;
const ENABLE_WINDOW_INPUT: u32 = 0x8;
const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x200;
const ENABLE_PROCESSED_OUTPUT: u32 = 0x1;
const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x4;

const VK_BACK: u16 = 0x08;
const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_ESCAPE: u16 = 0x1B;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_DELETE: u16 = 0x2E;

const RIGHT_ALT: u32 = 0x1;
const LEFT_ALT: u32 = 0x2;
const RIGHT_CTRL: u32 = 0x4;
const LEFT_CTRL: u32 = 0x8;
const SHIFT: u32 = 0x10;

/// Display width of a char in a terminal cell grid.
pub fn char_width(c: char) -> usize {
    qcore::width::char_width(c)
}

/// Width of a prompt, skipping ANSI escapes and \x01..\x02 markers.
pub fn prompt_width(p: &str) -> usize {
    let mut w = 0;
    let mut it = p.chars().peekable();
    let mut hidden = false;
    while let Some(c) = it.next() {
        match c {
            '\x01' => hidden = true,
            '\x02' => hidden = false,
            '\x1b' => {
                // CSI ... final byte, or OSC ... BEL/ST.
                match it.peek() {
                    Some('[') => {
                        it.next();
                        while let Some(&d) = it.peek() {
                            it.next();
                            if ('\x40'..='\x7e').contains(&d) {
                                break;
                            }
                        }
                    }
                    Some(']') => {
                        while let Some(d) = it.next() {
                            if d == '\x07' {
                                break;
                            }
                            if d == '\x1b' {
                                it.next();
                                break;
                            }
                        }
                    }
                    _ => {
                        it.next();
                    }
                }
            }
            '\n' => w = 0,
            _ if hidden => {}
            _ => w += char_width(c),
        }
    }
    w
}

/// Move the cursor between two places, as (row, column).
fn move_to(out: &mut String, from: (usize, usize), to: (usize, usize)) {
    if to.0 < from.0 {
        out.push_str(&format!("\x1b[{}A", from.0 - to.0));
    } else if to.0 > from.0 {
        out.push_str(&format!("\x1b[{}B", to.0 - from.0));
    }
    if to.1 != from.1 || to.1 == 0 {
        out.push('\r');
        if to.1 > 0 {
            out.push_str(&format!("\x1b[{}C", to.1));
        }
    }
}

/// A prompt without its \x01 and \x02 markers.
fn visible(p: &str) -> String {
    p.replace(['\x01', '\x02'], "")
}

pub struct Editor {
    pub history: Vec<String>,
    /// Goes to the terminal with the next prompt, or `flush`.
    pub before: String,
    /// The colours of the text, and what the lines before this one have left
    /// open. None: plain.
    pub colors: Option<(Colors, highlight::State)>,
    kill: String,
    hin: sys::HANDLE,
    hout: sys::HANDLE,
    ahead: RefCell<Ahead>,
    /// The terminal's, asked for once a line and when it changes: each question
    /// to the console goes to another process.
    columns: Cell<usize>,
}

/// Events that were looked at, but are still in the console's queue: after
/// Enter the rest is for the command that runs then.
#[derive(Default)]
struct Ahead {
    events: Vec<sys::INPUT_RECORD>,
    used: usize,
}

unsafe impl Send for Editor {}

struct State {
    buf: Vec<char>,
    pos: usize,
    prompt: String,
    pw: usize,
    /// Rows above the cursor occupied by the last render.
    cur_row: usize,
    /// Its column, if the prompt is `drawn`.
    cur_col: usize,
    /// The prompt is on the screen. It isn't drawn again for every key: its
    /// marks for the terminal belong to the first time.
    drawn: bool,
    /// The text as it is on the screen, when `drawn`, and its colours.
    shown: Vec<char>,
    painted: Vec<Class>,
    classes: Vec<Class>,
}

impl Ahead {
    fn next(&mut self) -> Option<sys::INPUT_RECORD> {
        let r = self.events.get(self.used).copied()?;
        self.used += 1;
        Some(r)
    }
}

enum Event {
    Key(sys::KeyEvent),
    Resized,
    /// A key that went up, a click...
    Nothing,
}

impl Editor {
    pub fn new() -> Option<Editor> {
        let hin = sys::raw_std_handle(sys::STD_INPUT_HANDLE);
        let hout = sys::raw_std_handle(sys::STD_ERROR_HANDLE);
        if !sys::is_console(hin) || !sys::is_console(hout) {
            return None;
        }
        Some(Editor { history: Vec::new(), before: String::new(), colors: None, kill: String::new(), hin, hout, ahead: RefCell::default(), columns: Cell::new(80) })
    }

    fn write(&self, s: &str) {
        let w: Vec<u16> = s.encode_utf16().collect();
        let _ = sys::write_console_w(self.hout, &w);
    }

    /// Send what waits in `before`.
    pub fn flush(&mut self) {
        let s = std::mem::take(&mut self.before);
        if !s.is_empty() {
            self.write(&visible(&s));
        }
    }

    fn width(&self) -> usize {
        self.columns.get()
    }

    fn ask_width(&self) {
        self.columns.set(sys::console_width(self.hout).unwrap_or(80).max(10));
    }

    /// Enable VT output once; children benefit too. False if the console
    /// has none.
    pub fn enable_vt(&self) -> bool {
        let ok = sys::console_mode(self.hout).is_some_and(|m| sys::set_console_mode(self.hout, m | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING));
        let o = sys::raw_std_handle(sys::STD_OUTPUT_HANDLE);
        if sys::is_console(o) {
            if let Some(m) = sys::console_mode(o) {
                sys::set_console_mode(o, m | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
            }
        }
        ok
    }

    /// Bring the screen up to date: the prompt if it isn't there, and the
    /// text from the first character that changed, or has another colour now.
    fn render(&self, st: &mut State, comp: &dyn Completer) {
        let width = self.width();
        match &self.colors {
            Some((_, begin)) => highlight::scan(&mut begin.clone(), &st.buf, Some(st.pos), &mut |w| comp.known(w), &mut st.classes),
            None => {
                st.classes.clear();
                st.classes.resize(st.buf.len(), Class::Text);
            }
        }
        let columns = |t: &[char]| t.iter().map(|&c| char_width(c)).sum::<usize>();
        let mut out = String::with_capacity(st.prompt.len() + st.buf.len() + 32);
        let text = if st.drawn { st.shown.iter().zip(&st.buf).take_while(|(a, b)| a == b).count() } else { 0 };
        let same = st.painted.iter().zip(&st.classes).take(text).take_while(|(a, b)| a == b).count();
        // Only other colours: up to the last of them.
        let recolored = st.drawn && text == st.buf.len() && text == st.shown.len();
        let end = if recolored { st.painted.iter().zip(&st.classes).rposition(|(a, b)| a != b).map_or(same, |i| i + 1) } else { st.buf.len() };
        let start = if st.drawn { st.pw + columns(&st.buf[..same]) } else { 0 };
        let total = st.pw + columns(&st.buf[..end]);
        let before = st.pw + columns(&st.buf[..st.pos]);
        let mut at = (st.cur_row, st.cur_col);
        let erase = !st.drawn || st.shown.len() > text;
        if erase || end > same {
            move_to(&mut out, at, (start / width, start % width));
            if erase {
                out.push_str("\x1b[J");
            }
            if !st.drawn {
                out.push_str(&visible(&st.prompt));
            }
            let mut now = Class::Text;
            for (c, class) in st.buf[same..end].iter().zip(&st.classes[same..end]) {
                if *class != now {
                    let color = |c| self.colors.as_ref().map_or("", |(all, _)| all.of(c));
                    if !color(now).is_empty() {
                        out.push_str("\x1b[m");
                    }
                    if !color(*class).is_empty() {
                        out.push_str("\x1b[");
                        out.push_str(color(*class));
                        out.push('m');
                    }
                    now = *class;
                }
                out.push(*c);
            }
            if now != Class::Text && self.colors.as_ref().is_some_and(|(all, _)| !all.of(now).is_empty()) {
                out.push_str("\x1b[m");
            }
            if total > 0 && total % width == 0 && (!st.drawn || end > same) {
                // Cursor sits in the deferred-wrap state; force the new row.
                out.push_str("\r\n");
            }
            at = (total / width, total % width);
        }
        (st.cur_row, st.cur_col) = (before / width, before % width);
        move_to(&mut out, at, (st.cur_row, st.cur_col));
        st.shown.clone_from(&st.buf);
        std::mem::swap(&mut st.painted, &mut st.classes);
        st.drawn = true;
        if !out.is_empty() {
            self.write(&out);
        }
    }

    /// Move below the edited text (before printing anything else).
    fn finish(&self, st: &mut State) {
        let width = self.width();
        let total = st.pw + st.buf.iter().map(|&c| char_width(c)).sum::<usize>();
        let end_row = total / width;
        let mut out = String::new();
        if end_row > st.cur_row {
            out.push_str(&format!("\x1b[{}B", end_row - st.cur_row));
        }
        out.push_str("\r\n");
        self.write(&out);
        st.cur_row = 0;
        st.drawn = false;
    }

    /// The next event. `draw` brings the screen up to date: when nothing waits
    /// to be read, so that a pasted text is drawn in a few pieces and not once
    /// for each character.
    fn next_event(&self, last: &mut Instant, draw: &mut dyn FnMut()) -> io::Result<Event> {
        let waiting = self.ahead.borrow_mut().next();
        let rec = match waiting {
            Some(r) => r,
            None => {
                self.take_used()?;
                // Typed by hand: at once. Asking what waits takes as long as drawing.
                let typed = last.elapsed() > Duration::from_millis(20);
                if typed {
                    draw();
                    *last = Instant::now();
                }
                let mut recs: [sys::INPUT_RECORD; 128] = unsafe { std::mem::zeroed() };
                let n = sys::peek_console_input(self.hin, &mut recs);
                if n == 0 && !typed {
                    draw();
                    *last = Instant::now();
                }
                if n == 0 {
                    if sys::read_console_input(self.hin, &mut recs[..1])? == 0 {
                        return Ok(Event::Nothing);
                    }
                    recs[0]
                } else {
                    let mut a = self.ahead.borrow_mut();
                    a.events.extend_from_slice(&recs[1..n]);
                    // (The first is used at once.)
                    a.events.insert(0, recs[0]);
                    a.used = 1;
                    recs[0]
                }
            }
        };
        if let Some(k) = rec.key() {
            if k.down || (k.vk == 0x12 && k.ch != 0) {
                // Alt+numpad composition delivers the char on key-up.
                return Ok(Event::Key(k));
            }
        }
        // Window size events: the caller draws all of it again.
        if rec.is_resize() {
            self.ask_width();
            return Ok(Event::Resized);
        }
        Ok(Event::Nothing)
    }

    /// Take the events that were used out of the console's queue.
    fn take_used(&self) -> io::Result<()> {
        let mut a = std::mem::take(&mut *self.ahead.borrow_mut());
        while a.used > 0 {
            let n = sys::read_console_input(self.hin, &mut a.events[..a.used])?;
            a.used -= n.min(a.used);
        }
        Ok(())
    }

    /// Read one line with `prompt`. `prompt_last` is the prompt's last line.
    pub fn read_line(&mut self, prompt: &str, comp: &mut dyn Completer) -> io::Result<ReadResult> {
        let saved_in = sys::console_mode(self.hin).unwrap_or(ENABLE_PROCESSED_INPUT | ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT);
        let raw = (saved_in & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT | ENABLE_VIRTUAL_TERMINAL_INPUT)) | ENABLE_WINDOW_INPUT;
        sys::set_console_mode(self.hin, raw);
        self.enable_vt();
        self.ask_width();
        let r = self.edit(prompt, comp).and_then(|r| self.take_used().map(|_| r));
        sys::set_console_mode(self.hin, saved_in);
        r
    }

    fn edit(&mut self, prompt: &str, comp: &mut dyn Completer) -> io::Result<ReadResult> {
        // Print all but the last line of a multi-line prompt once.
        let (head, last) = match prompt.rfind('\n') {
            Some(i) => (&prompt[..=i], &prompt[i + 1..]),
            None => ("", prompt),
        };
        self.before.push_str(head);
        self.flush();
        let mut st = State { buf: Vec::new(), pos: 0, prompt: last.to_string(), pw: prompt_width(last), cur_row: 0, cur_col: 0, drawn: false, shown: Vec::new(), painted: Vec::new(), classes: Vec::new() };
        self.render(&mut st, comp);
        let (mut dirty, mut drawn_at) = (false, Instant::now());
        let mut hist_idx = self.history.len();
        let mut hist_prefix: Option<String> = None;
        let mut saved_line: Vec<char> = Vec::new();
        let mut last_tab = false;
        let mut pending_surrogate: Option<u16> = None;
        loop {
            let event = self.next_event(&mut drawn_at, &mut || {
                if std::mem::take(&mut dirty) {
                    self.render(&mut st, comp);
                }
            })?;
            let k = match event {
                Event::Key(k) => k,
                Event::Nothing => continue,
                Event::Resized => {
                    if dirty {
                        self.render(&mut st, comp);
                    }
                    // The terminal has wrapped the lines anew.
                    let before = st.pw + st.buf[..st.pos].iter().map(|&c| char_width(c)).sum::<usize>();
                    st.cur_row = before / self.width();
                    st.drawn = false;
                    self.render(&mut st, comp);
                    dirty = false;
                    continue;
                }
            };
            // These print something themselves, or end the line.
            let draws = k.vk == VK_TAB || k.vk == VK_RETURN || k.ch < 0x20 && k.ch != 0;
            if draws && std::mem::take(&mut dirty) {
                self.render(&mut st, comp);
            }
            let ctrl = k.ctrl_state & (LEFT_CTRL | RIGHT_CTRL) != 0;
            let alt = k.ctrl_state & (LEFT_ALT | RIGHT_ALT) != 0;
            // AltGr = Ctrl+Alt producing a character: treat as plain text.
            let altgr = ctrl && alt && k.ch >= 0x20;
            let is_tab = k.vk == VK_TAB && !ctrl && !alt;
            if !is_tab {
                last_tab = false;
            }
            let is_hist = matches!(k.vk, VK_UP | VK_DOWN) && !alt;
            if !is_hist && !(ctrl && (k.ch == 0x10 || k.ch == 0x0e)) {
                hist_prefix = None;
            }
            match (k.vk, ctrl && !altgr, alt && !altgr) {
                (VK_RETURN, _, _) => {
                    // Shift+Enter or Alt+Enter inserts a newline? Keep simple: accept.
                    st.pos = st.buf.len();
                    self.render(&mut st, comp);
                    self.finish(&mut st);
                    return Ok(ReadResult::Line(st.buf.iter().collect()));
                }
                (VK_BACK, false, false) => {
                    if st.pos > 0 {
                        st.pos -= 1;
                        st.buf.remove(st.pos);
                    }
                }
                (VK_BACK, _, true) | (VK_BACK, true, false) => {
                    // Delete word backwards.
                    let start = word_left(&st.buf, st.pos);
                    self.kill = st.buf.drain(start..st.pos).collect();
                    st.pos = start;
                }
                (VK_DELETE, false, _) => {
                    if st.pos < st.buf.len() {
                        st.buf.remove(st.pos);
                    }
                }
                (VK_DELETE, true, _) => {
                    let end = word_right(&st.buf, st.pos);
                    self.kill = st.buf.drain(st.pos..end).collect();
                }
                (VK_LEFT, false, false) => st.pos = st.pos.saturating_sub(1),
                (VK_RIGHT, false, false) => {
                    if st.pos < st.buf.len() {
                        st.pos += 1;
                    }
                }
                (VK_LEFT, _, _) => st.pos = word_left(&st.buf, st.pos),
                (VK_RIGHT, _, _) => st.pos = word_right(&st.buf, st.pos),
                (VK_HOME, _, _) => st.pos = 0,
                (VK_END, _, _) => st.pos = st.buf.len(),
                (VK_UP, _, false) | (VK_DOWN, _, false) => {
                    let up = k.vk == VK_UP;
                    if hist_prefix.is_none() {
                        saved_line = st.buf.clone();
                        hist_prefix = Some(st.buf.iter().collect());
                        hist_idx = self.history.len();
                    }
                    let pre = hist_prefix.clone().unwrap_or_default();
                    let mut i = hist_idx;
                    let found = loop {
                        if up {
                            if i == 0 {
                                break None;
                            }
                            i -= 1;
                        } else {
                            i += 1;
                            if i >= self.history.len() {
                                break Some(self.history.len());
                            }
                        }
                        let h = &self.history[i];
                        if h.starts_with(&pre) && h.chars().collect::<Vec<_>>() != st.buf {
                            break Some(i);
                        }
                    };
                    if let Some(i) = found {
                        hist_idx = i;
                        st.buf = if i == self.history.len() { saved_line.clone() } else { self.history[i].chars().collect() };
                        st.pos = st.buf.len();
                    }
                }
                (VK_ESCAPE, _, _) => {
                    st.buf.clear();
                    st.pos = 0;
                }
                (VK_TAB, false, false) => {
                    let double = last_tab;
                    last_tab = true;
                    self.complete(&mut st, comp, double);
                }
                _ => {
                    let ch = k.ch;
                    if ctrl && !altgr && ch < 0x20 {
                        match ch {
                            0x01 => st.pos = 0,                                     // ^A
                            0x05 => st.pos = st.buf.len(),                          // ^E
                            0x02 => st.pos = st.pos.saturating_sub(1),              // ^B
                            0x06 => st.pos = (st.pos + 1).min(st.buf.len()),        // ^F
                            0x0b => self.kill = st.buf.drain(st.pos..).collect(),   // ^K
                            0x15 => {
                                // ^U
                                self.kill = st.buf.drain(..st.pos).collect();
                                st.pos = 0;
                            }
                            0x17 => {
                                // ^W: delete to previous whitespace
                                let mut s = st.pos;
                                while s > 0 && st.buf[s - 1] == ' ' {
                                    s -= 1;
                                }
                                while s > 0 && st.buf[s - 1] != ' ' {
                                    s -= 1;
                                }
                                self.kill = st.buf.drain(s..st.pos).collect();
                                st.pos = s;
                            }
                            0x19 => {
                                // ^Y
                                let k: Vec<char> = self.kill.chars().collect();
                                let n = k.len();
                                st.buf.splice(st.pos..st.pos, k);
                                st.pos += n;
                            }
                            0x14 => {
                                // ^T transpose
                                if st.pos > 0 && st.buf.len() > 1 {
                                    let p = if st.pos == st.buf.len() { st.pos - 1 } else { st.pos };
                                    st.buf.swap(p - 1, p);
                                    st.pos = (p + 1).min(st.buf.len());
                                }
                            }
                            0x04 => {
                                // ^D
                                if st.buf.is_empty() {
                                    self.finish(&mut st);
                                    return Ok(ReadResult::Eof);
                                }
                                if st.pos < st.buf.len() {
                                    st.buf.remove(st.pos);
                                }
                            }
                            0x03 => {
                                // ^C
                                st.pos = st.buf.len();
                                self.render(&mut st, comp);
                                self.write("^C");
                                self.finish(&mut st);
                                return Ok(ReadResult::Interrupted);
                            }
                            0x0c => {
                                // ^L
                                self.write("\x1b[H\x1b[2J");
                                if !head.is_empty() {
                                    self.write(&visible(head));
                                }
                                st.cur_row = 0;
                                st.drawn = false;
                            }
                            0x12 => {
                                // ^R
                                if let Some((line, run)) = self.isearch(&mut st, comp)? {
                                    st.buf = line.chars().collect();
                                    st.pos = st.buf.len();
                                    if run {
                                        self.render(&mut st, comp);
                                        self.finish(&mut st);
                                        return Ok(ReadResult::Line(line));
                                    }
                                }
                            }
                            0x10 | 0x0e => {
                                // ^P / ^N: like Up / Down without prefix.
                                let up = ch == 0x10;
                                if up && hist_idx > 0 {
                                    if hist_idx == self.history.len() {
                                        saved_line = st.buf.clone();
                                    }
                                    hist_idx -= 1;
                                    st.buf = self.history[hist_idx].chars().collect();
                                } else if !up && hist_idx < self.history.len() {
                                    hist_idx += 1;
                                    st.buf = if hist_idx == self.history.len() { saved_line.clone() } else { self.history[hist_idx].chars().collect() };
                                }
                                st.pos = st.buf.len();
                            }
                            _ => {}
                        }
                    } else if alt && !altgr && ch != 0 {
                        match char::from_u32(ch as u32).map(|c| c.to_ascii_lowercase()) {
                            Some('b') => st.pos = word_left(&st.buf, st.pos),
                            Some('f') => st.pos = word_right(&st.buf, st.pos),
                            Some('d') => {
                                let end = word_right(&st.buf, st.pos);
                                self.kill = st.buf.drain(st.pos..end).collect();
                            }
                            Some('.') => {
                                // Last argument of the previous command.
                                if let Some(last) = self.history.last() {
                                    if let Some(w) = last.split_whitespace().last() {
                                        let v: Vec<char> = w.chars().collect();
                                        let n = v.len();
                                        st.buf.splice(st.pos..st.pos, v);
                                        st.pos += n;
                                    }
                                }
                            }
                            _ => {}
                        }
                    } else if ch >= 0x20 || (altgr && ch != 0) {
                        // Surrogate pairs arrive as two events.
                        let c = if (0xd800..0xdc00).contains(&ch) {
                            pending_surrogate = Some(ch);
                            None
                        } else if (0xdc00..0xe000).contains(&ch) {
                            pending_surrogate.take().and_then(|hi| char::decode_utf16([hi, ch]).next().and_then(|r| r.ok()))
                        } else {
                            char::from_u32(ch as u32)
                        };
                        if let Some(c) = c {
                            let n = k.repeat.max(1) as usize;
                            for _ in 0..n {
                                st.buf.insert(st.pos, c);
                                st.pos += 1;
                            }
                        }
                    }
                }
            }
            let _ = SHIFT;
            dirty = true;
        }
    }

    /// Ctrl-R reverse incremental search. Returns the chosen line, and
    /// whether to run it at once (Enter) or go on editing it.
    fn isearch(&mut self, st: &mut State, comp: &dyn Completer) -> io::Result<Option<(String, bool)>> {
        let mut q = String::new();
        let mut idx = self.history.len();
        let mut found: Option<usize> = None;
        let orig_prompt = std::mem::take(&mut st.prompt);
        let orig_pw = st.pw;
        let orig_buf = st.buf.clone();
        let show = |s: &mut State, q: &str, hit: Option<&str>, failed: bool| {
            s.prompt = format!("({}reverse-i-search)'{}': ", if failed { "failed " } else { "" }, q);
            s.pw = prompt_width(&s.prompt);
            s.drawn = false;
            s.buf = hit.unwrap_or("").chars().collect();
            s.pos = hit.and_then(|h| h.find(q)).map(|b| h_char_index(hit.unwrap(), b)).unwrap_or(0);
        };
        show(st, &q, None, false);
        self.render(st, comp);
        loop {
            let Event::Key(k) = self.next_event(&mut Instant::now(), &mut || {})? else { continue };
            let ctrl = k.ctrl_state & (LEFT_CTRL | RIGHT_CTRL) != 0;
            let mut failed = false;
            if ctrl && k.ch == 0x12 {
                // Next older match.
                let start = found.unwrap_or(idx);
                found = (0..start).rev().find(|&i| self.history[i].contains(&q)).or(found);
                failed = found.map(|f| f >= start).unwrap_or(true);
            } else if ctrl && (k.ch == 0x07 || k.ch == 0x03) || k.vk == VK_ESCAPE {
                st.prompt = orig_prompt;
                st.pw = orig_pw;
                st.drawn = false;
                st.buf = orig_buf;
                st.pos = st.buf.len();
                return Ok(None);
            } else if k.vk == VK_BACK {
                q.pop();
                found = (0..idx).rev().find(|&i| self.history[i].contains(&q));
            } else if k.vk == VK_RETURN || k.vk == VK_LEFT || k.vk == VK_RIGHT || k.vk == VK_HOME || k.vk == VK_END || (ctrl && (k.ch == 0x01 || k.ch == 0x05)) {
                st.prompt = orig_prompt;
                st.pw = orig_pw;
                st.drawn = false;
                let line = found.map(|i| self.history[i].clone());
                return Ok(Some((line.unwrap_or_else(|| orig_buf.iter().collect()), k.vk == VK_RETURN)));
            } else if k.ch >= 0x20 && !ctrl {
                if let Some(c) = char::from_u32(k.ch as u32) {
                    q.push(c);
                }
                let start = found.map(|f| f + 1).unwrap_or(idx).min(idx);
                found = (0..start).rev().find(|&i| self.history[i].contains(&q));
                failed = found.is_none();
            } else {
                continue;
            }
            if let Some(f) = found {
                idx = idx.max(f + 1).min(self.history.len());
            }
            let hit = found.map(|i| self.history[i].clone());
            show(st, &q, hit.as_deref(), failed);
            self.render(st, comp);
        }
    }

    fn complete(&mut self, st: &mut State, comp: &mut dyn Completer, double: bool) {
        let line: String = st.buf.iter().collect();
        let cur_byte: usize = st.buf[..st.pos].iter().map(|c| c.len_utf8()).sum();
        let (ws, first) = word_bounds(&line[..cur_byte]);
        let word = &line[ws..cur_byte];
        let cands = comp.complete(&line, ws, word, first);
        if cands.is_empty() {
            self.write("\x07");
            return;
        }
        // Longest common prefix (case-insensitive on Windows, keep candidate spelling).
        let lcp = common_prefix(&cands);
        let unique = cands.len() == 1;
        let mut insert = if unique { cands[0].clone() } else { lcp.clone() };
        if unique && !insert.ends_with('/') && !insert.ends_with('=') && !comp.no_space() {
            insert.push(' ');
        }
        if insert.chars().count() > unescape(word).chars().count() || unique || !insert.eq(word) && insert.len() >= word.len() {
            let start_ch = line[..ws].chars().count();
            let new: Vec<char> = insert.chars().collect();
            let n = new.len();
            st.buf.splice(start_ch..st.pos, new);
            st.pos = start_ch + n;
            if !unique && !double && insert != word {
                return;
            }
        }
        if !unique && double {
            // List candidates in columns under the line.
            let width = self.width();
            let names: Vec<String> = cands.iter().map(|c| display_name(c)).collect();
            let maxw = names.iter().map(|n| n.chars().map(char_width).sum::<usize>()).max().unwrap_or(1) + 2;
            let cols = (width / maxw).max(1);
            let rows = names.len().div_ceil(cols);
            st.pos = st.buf.len().min(st.pos);
            self.finish(st);
            let mut out = String::new();
            if names.len() > 200 {
                out.push_str(&format!("({} possibilities; showing 200)\r\n", names.len()));
            }
            let shown = names.len().min(200);
            let rows = rows.min(shown.div_ceil(cols));
            for r in 0..rows {
                for c in 0..cols {
                    let i = c * rows + r;
                    if i < shown {
                        let n = &names[i];
                        out.push_str(n);
                        let w: usize = n.chars().map(char_width).sum();
                        if c + 1 < cols {
                            out.push_str(&" ".repeat(maxw - w));
                        }
                    }
                }
                out.push_str("\r\n");
            }
            self.write(&out);
            st.cur_row = 0;
        }
    }
}

fn h_char_index(s: &str, byte: usize) -> usize {
    s[..byte].chars().count()
}

fn display_name(c: &str) -> String {
    let t = c.trim_end_matches('/');
    let base = t.rsplit('/').next().unwrap_or(t);
    let base = unescape(base);
    if c.ends_with('/') { format!("{base}/") } else { base }
}

fn unescape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut esc = false;
    for c in s.chars() {
        if esc {
            o.push(c);
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c != '\'' && c != '"' {
            o.push(c);
        }
    }
    o
}

fn common_prefix(c: &[String]) -> String {
    let first: Vec<char> = c[0].chars().collect();
    let mut n = first.len();
    for s in &c[1..] {
        let mut i = 0;
        for (a, b) in first.iter().zip(s.chars()) {
            if i >= n || a.to_lowercase().ne(b.to_lowercase()) {
                break;
            }
            i += 1;
        }
        n = n.min(i);
    }
    first[..n].iter().collect()
}

/// Start (byte offset) of the word ending at the cursor, and whether it is
/// in command position.
fn word_bounds(s: &str) -> (usize, bool) {
    let b = s.as_bytes();
    let mut start = 0;
    let mut in_s = false;
    let mut in_d = false;
    let mut i = 0;
    // Track command position: true at start and after ; | & ( and `
    let mut cmdpos = true;
    let mut word_cmdpos = true;
    let mut in_word = false;
    while i < b.len() {
        let c = b[i];
        if in_s {
            if c == b'\'' {
                in_s = false;
            }
        } else if in_d {
            if c == b'\\' {
                i += 1;
            } else if c == b'"' {
                in_d = false;
            }
        } else {
            match c {
                b'\\' => {
                    if !in_word {
                        in_word = true;
                        start = i;
                        word_cmdpos = cmdpos;
                    }
                    i += 1;
                }
                b'\'' | b'"' => {
                    if !in_word {
                        in_word = true;
                        start = i;
                        word_cmdpos = cmdpos;
                    }
                    if c == b'\'' { in_s = true } else { in_d = true }
                }
                b' ' | b'\t' => {
                    if in_word {
                        // An assignment prefix keeps command position.
                        let w = &s[start..i];
                        cmdpos = word_cmdpos && w.contains('=') && !w.starts_with('=');
                        if !cmdpos && word_cmdpos {
                            cmdpos = matches!(w, "sudo" | "doas" | "time" | "exec" | "command" | "builtin" | "nohup" | "env" | "then" | "do" | "else" | "!" | "if" | "while" | "until" | "{");
                        }
                    }
                    in_word = false;
                }
                b';' | b'|' | b'&' | b'(' | b'`' | b'{' | b'\n' => {
                    in_word = false;
                    cmdpos = true;
                }
                b'<' | b'>' => {
                    in_word = false;
                    cmdpos = false;
                }
                _ => {
                    if !in_word {
                        in_word = true;
                        start = i;
                        word_cmdpos = cmdpos;
                    }
                }
            }
        }
        i += 1;
    }
    if in_word { (start, word_cmdpos) } else { (s.len(), cmdpos) }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn word_left(b: &[char], mut p: usize) -> usize {
    while p > 0 && !is_word_char(b[p - 1]) {
        p -= 1;
    }
    while p > 0 && is_word_char(b[p - 1]) {
        p -= 1;
    }
    p
}

fn word_right(b: &[char], mut p: usize) -> usize {
    while p < b.len() && !is_word_char(b[p]) {
        p += 1;
    }
    while p < b.len() && is_word_char(b[p]) {
        p += 1;
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths() {
        assert_eq!(prompt_width("\x1b[32mab\x1b[0m$ "), 4);
        assert_eq!(prompt_width("\x01\x1b]0;title\x07\x02x"), 1);
        assert_eq!(char_width('中'), 2);
    }

    #[test]
    fn bounds() {
        assert_eq!(word_bounds("ls fo"), (3, false));
        assert_eq!(word_bounds("gi"), (0, true));
        assert_eq!(word_bounds("a | gr"), (4, true));
        assert_eq!(word_bounds("FOO=1 ma"), (6, true));
        assert_eq!(word_bounds("echo "), (5, false));
        assert_eq!(word_bounds("sudo ma"), (5, true));
    }

    #[test]
    fn lcp() {
        assert_eq!(common_prefix(&["foobar".into(), "foobaz".into()]), "fooba");
    }
}
