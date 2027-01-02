//! The history: the list of `history` and `fc`, and how the commands of a script get into
//! it after `set -o history`. bash reads such a script line by line: each line has its `!!`
//! replaced, is noted, and only then runs; a command of several lines is one entry.

use super::exec::Shell;
use super::histexp::{self, Expanded};
use super::parser::Parser;
use std::io::Write;

#[derive(Default)]
pub struct History {
    lines: Vec<String>,
    /// When each was added, in seconds since 1970; 0 if nobody wanted times then.
    times: Vec<u64>,
    /// How many of the first ones $HISTSIZE has pushed out: the numbers go on.
    gone: usize,
    max: Option<usize>,
    /// Added since the file was read or written.
    pub fresh: usize,
    /// How many lines of the file are in the list already, or were (`history -n`).
    pub of_file: usize,
    /// The line that runs now is the last entry: `fc` and `history -s` are about the others.
    pub own: bool,
}

impl std::ops::Deref for History {
    type Target = [String];
    fn deref(&self) -> &[String] {
        &self.lines
    }
}

impl History {
    pub const fn new() -> History {
        History { lines: Vec::new(), times: Vec::new(), gone: 0, max: None, fresh: 0, of_file: 0, own: false }
    }

    pub fn push(&mut self, line: String, time: u64) {
        self.lines.push(line);
        self.times.push(time);
        self.fresh += 1;
        self.gone += self.shorten();
    }

    pub fn set(&mut self, lines: Vec<String>) {
        self.times = vec![0; lines.len()];
        self.lines = lines;
    }

    pub fn clear(&mut self) {
        *self = History { max: self.max, of_file: self.of_file, ..History::new() };
    }

    pub fn pop(&mut self) -> Option<String> {
        self.times.pop();
        self.fresh = self.fresh.saturating_sub(1);
        self.lines.pop()
    }

    pub fn remove(&mut self, range: std::ops::Range<usize>) {
        self.fresh = self.fresh.saturating_sub(range.len());
        self.times.drain(range.clone());
        self.lines.drain(range);
    }

    /// Only so many from now on.
    pub fn keep(&mut self, max: Option<usize>) {
        self.max = max;
        let over = self.shorten();
        if over > 0 {
            // (Not one less because it should be so: bash counts like this after `HISTSIZE=4`.)
            self.gone = over - 1;
        }
    }

    fn shorten(&mut self) -> usize {
        let over = self.max.map_or(0, |m| self.lines.len().saturating_sub(m));
        if over > 0 {
            self.lines.drain(..over);
            self.times.drain(..over);
        }
        over
    }

    /// The number that `history` shows for an entry.
    pub fn number(&self, i: usize) -> usize {
        self.gone + i + 1
    }

    /// The entry with a number, which may have none.
    pub fn at(&self, number: i64) -> i64 {
        number - self.gone as i64 - 1
    }

    pub fn time(&self, i: usize) -> u64 {
        self.times.get(i).copied().unwrap_or(0)
    }
}

// ------------------------------------------------------------ lines to one entry

/// What a command that goes on in the next line is in the middle of.
#[derive(PartialEq, Clone, Copy, Debug)]
enum End {
    /// A string, `$(...)` or a here-document: the newline is part of it.
    Inside,
    /// A `#` ended the line: what follows must not become part of the comment.
    Comment,
    /// `a &&`, `do`, `x)`: another command or word follows anyway.
    Open,
    /// A command, which needs a `;`.
    Command,
}

