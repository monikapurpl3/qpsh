//! Colours for the command line while it is typed.
//!
//! The whole line is read again for each key: one pass, without allocations
//! after the first few and without any system call, which takes a microsecond
//! for a long line. Whether a command exists is looked up in memory
//! ([`Programs`]); the folders of PATH are read by a thread in the background.
//! It isn't the shell's parser: that one stops at the first thing that isn't
//! finished, which is most of the time here.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// What a character belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum Class {
    #[default]
    Text,
    /// A command that exists.
    Command,
    /// A finished word where a command belongs, but there is none.
    Unknown,
    Keyword,
    String,
    Variable,
    Comment,
    Operator,
}

const NAMES: [&str; 8] = ["text", "command", "unknown", "keyword", "string", "variable", "comment", "operator"];

/// The colour of each class, as the numbers of an SGR sequence. They are of the
/// terminal's own palette, so they go with its theme.
#[derive(Clone, PartialEq, Debug)]
pub struct Colors([String; 8]);

impl Colors {
    /// From QPSH_HIGHLIGHT, such as `command=1;32:string=33`. None: without
    /// colours (`0`, `off`).
    pub fn new(set: &str) -> Option<Colors> {
        if matches!(set, "0" | "off" | "no") {
            return None;
        }
        let mut c = Colors(["", "32", "31", "35", "33", "36", "90", "1"].map(String::from));
        for (k, v) in set.split(':').filter_map(|p| p.split_once('=')) {
            if let Some(i) = NAMES.iter().position(|n| *n == k) {
                if v.bytes().all(|b| b.is_ascii_digit() || b == b';') {
                    c.0[i] = v.to_string();
                }
            }
        }
        Some(c)
    }

    pub fn of(&self, c: Class) -> &str {
        &self.0[c as usize]
    }
}

/// Where the next word stands.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Place {
    Command,
    /// After `sudo` and the like: perhaps a command.
    Maybe,
    Argument,
    /// The name after `for`, `select`, `case` or `function`.
    Name(Head),
    /// Where `in` belongs.
    In(Head),
    /// `case x in HERE)`
    Pattern,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Head {
    For,
    Case,
    Function,
}

/// Something that has begun and must end.
#[derive(Clone, PartialEq, Debug)]
enum Open {
    /// Commands, up to `)`, a backquote or the end.
    List { until: char, place: Place, cases: u32, cond: bool, array: bool, redirect: bool, word: Option<usize>, plain: bool },
    Double,
    /// `'...'`, and `$'...'` with escapes.
    Single(bool),
    /// `${...}`
    Param,
    /// `$((...))` and `((...))`, with the parentheses that are open in it.
    Sum(u32),
}

const fn list(until: char, place: Place) -> Open {
    Open::List { until, place, cases: 0, cond: false, array: false, redirect: false, word: None, plain: true }
}

/// What is open at some place in a command.
#[derive(Clone, PartialEq, Debug)]
pub struct State {
    open: Vec<Open>,
    /// The ends of the here-documents that begin with the next line.
    docs: Vec<String>,
    /// In a here-document up to this line.
    doc: Option<String>,
}

impl Default for State {
    fn default() -> State {
        State { open: vec![list('\0', Place::Command)], docs: Vec::new(), doc: None }
    }
}

fn keyword(w: &str) -> Option<Place> {
    Some(match w {
        "if" | "then" | "else" | "elif" | "while" | "until" | "do" | "!" | "{" | "time" | "coproc" => Place::Command,
        "fi" | "done" | "}" | "[[" => Place::Argument,
        "for" | "select" => Place::Name(Head::For),
        "case" => Place::Name(Head::Case),
        "function" => Place::Name(Head::Function),
        _ => return None,
    })
}

fn runs_another(w: &str) -> bool {
    matches!(w, "sudo" | "doas" | "exec" | "command" | "builtin" | "nohup" | "env" | "nice" | "xargs" | "timeout" | "eval")
}

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The length of `NAME=` or `NAME+=` or `NAME[...]=` that a word begins with.
fn assignment(w: &[char]) -> Option<usize> {
    let n = w.iter().take_while(|c| name_char(**c)).count();
    if n == 0 || w[0].is_ascii_digit() {
        return None;
    }
    let mut i = n;
    if w.get(i) == Some(&'[') {
        i += w[i..].iter().position(|&c| c == ']')? + 1;
    }
    if w.get(i) == Some(&'+') {
        i += 1;
    }
    (w.get(i) == Some(&'=')).then_some(i + 1)
}

/// Read `t`, a line or several, from `st` on, and say what each character is.
/// `known`: does this command exist (None: can't tell)? `cursor`: the word it
/// is at the end of isn't finished.
pub fn scan(st: &mut State, t: &[char], cursor: Option<usize>, known: &mut dyn FnMut(&str) -> Option<bool>, out: &mut Vec<Class>) {
    out.clear();
    out.resize(t.len(), Class::Text);
    let mut i = 0;
    while i < t.len() {
        if let Some(end) = &st.doc {
            // Up to a line that is only the word.
            let to = t[i..].iter().position(|&c| c == '\n').map_or(t.len(), |n| i + n);
            let last = t[i..to].iter().skip_while(|c| **c == '\t').copied().eq(end.chars());
            out[i..to].fill(if last { Class::Operator } else { Class::String });
            if last {
                st.doc = (!st.docs.is_empty()).then(|| st.docs.remove(0));
            }
            i = to + 1;
            continue;
        }
        let c = t[i];
        let next = t.get(i + 1).copied();
        // What all but '...' have.
        let single = matches!(st.open.last(), Some(Open::Single(_)));
        if c == '$' && !single {
            i = dollar(st, t, i, out);
            continue;
        }
        if c == '`' && !single {
            out[i] = Class::Variable;
            if let Some(at) = st.open.iter().rposition(|o| matches!(o, Open::List { until: '`', .. })) {
                end_word(st, t, i, cursor, known, out);
                st.open.truncate(at.max(1));
            } else {
                begin_word(st, i, false);
                st.open.push(list('`', Place::Command));
            }
            i += 1;
            continue;
        }
        match st.open.last_mut() {
            Some(Open::Single(escapes)) => {
                out[i] = Class::String;
                if c == '\\' && *escapes && next.is_some() {
                    out[i + 1] = Class::String;
                    i += 1;
                } else if c == '\'' {
                    st.open.pop();
                }
                i += 1;
            }
            Some(Open::Double) => {
                out[i] = Class::String;
                if c == '\\' && next.is_some() {
                    out[i + 1] = Class::String;
                    i += 1;
                } else if c == '"' {
                    st.open.pop();
                }
                i += 1;
            }
            Some(Open::Param) => {
                out[i] = Class::Variable;
                match c {
                    '}' => {
                        st.open.pop();
                    }
                    '\\' if next.is_some() => {
                        out[i + 1] = Class::Variable;
                        i += 1;
                    }
                    '"' => {
                        out[i] = Class::String;
                        st.open.push(Open::Double);
                    }
                    '\'' if !st.open.contains(&Open::Double) => {
                        out[i] = Class::String;
                        st.open.push(Open::Single(false));
                    }
                    _ => {}
                }
                i += 1;
            }
            Some(Open::Sum(depth)) => {
                match c {
                    '(' => *depth += 1,
                    ')' if *depth > 0 => *depth -= 1,
                    ')' => {
                        let n = if next == Some(')') { 2 } else { 1 };
                        out[i..i + n].fill(Class::Variable);
                        st.open.pop();
                        i += n;
                        continue;
                    }
                    '"' => {
                        out[i] = Class::String;
                        st.open.push(Open::Double);
                    }
                    _ => {}
                }
                i += 1;
            }
            _ => i = commands(st, t, i, cursor, known, out),
        }
    }
    if st.doc.is_none() {
        end_word(st, t, t.len(), cursor, known, out);
    }
}