/// Where `text`, the first lines of a command, ends.
fn end_of(text: &str) -> End {
    let c: Vec<char> = text.chars().collect();
    let mut i = 0;
    // `(` of a subshell, `a` of an array, `c` of a `case`, `p` of its `(x)`, `[` of a `[[`.
    let mut stack: Vec<char> = Vec::new();
    let mut heredocs: Vec<(String, bool)> = Vec::new();
    let mut end = End::Open;
    // Where a keyword can be; the last words of the command.
    let (mut start, mut last, mut before) = (true, String::new(), String::new());
    while i < c.len() {
        let at = c[i];
        match at {
            '\\' if c.get(i + 1) == Some(&'\n') => i += 2,
            ' ' | '\t' => i += 1,
            '\n' => {
                i += 1;
                for (word, tabs) in std::mem::take(&mut heredocs) {
                    loop {
                        if i >= c.len() {
                            return End::Inside;
                        }
                        let to = c[i..].iter().position(|x| *x == '\n').map_or(c.len(), |n| i + n);
                        let l: String = c[i..to].iter().collect();
                        i = (to + 1).min(c.len());
                        if (if tabs { l.trim_start_matches('\t') } else { &l }) == word {
                            break;
                        }
                    }
                }
                if !matches!(stack.last(), Some('a' | '[')) && end == End::Command {
                    (start, last, before) = (true, String::new(), String::new());
                }
            }
            '#' if i == 0 || c[i - 1].is_whitespace() || ";&|()".contains(c[i - 1]) => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
                if i + 1 >= c.len() {
                    return End::Comment;
                }
            }
            ';' | '&' | '|' => {
                let from = i;
                while i < c.len() && ";&|".contains(c[i]) {
                    i += 1;
                }
                // `2>&1`, `&>`
                if at == '&' && (from > 0 && matches!(c[from - 1], '>' | '<') || c.get(i) == Some(&'>')) {
                    continue;
                }
                if c[from..i].starts_with(&[';', ';']) || c[from..i].starts_with(&[';', '&']) {
                    last = ";;".into();
                }
                (start, end) = (true, End::Open);
                if last != ";;" {
                    (last, before) = (String::new(), String::new());
                }
            }
            '<' if c.get(i + 1) == Some(&'<') && c.get(i + 2) != Some(&'<') => {
                i += 2;
                let tabs = c.get(i) == Some(&'-');
                i += tabs as usize;
                while matches!(c.get(i), Some(' ' | '\t')) {
                    i += 1;
                }
                let Some(to) = word_end(&c, i) else { return End::Inside };
                heredocs.push((c[i..to].iter().filter(|x| !matches!(x, '\'' | '"' | '\\')).collect(), tabs));
                i = to;
            }
            '<' | '>' if c.get(i + 1) != Some(&'(') => i += 1,
            '(' => {
                // `f()`
                let mut k = i + 1;
                while matches!(c.get(k), Some(' ' | '\t')) {
                    k += 1;
                }
                if c.get(k) == Some(&')') && !start {
                    (i, start, end) = (k + 1, true, End::Open);
                    continue;
                }
                // `((...))`
                if start && c.get(i + 1) == Some(&'(') {
                    let Some(to) = close(&c, i) else { return End::Inside };
                    (i, start, end) = (to, false, End::Command);
                    continue;
                }
                stack.push(if matches!(last.as_str(), "in" | ";;") { 'p' } else { '(' });
                (i, start, end) = (i + 1, true, End::Open);
            }
            ')' => {
                i += 1;
                // (The end of a pattern of `case` has no `(`.)
                match stack.last() {
                    Some('(' | 'a') => {
                        stack.pop();
                        (start, end) = (false, End::Command);
                    }
                    Some('p') => {
                        stack.pop();
                        (start, end) = (true, End::Open);
                    }
                    _ => (start, end) = (true, End::Open),
                }
                last.clear();
            }
            _ => {
                let Some(to) = word_end(&c, i) else { return End::Inside };
                let word: String = c[i..to].iter().collect();
                i = to;
                // `a=(`, `a+=(`
                if c.get(i) == Some(&'(') && word.ends_with('=') {
                    stack.push('a');
                    (i, start, end) = (i + 1, false, End::Open);
                    continue;
                }
                if matches!(stack.last(), Some('a' | '[')) {
                    if stack.last() == Some(&'[') && word == "]]" {
                        stack.pop();
                        end = End::Command;
                    }
                    continue;
                }
                let (key, was_start) = (start, start);
                (start, end) = (false, End::Command);
                match word.as_str() {
                    "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "{" | "!" | "time" if key => (start, end) = (true, End::Open),
                    "[[" if key => {
                        stack.push('[');
                        end = End::Open;
                    }
                    "case" if key => {
                        stack.push('c');
                        end = End::Open;
                    }
                    "esac" if stack.last() == Some(&'c') && (key || last == ";;") => {
                        stack.pop();
                    }
                    "for" | "select" | "function" if key => end = End::Open,
                    // `for x`, `case x`, `function f`
                    _ if matches!(last.as_str(), "for" | "select" | "case" | "function") && !was_start => end = End::Open,
                    "in" if before == "case" => end = End::Open,
                    "do" | "{" if matches!(before.as_str(), "for" | "select" | "function") => (start, end) = (true, End::Open),
                    _ => {}
                }
                before = std::mem::replace(&mut last, word);
            }
        }
    }
    if matches!(stack.last(), Some('a' | '[')) { End::Open } else { end }
}