/// A word begins at `i`, or goes on with something that isn't plain text.
fn begin_word(st: &mut State, i: usize, still_plain: bool) {
    if let Some(Open::List { word, plain, .. }) = st.open.last_mut() {
        if word.is_none() {
            (*word, *plain) = (Some(i), true);
        }
        *plain &= still_plain;
    }
}

/// `$` at `i`: returns where it goes on.
fn dollar(st: &mut State, t: &[char], i: usize, out: &mut [Class]) -> usize {
    let in_list = matches!(st.open.last(), Some(Open::List { .. }));
    let n = match t.get(i + 1) {
        Some('(') if t.get(i + 2) == Some(&'(') => {
            begin_word(st, i, false);
            st.open.push(Open::Sum(0));
            3
        }
        Some('(') => {
            begin_word(st, i, false);
            st.open.push(list(')', Place::Command));
            2
        }
        Some('{') => {
            begin_word(st, i, false);
            st.open.push(Open::Param);
            2
        }
        Some('\'') if in_list => {
            begin_word(st, i, false);
            out[i..i + 2].fill(Class::String);
            st.open.push(Open::Single(true));
            return i + 2;
        }
        Some(c) if name_char(*c) && !c.is_ascii_digit() => {
            begin_word(st, i, false);
            1 + t[i + 1..].iter().take_while(|c| name_char(**c)).count()
        }
        Some('0'..='9' | '?' | '!' | '#' | '@' | '*' | '$' | '-') => {
            begin_word(st, i, false);
            2
        }
        _ => {
            begin_word(st, i, false);
            if !in_list {
                out[i] = if matches!(st.open.last(), Some(Open::Param)) { Class::Variable } else { Class::String };
            }
            return i + 1;
        }
    };
    out[i..i + n].fill(Class::Variable);
    i + n
}

/// One step in a list of commands.
fn commands(st: &mut State, t: &[char], i: usize, cursor: Option<usize>, known: &mut dyn FnMut(&str) -> Option<bool>, out: &mut [Class]) -> usize {
    let c = t[i];
    let next = t.get(i + 1).copied();
    let new_word = matches!(st.open.last(), Some(Open::List { word: None, .. }));
    match c {
        ' ' | '\t' => {
            end_word(st, t, i, cursor, known, out);
            i + 1
        }
        '#' if new_word => {
            let to = t[i..].iter().position(|&c| c == '\n').map_or(t.len(), |n| i + n);
            out[i..to].fill(Class::Comment);
            to
        }
        '\\' => {
            begin_word(st, i, false);
            (i + 2).min(t.len())
        }
        '\'' | '"' => {
            begin_word(st, i, false);
            out[i] = Class::String;
            st.open.push(if c == '"' { Open::Double } else { Open::Single(false) });
            i + 1
        }
        '\n' | ';' | '&' | '|' => {
            // (Not `&>` and the like: a redirection.)
            if c == '&' && next == Some('>') {
                end_word(st, t, i, cursor, known, out);
                out[i] = Class::Operator;
                return i + 1;
            }
            end_word(st, t, i, cursor, known, out);
            let n = if c != '\n' && (next == Some(c) || c == '|' && next == Some('&') || c == ';' && next == Some('&')) { 2 } else { 1 };
            if c != '\n' {
                out[i..i + n].fill(Class::Operator);
            }
            if let Some(Open::List { place, cases, cond, array, .. }) = st.open.last_mut() {
                if !*cond && !*array {
                    *place = if n == 2 && c == ';' && *cases > 0 { Place::Pattern } else if matches!(c, '\n' | '|') && *place == Place::Pattern { Place::Pattern } else { Place::Command };
                }
            }
            if c == '\n' && !st.docs.is_empty() {
                st.doc = Some(st.docs.remove(0));
            }
            i + n
        }
        '<' | '>' => {
            // `2>`
            if let Some(Open::List { word: w @ Some(_), plain: true, .. }) = st.open.last_mut() {
                let from = w.unwrap_or(i);
                if t[from..i].iter().all(|c| c.is_ascii_digit()) {
                    out[from..i].fill(Class::Operator);
                    *w = None;
                }
            }
            end_word(st, t, i, cursor, known, out);
            if next == Some('(') {
                out[i..i + 2].fill(Class::Operator);
                begin_word(st, i, false);
                st.open.push(list(')', Place::Command));
                return i + 2;
            }
            let n = t[i..].iter().take(3).take_while(|&&x| x == c || x == '&' || x == '|').count();
            out[i..i + n].fill(Class::Operator);
            if let Some(Open::List { cond, redirect, .. }) = st.open.last_mut() {
                *redirect = !*cond;
            }
            if c == '<' && n == 2 && t[i + 1] == '<' {
                return i + n + document(st, &t[i + n..], &mut out[i + n..]);
            }
            i + n
        }
        '(' => {
            let (at_start, assigned) = match st.open.last() {
                Some(Open::List { place, word, plain, .. }) => (*place == Place::Command && word.is_none() || *place == Place::Name(Head::For), word.is_some_and(|w| *plain && assignment(&t[w..i]) == Some(i - w))),
                _ => (false, false),
            };
            out[i] = Class::Operator;
            if at_start && next == Some('(') {
                out[i + 1] = Class::Operator;
                st.open.push(Open::Sum(0));
                return i + 2;
            }
            if assigned {
                let mut l = list(')', Place::Argument);
                if let Open::List { array, .. } = &mut l {
                    *array = true;
                }
                st.open.push(l);
                return i + 1;
            }
            // `name()`
            let mut after = t[i + 1..].iter().enumerate().skip_while(|(_, c)| **c == ' ');
            if let (false, Some((n, ')'))) = (at_start, after.next()) {
                out[i + 1 + n] = Class::Operator;
                if let Some(Open::List { place, word, .. }) = st.open.last_mut() {
                    (*place, *word) = (Place::Command, None);
                }
                return i + 2 + n;
            }
            if matches!(st.open.last(), Some(Open::List { place: Place::Pattern, .. } | Open::List { cond: true, .. })) {
                return i + 1;
            }
            end_word(st, t, i, cursor, known, out);
            st.open.push(list(')', Place::Command));
            i + 1
        }
        ')' => {
            end_word(st, t, i, cursor, known, out);
            out[i] = Class::Operator;
            match st.open.last_mut() {
                Some(Open::List { place: place @ Place::Pattern, .. }) => *place = Place::Command,
                Some(Open::List { until: ')', .. }) => {
                    let array = matches!(st.open.pop(), Some(Open::List { array: true, .. }));
                    // Part of a word ($(...)), or a list of its own.
                    match st.open.last_mut() {
                        _ if array => {}
                        Some(Open::List { word: Some(_), .. }) => out[i] = Class::Variable,
                        Some(Open::List { place, .. }) => *place = Place::Argument,
                        _ => out[i] = Class::Variable,
                    }
                }
                _ => {}
            }
            i + 1
        }
        _ => {
            begin_word(st, i, true);
            i + 1
        }
    }
}

/// The word after `<<`: the last line of the document. Returns its length.
fn document(st: &mut State, t: &[char], out: &mut [Class]) -> usize {
    let mut i = usize::from(t.first() == Some(&'-'));
    i += t[i..].iter().take_while(|c| **c == ' ').count();
    let from = i;
    let mut end = String::new();
    let mut quote = None;
    while let Some(&c) = t.get(i) {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => end.push(c),
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == '\\' => {}
            None if c.is_whitespace() || matches!(c, ';' | '&' | '|' | '<' | '>' | '(' | ')') => break,
            None => end.push(c),
        }
        i += 1;
    }
    out[from..i].fill(Class::Operator);
    if let Some(Open::List { redirect, .. }) = st.open.last_mut() {
        *redirect = false;
    }
    if !end.is_empty() {
        st.docs.push(end);
    }
    i
}