/// The end of the word at `i`; none if a quote or a `$(` in it is open.
fn word_end(c: &[char], mut i: usize) -> Option<usize> {
    while i < c.len() {
        match c[i] {
            '\\' => i += 2,
            '\'' => i += 2 + c[i + 1..].iter().position(|x| *x == '\'')?,
            '"' => {
                i += 1;
                loop {
                    match c.get(i)? {
                        '"' => break,
                        '\\' => i += 2,
                        '$' if c.get(i + 1) == Some(&'(') => i = close(c, i + 1)?,
                        _ => i += 1,
                    }
                }
                i += 1;
            }
            '`' => {
                i += 1;
                while *c.get(i)? != '`' {
                    i += if c[i] == '\\' { 2 } else { 1 };
                }
                i += 1;
            }
            '$' | '<' | '>' if c.get(i + 1) == Some(&'(') => i = close(c, i + 1)?,
            '$' if c.get(i + 1) == Some(&'{') => {
                i += 2;
                while *c.get(i)? != '}' {
                    i = word_end(c, i).filter(|e| *e > i && c[i] != '}').map_or(i + 1, |e| e.min(i + 1 + c[i..e].iter().position(|x| *x == '}').unwrap_or(e - i - 1)));
                }
                i += 1;
            }
            x if x.is_whitespace() || ";&|()<>".contains(x) => break,
            _ => i += 1,
        }
    }
    Some(i.min(c.len()))
}

/// Past the `)` of the `(` at `i`.
pub(super) fn close(c: &[char], i: usize) -> Option<usize> {
    let mut depth = 0;
    let mut i = i;
    while i < c.len() {
        match c[i] {
            '(' => {
                depth += 1;
                i += 1;
            }
            ')' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            '\'' | '"' | '`' | '\\' => i = word_end(c, i)?.max(i + 1),
            _ => i += 1,
        }
    }
    None
}

/// The command that the script's lines are read for.
#[derive(Default)]
struct Command {
    /// How many lines it has so far.
    lines: usize,
    /// It is the last entry of the history.
    noted: bool,
}

impl Shell {
    /// The list as long as $HISTSIZE allows now.
    pub(super) fn sized(&mut self) -> std::sync::MutexGuard<'_, History> {
        let max = self.get("HISTSIZE").and_then(|v| v.trim().parse::<i64>().ok()).filter(|n| *n >= 0).map(|n| n as usize);
        let mut h = self.history.lock().unwrap();
        h.keep(max);
        h
    }

    fn now(&self) -> u64 {
        if self.interactive || self.is_set("HISTTIMEFORMAT") { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) } else { 0 }
    }

    /// `set -o history` and `set +o history`.
    pub fn set_history(&mut self, on: bool) {
        let was = std::mem::replace(&mut self.opts.history, on);
        if !on || was || self.interactive {
            return;
        }
        if !self.is_set("HISTSIZE") {
            let _ = self.set("HISTSIZE", "500");
        }
        if !self.is_set("HISTFILESIZE") {
            let n = self.get("HISTSIZE").unwrap_or_default();
            let _ = self.set("HISTFILESIZE", n);
        }
        if self.sized().is_empty() {
            if let Some(f) = self.get("HISTFILE").filter(|f| !f.is_empty()) {
                let _ = self.read_history(&f, 0);
                self.history.lock().unwrap().fresh = 0;
            }
        }
    }

    /// Add the lines of a file from the one after `skip` on.
    pub fn read_history(&mut self, file: &str, skip: usize) -> std::io::Result<()> {
        let data = std::fs::read(qcore::resolve(&self.cwd, file))?;
        let text = String::from_utf8_lossy(&data).replace("\r\n", "\n");
        let (interactive, now) = (self.interactive, self.now());
        let mut h = self.sized();
        let (mut time, mut n) = (now, 0);
        for l in text.lines() {
            n += 1;
            if n <= skip || l.is_empty() {
                continue;
            }
            // `#1767300000` is when the next one was entered.
            match l.strip_prefix('#').filter(|_| now != 0).and_then(|t| t.parse().ok()) {
                Some(t) => time = t,
                None => h.push(from_file(l, interactive), std::mem::replace(&mut time, now)),
            }
        }
        h.of_file = n;
        Ok(())
    }

    /// Write all of it to a file, or add the last `fresh` ones.
    pub fn write_history(&mut self, file: &str, add: bool) -> std::io::Result<()> {
        let (times, interactive) = (self.is_set("HISTTIMEFORMAT"), self.interactive);
        let path = qcore::resolve(&self.cwd, file);
        let mut h = self.sized();
        let from = if add { h.len() - h.fresh.min(h.len()) } else { 0 };
        let mut s = String::new();
        for i in from..h.len() {
            if times && h.time(i) != 0 {
                s.push_str(&format!("#{}\n", h.time(i)));
            }
            s.push_str(&to_file(&h[i], interactive));
            s.push('\n');
        }
        let mut f = std::fs::OpenOptions::new().create(true).write(true).append(add).truncate(!add).open(path)?;
        f.write_all(s.as_bytes())?;
        h.of_file = if add { h.of_file + h.fresh } else { h.len() };
        h.fresh = 0;
        Ok(())
    }

    /// `HISTFILESIZE=500`: no more lines than that stay in the file.
    pub(super) fn cut_history_file(&mut self) {
        let max = self.get("HISTFILESIZE").and_then(|v| v.trim().parse::<usize>().ok());
        let (Some(max), Some(f)) = (max, self.get("HISTFILE").filter(|f| !f.is_empty())) else { return };
        let p = qcore::resolve(&self.cwd, &f);
        let Ok(b) = std::fs::read(&p) else { return };
        let lines: Vec<&[u8]> = b.split_inclusive(|c| *c == b'\n').collect();
        if lines.len() > max {
            let _ = std::fs::write(&p, lines[lines.len() - max..].concat());
        }
    }

    /// At the end of a script that has its commands noted.
    pub(super) fn save_history(&mut self) {
        let (fresh, all) = {
            let h = self.history.lock().unwrap();
            (h.fresh, h.len())
        };
        if self.opts.history && !self.interactive && fresh > 0 {
            if let Some(f) = self.get("HISTFILE").filter(|f| !f.is_empty()) {
                // Added to the file, unless more was noted than is left of it.
                let add = super::builtins::shopt_on(self, "histappend") || fresh <= all;
                let _ = self.write_history(&f, add);
            }
        }
    }

    /// Put a line into the list, if $HISTCONTROL and $HISTIGNORE let it.
    pub fn note(&mut self, line: &str) -> bool {
        let control = self.get("HISTCONTROL").unwrap_or_default();
        let has = |w: &str| control.split(':').any(|c| c == w || c == "ignoreboth" && matches!(w, "ignorespace" | "ignoredups"));
        let ignore = self.get("HISTIGNORE").unwrap_or_default();
        let time = self.now();
        let flags = qcore::FnmatchFlags { extglob: self.opts.extglob, ..Default::default() };
        let mut h = self.sized();
        let last = h.last().cloned();
        if has("ignorespace") && line.starts_with([' ', '\t']) || has("ignoredups") && last.as_deref() == Some(line) {
            return false;
        }
        for p in split_patterns(&ignore) {
            // `&` is the entry before.
            let p = if p.contains('&') { p.replace("\\&", "\u{1}").replace('&', &last.as_deref().map(literal).unwrap_or_default()).replace('\u{1}', "&") } else { p };
            if qcore::glob::fnmatch(&p, line, flags) {
                return false;
            }
        }
        if has("erasedups") {
            while let Some(i) = h.iter().position(|l| l == line) {
                // (Counted as new all the same, as in bash: see save_history.)
                let fresh = h.fresh;
                h.remove(i..i + 1);
                h.fresh = fresh;
            }
        }
        h.push(line.to_string(), time);
        true
    }

    /// Note one more line of a command whose text so far is `before`.
    fn note_line(&mut self, cmd: &mut Command, before: &str, line: &str) {
        cmd.lines += 1;
        let text = line.trim_end_matches('\n');
        if cmd.lines == 1 {
            cmd.noted = !text.is_empty() && self.note(text);
            if text.is_empty() {
                cmd.lines = 0;
            }
            return;
        }
        let end = end_of(before);
        let only_comment = text.trim_start().starts_with('#');
        if !cmd.noted || end != End::Inside && (text.is_empty() || only_comment) {
            return;
        }
        let mut h = self.history.lock().unwrap();
        let fresh = h.fresh;
        let time = h.time(h.len().saturating_sub(1));
        let Some(mut entry) = h.pop() else { return };
        let heredoc = end == End::Inside && end_of(&format!("{before}\u{1}\n")) == End::Inside && !end_is_quote(before);
        if end != End::Inside && entry.ends_with('\\') && !entry.ends_with("\\\\") {
            // `a \` goes on: nothing between them.
            entry.pop();
        } else if heredoc && entry.ends_with('\n') {
        } else {
            entry.push_str(match end {
                End::Inside | End::Comment => "\n",
                End::Open => " ",
                End::Command if entry.ends_with('\n') => " ",
                End::Command => "; ",
            });
        }
        entry.push_str(text);
        if heredoc {
            entry.push('\n');
        }
        h.push(entry, time);
        h.fresh = fresh;
    }

    /// Run a script's text with its commands noted, until its end or `set +o history`: then
    /// the rest of it and the line that starts at are returned.
    pub(super) fn run_noted(&mut self, src: &str, line: u32) -> Option<(String, u32)> {
        let lines: Vec<&str> = src.split_inclusive('\n').collect();
        let (mut next, mut lost) = (0, 0);
        // What was read and hasn't run.
        let (mut text, mut at) = (String::new(), line);
        let mut cmd = Command::default();
        let mut subst = None;
        loop {
            let Some(l) = lines.get(next) else { break };
            next += 1;
            let mut l = l.to_string();
            if !l.ends_with('\n') {
                l.push('\n');
            }
            // In a string that goes on from the line before, `!!` counts if the quotes are double.
            let open = cmd.lines > 0 && end_of(&text) == End::Inside;
            let double = open && open_quote(&text) == Some('"');
            if self.opts.histexpand && l.contains(['!', '^']) && (!open || double) {
                let mut list = self.history.lock().unwrap().to_vec();
                // (`!!` is the command before this one, also in its second line.)
                if cmd.lines > 0 && cmd.noted {
                    list.pop();
                }
                let typed = l.trim_end_matches('\n');
                let quoted = if double { format!("\"{typed}") } else { String::new() };
                match histexp::expand(if double { &quoted } else { typed }, (self.opts.extglob, self.opts.posix), &[], &list, &mut subst) {
                    Ok(Expanded::Unchanged) => {}
                    Ok(Expanded::Line { text: new, print_only }) => {
                        let new = if double { new[1..].to_string() } else { new };
                        let _ = writeln!(self.stderr(), "{new}");
                        l = new + "\n";
                        if print_only {
                            self.note_line(&mut cmd, &text, &l);
                            l = "\n".into();
                        }
                    }
                    Err(e) => {
                        self.lineno = at + text.matches('\n').count() as u32;
                        self.error(e);
                        // The command it is in is gone, too. (bash doesn't count the line from then on.)
                        lost += 1;
                        at = line + next as u32 - lost;
                        (text, cmd) = (String::new(), Command::default());
                        continue;
                    }
                }
            }
            self.note_line(&mut cmd, &text, &l);
            text.push_str(&l);
            loop {
                let more = next < lines.len();
                let mut p = Parser::new(&text, at);
                if self.opts.expand_aliases {
                    p.set_aliases(Some(self.aliases.clone()));
                }
                p.posix = self.opts.posix;
                p.interactive = more;
                let node = p.parse_next();
                if more && (matches!(&node, Err(e) if e.incomplete) || p.at_eof() && text.ends_with("\\\n")) {
                    break;
                }
                self.warnings(&mut p);
                match node {
                    Ok(Some(node)) => {
                        (text, at) = (p.rest(), p.line);
                        self.history.lock().unwrap().own = cmd.noted;
                        self.commands += 1;
                        let stop = self.run_top(&node);
                        self.history.lock().unwrap().own = false;
                        if stop {
                            return None;
                        }
                        if text.trim().is_empty() {
                            (text, at, cmd) = (String::new(), line + next as u32 - lost, Command::default());
                            if !self.opts.history {
                                return Some((lines[next..].concat(), at));
                            }
                            break;
                        }
                    }
                    Ok(None) => {
                        (text, at, cmd) = (String::new(), line + next as u32 - lost, Command::default());
                        break;
                    }
                    Err(e) => {
                        self.lineno = e.line;
                        self.syntax_error(&e, &text, at);
                        self.status = if e.recover { 1 } else { 2 };
                        if !e.recover {
                            return None;
                        }
                        (text, at, cmd) = (String::new(), line + next as u32 - lost, Command::default());
                        break;
                    }
                }
            }
        }
        None
    }
}