/// The word that began somewhere ends at `to`: what was it?
fn end_word(st: &mut State, t: &[char], to: usize, cursor: Option<usize>, known: &mut dyn FnMut(&str) -> Option<bool>, out: &mut [Class]) {
    let Some(Open::List { place, cases, cond, redirect, word, plain, array, .. }) = st.open.last_mut() else { return };
    let Some(from) = word.take() else { return };
    if std::mem::take(redirect) || *array {
        return;
    }
    let w = &t[from.min(to)..to];
    let first = if *place == Place::Command { assignment(w) } else { None };
    if let Some(n) = first {
        out[from..from + n].fill(Class::Variable);
        return;
    }
    if *cond {
        if *plain && w == [']', ']'] {
            out[from..to].fill(Class::Keyword);
            *cond = false;
        }
        return;
    }
    // Longer than any command, or not plain: nothing to look up.
    let mut buf = [0u8; 256];
    let mut len = 0;
    let mut ok = *plain;
    for c in w {
        if !ok || len + 4 > buf.len() {
            ok = false;
            break;
        }
        len += c.encode_utf8(&mut buf[len..]).len();
    }
    let text = if ok { std::str::from_utf8(&buf[..len]).unwrap_or("") } else { "" };
    let mut paint = |c: Class| out[from..to].fill(c);
    match *place {
        Place::Command => {
            if let Some(p) = keyword(text) {
                paint(Class::Keyword);
                *cond = text == "[[";
                *place = p;
                return;
            }
            if text == "esac" {
                paint(Class::Keyword);
                *cases = cases.saturating_sub(1);
                *place = Place::Argument;
                return;
            }
            *place = if runs_another(text) { Place::Maybe } else { Place::Argument };
            // A path, a pattern or `~` can't be looked up in memory.
            if text.is_empty() || text.contains(['/', '\\', '*', '?', '[', '~', '{']) && text != "[" {
                return;
            }
            let call = t[to..].iter().find(|c| **c != ' ') == Some(&'(');
            match known(text) {
                Some(true) => paint(Class::Command),
                Some(false) if cursor != Some(to) && !call => paint(Class::Unknown),
                _ => {}
            }
        }
        Place::Maybe => {
            if text.starts_with('-') || text.contains('=') || text.starts_with(|c: char| c.is_ascii_digit()) {
                return;
            }
            *place = Place::Argument;
            if !text.is_empty() && known(text) == Some(true) {
                paint(Class::Command);
            }
        }
        Place::Name(h) => {
            if h != Head::Case {
                paint(Class::Variable);
            }
            *place = if h == Head::Function { Place::Command } else { Place::In(h) };
        }
        Place::In(h) if text == "in" => {
            paint(Class::Keyword);
            if h == Head::Case {
                *cases += 1;
            }
            *place = if h == Head::Case { Place::Pattern } else { Place::Argument };
        }
        Place::In(_) if text == "do" => {
            paint(Class::Keyword);
            *place = Place::Command;
        }
        Place::Pattern if text == "esac" => {
            paint(Class::Keyword);
            *cases = cases.saturating_sub(1);
            *place = Place::Argument;
        }
        _ => {}
    }
}

// ------------------------------------------------------------ programs

/// The programs in the folders of PATH, by name in lower case, with and
/// without `.exe` and the like.
#[derive(Default)]
struct Found {
    /// The PATH they are for.
    path: String,
    names: Arc<HashSet<Box<str>>>,
    /// Each folder's own, and when it had them.
    dirs: HashMap<PathBuf, (Option<SystemTime>, Arc<Vec<Box<str>>>)>,
    at: Option<Instant>,
    busy: bool,
}

static FOUND: Mutex<Option<Found>> = Mutex::new(None);

fn names_in(dir: &Path) -> Vec<Box<str>> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(n) = e.file_name().into_string() else { continue };
        let n = n.to_ascii_lowercase();
        match n.rsplit_once('.') {
            Some((stem, "exe" | "com" | "bat" | "cmd" | "ps1")) => {
                v.push(stem.into());
                v.push(n.into());
            }
            Some((_, "dll" | "pdb" | "lib" | "txt" | "ini" | "xml" | "mui" | "sys" | "h" | "json" | "png")) => {}
            _ => v.push(n.into()),
        }
    }
    v
}