/// The quote that is open at the end of `text`, if it is one.
fn open_quote(text: &str) -> Option<char> {
    let mut open = None;
    let mut it = text.chars();
    while let Some(c) = it.next() {
        match (open, c) {
            (Some('\''), '\'') => open = None,
            (Some('\''), _) => {}
            (_, '\\') => {
                it.next();
            }
            (Some('"'), '"') => open = None,
            (None, '\'' | '"') => open = Some(c),
            _ => {}
        }
    }
    open
}

/// Is it a quote or a `$(` that is open at the end of `text`, and not a here-document?
fn end_is_quote(text: &str) -> bool {
    // (Without the lines after the first one with a `<<` nothing else can be open.)
    let c: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            x if x.is_whitespace() || ";&|()<>".contains(x) => {
                if x == '<' && c.get(i + 1) == Some(&'<') && c.get(i + 2) != Some(&'<') {
                    return false;
                }
                i += 1;
            }
            _ => match word_end(&c, i) {
                Some(e) => i = e.max(i + 1),
                None => return true,
            },
        }
    }
    false
}

/// The patterns of $HISTIGNORE: `a:b*:c\:d`.
fn split_patterns(s: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut it = s.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => {
                let last = out.last_mut().unwrap();
                last.push(c);
                last.extend(it.next());
            }
            ':' => out.push(String::new()),
            c => out.last_mut().unwrap().push(c),
        }
    }
    out.retain(|p| !p.is_empty());
    out
}

/// Text as a pattern that matches only that.
fn literal(s: &str) -> String {
    s.chars().flat_map(|c| matches!(c, '*' | '?' | '[' | '\\').then_some('\\').into_iter().chain([c])).collect()
}

/// An entry as the history file of a terminal has it, in one line. (That of a script is
/// as bash writes it.)
pub fn to_file(e: &str, interactive: bool) -> String {
    if interactive { e.replace('\\', "\\\\").replace('\n', "\\n") } else { e.to_string() }
}

pub fn from_file(l: &str, interactive: bool) -> String {
    if interactive { l.replace("\\n", "\n").replace("\\\\", "\\") } else { l.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ends() {
        for (t, want) in [
            ("for i in 1 2; do", End::Open), ("for i in 1 2; do\n  echo $i", End::Command), ("if true", End::Command), ("if true\nthen", End::Open),
            ("echo \"a", End::Inside), ("case x in", End::Open), ("case x in\n x) echo x;;", End::Open), ("case x in\n y)", End::Open), ("case x in\n y)\n echo y", End::Command),
            ("case x in\n (y)", End::Open), ("case x in\n y) a;;\nesac", End::Command), ("f()", End::Open), ("f()\n{", End::Open), ("f() {\n echo f # comment", End::Comment), ("cat <<E", End::Inside),
            ("cat <<E\n1", End::Inside), ("cat <<E; echo\n1\nE", End::Command), ("echo a &&", End::Open), ("echo b |", End::Open), ("(", End::Open), ("(\necho sub", End::Command),
            ("x=(1", End::Open), ("x=(1\n2", End::Open), ("echo $(", End::Inside), ("[[ a == a &&", End::Open), ("for x", End::Open), ("for x\nin 1", End::Command),
            ("{ echo a; }", End::Command), ("while (a; b)", End::Command), ("a 2>&1", End::Command), ("echo ${x#a", End::Inside), ("((a", End::Inside),
        ] {
            assert_eq!(end_of(&format!("{t}\n")), want, "{t:?}");
        }
    }
}