/// The programs on PATH, as far as they are known by now.
pub struct Programs(Option<Arc<HashSet<Box<str>>>>);

impl Programs {
    /// Never waits: a new PATH, or folders that may have changed, are looked at
    /// in the background.
    pub fn of(path: &str) -> Programs {
        let mut f = FOUND.lock().unwrap_or_else(|e| e.into_inner());
        let f = f.get_or_insert_with(Found::default);
        let same = f.path == path && f.at.is_some();
        if !f.busy && (!same || f.at.is_some_and(|t| t.elapsed() > Duration::from_secs(3))) {
            f.busy = true;
            let path = path.to_string();
            let started = std::thread::Builder::new().stack_size(256 << 10).spawn(move || look(path)).is_ok();
            f.busy = started;
        }
        Programs(same.then(|| f.names.clone()))
    }

    /// None: not known yet.
    pub fn has(&self, name: &str) -> Option<bool> {
        let names = self.0.as_ref()?;
        if name.bytes().any(|b| b.is_ascii_uppercase()) {
            return Some(names.contains(&name.to_ascii_lowercase()[..]));
        }
        Some(names.contains(name))
    }
}

fn look(path: String) {
    let old = {
        let mut f = FOUND.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut f.get_or_insert_with(Found::default).dirs)
    };
    let mut dirs = HashMap::new();
    let mut names: HashSet<Box<str>> = HashSet::new();
    for d in crate::shell::lookup::split_path_list(&path) {
        let d = PathBuf::from(qcore::posix_to_windows(&d).unwrap_or(d));
        if !d.is_absolute() || dirs.contains_key(&d) {
            continue;
        }
        let when = std::fs::metadata(&d).and_then(|m| m.modified()).ok();
        let own = match old.get(&d) {
            Some((w, n)) if *w == when && when.is_some() => n.clone(),
            _ => Arc::new(names_in(&d)),
        };
        names.extend(own.iter().cloned());
        dirs.insert(d, (when, own));
    }
    let mut f = FOUND.lock().unwrap_or_else(|e| e.into_inner());
    *f = Some(Found { path, names: Arc::new(names), dirs, at: Some(Instant::now()), busy: false });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marks(before: &str, t: &str, cursor: Option<usize>) -> String {
        let mut known = |w: &str| (w != "later").then(|| matches!(w, "echo" | "ls" | "grep" | "sudo" | "env" | "cat" | "true" | "[" | "read"));
        let (mut st, mut out) = (State::default(), Vec::new());
        scan(&mut st, &before.chars().collect::<Vec<_>>(), None, &mut known, &mut out);
        scan(&mut st, &t.chars().collect::<Vec<_>>(), cursor, &mut known, &mut out);
        out.iter().map(|c| b".cukSvCo"[*c as usize] as char).collect()
    }

    #[test]
    fn classes() {
        let mut wrong = String::new();
        for (text, want) in [
            ("echo hi", "cccc..."),
            ("nope hi | ls -l", "uuuu....o.cc..."),
            ("later x", "......."),
            ("./x; a/b", "...o...."),
            ("A=1 B+=\"x\" ls $A", "vv..vvvSSS.cc.vv"),
            ("if true; then ls; fi # end", "kk.cccco.kkkk.cco.kk.CCCCC"),
            ("for i in a b; do echo $i; done", "kkk.v.kk....o.kk.cccc.vvo.kkkk"),
            ("case $x in a|b) ls;; *) nope;; esac", "kkkk.vv.kk..o.o.ccoo..o.uuuuoo.kkkk"),
            ("[[ -f $x && a < b ]] && ls", "kk....vv.oo...o...kk.oo.cc"),
            ("(cd x; ls) 2>&1 >out", "ouu..o.cco.ooo..o..."),
            ("f() { ls; }", ".oo.k.cco.k"),
            ("echo \"a $x $(ls \"b\") c\" 'd'", "cccc.SSSvvSvvcc.SSSvSSS.SSS"),
            ("echo ${x:-\"a\"}b `ls` $((1+(2)))", "cccc.vvvvvSSSv..vccv.vvv.....vv"),
            ("sudo -u me ls; env A=1 ls", "cccc.........o.ccc.....cc"),
            ("a=(ls nope) ls", "vvo.......o.cc"),
            ("cat <<'E' | grep x", "ccc.ooooo.o.cccc.."),
            ("echo $'a\\'b' c", "cccc.SSSSSSS.."),
            ("$x a; \"ls\" a", "vv..o.SSSS.."),
            ("echo a#b #c", "cccc.....CC"),
            ("ls &> x && nope", "cc.oo...oo.uuuu"),
            ("while read l; do :; done < f", "kkkkk.cccc..o.kk.uo.kkkk.o.."),
        ] {
            let got = marks("", text, None);
            if got != want {
                wrong.push_str(&format!("{text}\n{got}\n{want} expected\n\n"));
            }
        }
        assert!(wrong.is_empty(), "\n{wrong}");
        // A word that is still being written isn't wrong yet.
        assert_eq!(marks("", "nope", Some(4)), "....");
        assert_eq!(marks("", "nope ", Some(5)), "uuuu.");
        assert_eq!(marks("", "nope a", Some(2)), "uuuu..");
        // What the lines before have left open.
        assert_eq!(marks("echo 'a\n", "b' $x", None), "SS.vv");
        assert_eq!(marks("if true\n", "then ls", None), "kkkk.cc");
        assert_eq!(marks("cat <<E\na\n", "$x ls", None), "SSSSS");
        assert_eq!(marks("cat <<E\na\n", "E", None), "o");
        assert_eq!(marks("cat <<E\na\nE\n", "ls", None), "cc");
        assert_eq!(marks("case a in\n", "ls) ls", None), "..o.cc");
    }

    /// Whatever is typed, at any place in it: no panic, and one class for each
    /// character.
    #[test]
    fn half_finished() {
        let texts = ["echo \"${x:-$(ls 'a' `b \\` c`)}\" <<E >&2 | (a) $((1+(2)", "case a in (b) ;;& c) x=(1 2) ;; esac", "$'\\", "a <<\"E F\" b", "))}}``\"'$((${", "f ( ) { :; } 2>&1 &>x |& y", "é='ü' ñ"];
        for t in texts {
            let c: Vec<char> = t.chars().collect();
            for i in 0..=c.len() {
                for j in 0..=i {
                    let (mut st, mut out) = (State::default(), Vec::new());
                    scan(&mut st, &c[..j], None, &mut |_| Some(true), &mut out);
                    scan(&mut st, &c[j..i], Some(i - j), &mut |_| Some(false), &mut out);
                    assert_eq!(out.len(), i - j);
                }
            }
        }
    }

    #[test]
    fn colors() {
        assert_eq!(Colors::new("0"), None);
        let c = Colors::new("command=1;32:nope=1:string=x:comment=").unwrap();
        assert_eq!((c.of(Class::Command), c.of(Class::String), c.of(Class::Comment)), ("1;32", "33", ""));
    }

    /// `cargo test --release -p qpsh --bin qpsh highlight -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn speed() {
        let line = "for f in *.c; do gcc -O2 -c \"$f\" -o \"${f%.c}.o\" && echo \"$(date) done: $f\" >> build.log; done | grep -v 'x y'; ";
        for n in [1, 10, 100] {
            let t: Vec<char> = line.chars().cycle().take(line.len() * n).collect();
            let (mut out, begin) = (Vec::new(), State::default());
            let names: HashSet<Box<str>> = ["gcc", "echo", "date", "grep"].map(|s| s.into()).into();
            let t0 = Instant::now();
            for _ in 0..1000 {
                scan(&mut begin.clone(), &t, Some(t.len()), &mut |w| Some(names.contains(w)), &mut out);
            }
            eprintln!("{} characters: {:.2} us", t.len(), t0.elapsed().as_secs_f64() * 1e3);
        }
    }
}
