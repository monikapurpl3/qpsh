//! The interactive read-eval loop: prompt, line editing, history, job
//! notifications, completion.

use crate::highlight;
use crate::lineedit::{Completer, Editor, ReadResult};
use crate::osc::Osc;
use crate::shell::exec::{global, Ctl, Shell};
use crate::shell::parser::Parser;
use crate::shell::histexp::Expanded;
use crate::shell::lookup;
use std::io::Write;
use std::path::{Path, PathBuf};

const DEFAULT_PS1: &str = "\\[\\e[1;32m\\]\\u@\\h\\[\\e[0m\\] \\[\\e[1;34m\\]\\w\\[\\e[0;36m\\]\\G\\[\\e[0m\\]\\n\\$ ";

/// What an interactive shell has before its first command.
pub fn prepare(sh: &mut Shell, norc: bool, rcfile: Option<String>) {
    sh.interactive = true;
    sh.opts.expand_aliases = true;
    sh.opts.monitor = true;
    sh.opts.histexpand = true;
    if sh.get("PS1").is_none() {
        let _ = sh.set("PS1", DEFAULT_PS1);
    }
    let home = sh.get("HOME").unwrap_or_default();
    if sh.get("HISTFILE").is_none() && !home.is_empty() {
        let _ = sh.set("HISTFILE", format!("{home}/.qpsh_history"));
    }
    if !norc {
        let rc = rcfile.or_else(|| sh.get("QPSHRC")).unwrap_or_else(|| format!("{home}/.qpshrc"));
        let p = qcore::resolve(&sh.cwd, &rc);
        if p.is_file() {
            crate::source_file(sh, &p);
        }
    }
    if sh.opts.rbash {
        sh.restrict();
    }
    sh.opts.history = true;
    sh.opts.emacs = !sh.opts.vi;
}

pub fn run(sh: &mut Shell, toplevel: bool, norc: bool, rcfile: Option<String>) -> i32 {
    let _ = toplevel;
    prepare(sh, norc, rcfile);
    let mut ed = match Editor::new() {
        Some(e) => e,
        None => return run_dumb(sh),
    };
    let mut osc = Osc::new(ed.enable_vt());
    let old_title = crate::sys::title();
    let st = run_console(sh, &mut ed, &mut osc);
    if let (true, Some(t)) = (osc.titled(), old_title) {
        crate::sys::set_title(&t);
    }
    st
}

/// The prompt at a console, until the shell ends.
fn run_console(sh: &mut Shell, ed: &mut Editor, osc: &mut Osc) -> i32 {
    let histfile = sh.get("HISTFILE").filter(|s| !s.is_empty()).map(PathBuf::from);
    if let Some(h) = &histfile {
        ed.history = load_history(h);
        sh.history.lock().unwrap().set(ed.history.clone());
    }
    let mut last_subst: Option<(String, String)> = None;
    let mut last_status_line = 0u64;
    loop {
        report_jobs(sh);
        // Before the user's own code, whose title is then the one that stays.
        ed.before = osc.before_prompt(sh);
        if let Some(pc) = sh.get("PROMPT_COMMAND").filter(|s| !s.is_empty()) {
            let st = sh.status;
            ed.flush();
            let _ = sh.eval_string(&pc);
            sh.status = st;
        }
        let ps1 = sh.get("PS1").unwrap_or_else(|| "$ ".into());
        let prompt = expand_prompt(sh, &ps1);
        let prompt = osc.prompt(sh, prompt);
        qcore::signals::clear_console();
        let mut src = String::new();
        let mut first = true;
        let colors = if sh.get("NO_COLOR").is_some_and(|v| !v.is_empty()) || sh.get("TERM").as_deref() == Some("dumb") { None } else { highlight::Colors::new(&sh.get("QPSH_HIGHLIGHT").unwrap_or_default()) };
        let programs = colors.as_ref().map(|_| highlight::Programs::of(&sh.get("PATH").unwrap_or_default()));
        let mut heredocs = Vec::new();
        let complete = loop {
            let p = if first { prompt.clone() } else { expand_prompt(sh, &sh.get("PS2").unwrap_or_else(|| "> ".into())) };
            ed.colors = colors.clone().map(|c| {
                let mut open = highlight::State::default();
                if !first {
                    let before: Vec<char> = src.chars().chain(['\n']).collect();
                    highlight::scan(&mut open, &before, None, &mut |_| None, &mut Vec::new());
                }
                (c, open)
            });
            let r = {
                let mut comp = ShellCompleter { sh, nospace: false, programs: programs.as_ref() };
                ed.read_line(&p, &mut comp)
            };
            match r {
                Ok(ReadResult::Line(l)) => {
                    if !first {
                        src.push('\n');
                    }
                    src.push_str(&l);
                    first = false;
                    let mut parser = Parser::new(&src, 1);
                    parser.interactive = true;
                    match parser.parse_program() {
                        Err(e) if e.incomplete => continue,
                        _ => {
                            heredocs = parser.heredocs;
                            break Some(src);
                        }
                    }
                }
                Ok(ReadResult::Interrupted) => {
                    sh.status = 130;
                    break None;
                }
                Ok(ReadResult::Eof) => {
                    if !first {
                        // EOF inside an incomplete command: discard it.
                        break None;
                    }
                    if sh.opts.ignoreeof {
                        let _ = writeln!(sh.stderr(), "Use \"exit\" to leave the shell.");
                        break None;
                    }
                    let _ = writeln!(sh.stderr(), "exit");
                    sh.run_exit_trap();
                    return sh.status;
                }
                Err(_) => {
                    // Console gone.
                    sh.run_exit_trap();
                    return sh.status;
                }
            }
        };
        let Some(mut src) = complete else { continue };
        if src.trim().is_empty() {
            continue;
        }
        if sh.opts.histexpand {
            let hist = sh.history.lock().unwrap().to_vec();
            match crate::shell::histexp::expand(&src, (sh.opts.extglob, sh.opts.posix), &heredocs, &hist, &mut last_subst) {
                Ok(Expanded::Unchanged) => {}
                Ok(Expanded::Line { text, print_only }) => {
                    // bash shows the expanded command before running it.
                    let _ = writeln!(sh.stdout(), "{text}");
                    if print_only {
                        add_history(sh, ed, histfile.as_deref(), &text);
                        continue;
                    }
                    src = text;
                }
                Err(e) => {
                    let _ = writeln!(sh.stderr(), "qpsh: {e}");
                    sh.status = 1;
                    continue;
                }
            }
        }
        add_history(sh, ed, histfile.as_deref(), &src);
        // (The history has it as it was typed. Another look for heredocs, which
        // an event from it can have moved.)
        if src.contains('\\') || src.contains("$env:") {
            let mut parser = Parser::new(&src, 1);
            let _ = parser.parse_program();
            let spelled = |n: &str| sh.vars.keys().find(|k| k.eq_ignore_ascii_case(n)).cloned().unwrap_or(n.into());
            let env = sh.is_set("env");
            if let Some(s) = crate::typed::from_windows(&src, &parser.heredocs, &sh.cwd, spelled).filter(|_| !env) {
                src = s;
            }
        }
        ed.before = osc.before_command(sh, &src);
        if let Some(ps0) = sh.get("PS0").filter(|s| !s.is_empty()) {
            ed.before.push_str(&expand_prompt(sh, &ps0));
        }
        ed.flush();
        qcore::signals::clear_console();
        let t0 = std::time::Instant::now();
        let mut r = sh.eval_contained(&src);
        sh.history.lock().unwrap().own = false;
        // Ctrl-C during the last command, which ended without saying so
        // (`cat` at the console sees the end of its input).
        if r.is_ok() && qcore::interrupted() {
            r = sh.check_interrupt().and(r);
        }
        crate::shell::exec::flush_pending_io();
        sync_history(sh, ed, histfile.as_deref());
        match r {
            Ok(s) => sh.status = s,
            Err(Ctl::Exit(s)) => {
                sh.status = s;
                sh.run_exit_trap();
                return sh.status;
            }
            Err(Ctl::Interrupt) => {
                let _ = writeln!(sh.stderr());
                sh.status = 130;
            }
            Err(Ctl::Error(s)) | Err(Ctl::CmdFail(s)) | Err(Ctl::Return(s)) => sh.status = s,
            Err(_) => {}
        }
        qcore::signals::clear_console();
        // Long-running commands: ring the bell? No — just remember timing for $QPSH_LAST_MS.
        let ms = t0.elapsed().as_millis() as u64;
        if ms != last_status_line {
            let _ = sh.set("QPSH_LAST_MS", ms.to_string());
            last_status_line = ms;
        }
    }
}

/// No console (e.g. `qpsh -i` with redirected stderr): plain line reading.
fn run_dumb(sh: &mut Shell) -> i32 {
    if let Some(f) = sh.get("HISTFILE").filter(|f| !f.is_empty()) {
        let _ = sh.read_history(&f, 0);
        sh.history.lock().unwrap().fresh = 0;
    }
    let mut last_subst = None;
    let mut src = String::new();
    let st = loop {
        report_jobs(sh);
        if let Some(pc) = sh.get("PROMPT_COMMAND").filter(|s| src.is_empty() && !s.is_empty()) {
            let st = sh.status;
            let _ = sh.eval_string(&pc);
            sh.status = st;
        }
        let ps = sh.get(if src.is_empty() { "PS1" } else { "PS2" }).unwrap_or_default();
        let p = prompt_value(sh, &ps);
        let _ = write!(sh.stderr(), "{p}");
        let line = match crate::shell::io::read_record(sh.fds.get(0), b'\n') {
            Ok(Some(l)) => qcore::bytes::text(l).trim_end_matches(['\n', '\r']).to_string(),
            _ => {
                let _ = writeln!(sh.stderr(), "exit");
                break sh.status;
            }
        };
        if !src.is_empty() {
            src.push('\n');
        }
        src.push_str(&line);
        let mut parser = Parser::new(&src, 1);
        parser.interactive = true;
        if matches!(parser.parse_program(), Err(e) if e.incomplete) {
            continue;
        }
        let mut s = std::mem::take(&mut src);
        if s.trim().is_empty() {
            continue;
        }
        if sh.opts.histexpand {
            let hist = sh.history.lock().unwrap().to_vec();
            match crate::shell::histexp::expand(&s, (sh.opts.extglob, sh.opts.posix), &parser.heredocs, &hist, &mut last_subst) {
                Ok(Expanded::Unchanged) => {}
                Ok(Expanded::Line { text, print_only }) => {
                    let _ = writeln!(sh.stderr(), "{text}");
                    if print_only {
                        sh.note(&text);
                        continue;
                    }
                    s = text;
                }
                Err(e) => {
                    let _ = writeln!(sh.stderr(), "{}: {e}", sh.arg0);
                    sh.status = 1;
                    continue;
                }
            }
        }
        if sh.opts.history {
            let own = sh.note(&s);
            sh.history.lock().unwrap().own = own;
        }
        sh.commands += 1;
        let r = sh.eval_contained(&s);
        sh.history.lock().unwrap().own = false;
        match r {
            Ok(st) => sh.status = st,
            Err(Ctl::Exit(st)) => break st,
            Err(Ctl::Error(s) | Ctl::CmdFail(s)) => sh.status = s,
            Err(_) => {}
        }
    };
    sh.status = st;
    sh.run_exit_trap();
    if sh.opts.history && sh.history.lock().unwrap().fresh > 0 {
        if let Some(f) = sh.get("HISTFILE").filter(|f| !f.is_empty()) {
            let _ = sh.write_history(&f, true);
        }
    }
    sh.status
}

fn report_jobs(sh: &mut Shell) {
    let mut jobs = global().jobs.lock().unwrap();
    let mut out = String::new();
    for j in jobs.iter_mut() {
        if let Some(st) = j.poll() {
            if !j.reported {
                j.reported = true;
                let what = if st == 0 { "Done".to_string() } else { format!("Exit {st}") };
                out.push_str(&format!("[{}]+  {:<24}{}\n", j.id, what, j.cmd));
            }
        }
    }
    jobs.retain(|j| !j.reported);
    drop(jobs);
    if !out.is_empty() {
        let _ = write!(sh.stderr(), "{out}");
    }
}

// ------------------------------------------------------------ history

fn load_history(p: &Path) -> Vec<String> {
    let Ok(b) = std::fs::read(p) else { return Vec::new() };
    let s = String::from_utf8_lossy(&b);
    let mut v: Vec<String> = Vec::new();
    // Multi-line entries are stored with a trailing backslash-newline
    // replaced by "\n" escapes: one entry per line.
    for l in s.lines() {
        if l.is_empty() {
            continue;
        }
        v.push(l.replace("\\n", "\n").replace("\\\\", "\\"));
    }
    if v.len() > 20000 {
        v.drain(..v.len() - 10000);
        let mut out = String::new();
        for e in &v {
            out.push_str(&escape_hist(e));
            out.push('\n');
        }
        let _ = std::fs::write(p, out);
    }
    v
}

/// `fc`, `history -c/-d/-s` change the shared list: bring the editor's
/// copy (and the history file, for added entries) up to date.
fn sync_history(sh: &Shell, ed: &mut Editor, file: Option<&Path>) {
    let g = sh.history.lock().unwrap();
    if g[..] == ed.history[..] {
        return;
    }
    let added: Vec<String> = if g.len() > ed.history.len() && g[..ed.history.len()] == ed.history[..] { g[ed.history.len()..].to_vec() } else { Vec::new() };
    ed.history = g.to_vec();
    drop(g);
    if let Some(f) = file {
        if let Ok(mut fh) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
            for l in added {
                let _ = writeln!(fh, "{}", escape_hist(&l));
            }
        }
    }
}

fn escape_hist(e: &str) -> String {
    e.replace('\\', "\\\\").replace('\n', "\\n")
}

fn add_history(sh: &Shell, ed: &mut Editor, file: Option<&Path>, line: &str) {
    if !sh.opts.history || line.starts_with(' ') || ed.history.last().is_some_and(|l| l == line) {
        return;
    }
    ed.history.push(line.to_string());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut h = sh.history.lock().unwrap();
    h.push(line.to_string(), now);
    // (`fc` and `history -s` are about the lines before the one that runs.)
    h.own = true;
    drop(h);
    if let Some(f) = file {
        if let Ok(mut fh) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
            let _ = writeln!(fh, "{}", escape_hist(line));
        }
    }
}

// ------------------------------------------------------------ prompt

fn git_branch(cwd: &Path) -> Option<String> {
    let mut d = Some(cwd);
    while let Some(dir) = d {
        let g = dir.join(".git");
        if g.is_dir() {
            let head = std::fs::read_to_string(g.join("HEAD")).ok()?;
            let head = head.trim();
            return Some(match head.strip_prefix("ref: refs/heads/") {
                Some(b) => b.to_string(),
                None => head.chars().take(7).collect(),
            });
        }
        if g.is_file() {
            // Worktree: "gitdir: path"
            let s = std::fs::read_to_string(&g).ok()?;
            let gd = s.trim().strip_prefix("gitdir: ")?;
            let gd = qcore::resolve(dir, gd);
            let head = std::fs::read_to_string(gd.join("HEAD")).ok()?;
            let head = head.trim();
            return Some(match head.strip_prefix("ref: refs/heads/") {
                Some(b) => b.to_string(),
                None => head.chars().take(7).collect(),
            });
        }
        d = dir.parent();
    }
    None
}

/// Text for a prompt that comes from elsewhere (a folder's or branch's
/// name). A NUL keeps `$` and backquotes in it from being expanded, or
/// entering a folder named `$(command)` would run it; control characters
/// would reach the terminal as sequences.
fn literal(out: &mut String, s: &str, vars: bool) {
    for c in s.chars().filter(|c| !c.is_control()) {
        if vars && matches!(c, '$' | '`' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
}

/// Expand bash prompt escapes, then parameters/command substitution.
pub fn expand_prompt(sh: &mut Shell, ps: &str) -> String {
    let mut out = String::new();
    let vars = sh.vars.get("\u{1}shopt_promptvars").and_then(|v| v.value.as_ref()).and_then(|v| v.scalar()) != Some("0");
    let cwd = qcore::display_path(&sh.cwd);
    let home = sh.get("HOME").unwrap_or_default();
    let tilde_cwd = if !home.is_empty() && (cwd.eq_ignore_ascii_case(&home) || cwd.to_ascii_lowercase().starts_with(&(home.to_ascii_lowercase() + "/"))) {
        format!("~{}", &cwd[home.len()..])
    } else {
        cwd.clone()
    };
    // PROMPT_DIRTRIM=2: only the last two folders.
    let tilde_cwd = match sh.get("PROMPT_DIRTRIM").and_then(|n| n.trim().parse::<usize>().ok()).filter(|n| *n > 0) {
        Some(n) => {
            let (top, rest) = tilde_cwd.split_once('/').unwrap_or((&tilde_cwd, ""));
            let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
            if parts.len() > n { format!("{}.../{}", if top == "~" { "~/" } else { "" }, parts[parts.len() - n..].join("/")) } else { tilde_cwd }
        }
        None => tilde_cwd,
    };
    let mut it = ps.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let Some(e) = it.next() else {
            out.push('\\');
            break;
        };
        match e {
            'u' => literal(&mut out, &global().user, vars),
            'h' => literal(&mut out, global().host.split('.').next().unwrap_or(""), vars),
            'H' => literal(&mut out, &global().host, vars),
            'w' => literal(&mut out, &tilde_cwd, vars),
            'W' => {
                if tilde_cwd == "~" {
                    out.push('~');
                } else {
                    let t = cwd.trim_end_matches('/');
                    literal(&mut out, t.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(&cwd), vars);
                }
            }
            '$' => literal(&mut out, "$", vars),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            'a' => out.push('\x07'),
            'e' | 'E' => out.push('\x1b'),
            '[' => out.push('\x01'),
            ']' => out.push('\x02'),
            '\\' => out.push('\\'),
            's' => {
                let name = if sh.interactive { sh.arg0.as_str() } else if sh.is_bash { "bash" } else { "qpsh" };
                literal(&mut out, name.rsplit(['/', '\\']).next().unwrap_or("qpsh").trim_end_matches(".exe"), vars)
            }
            // (Of the bash that $BASH_VERSION speaks of.)
            'v' | 'V' => {
                let v = sh.get_str("BASH_VERSION");
                let v: Vec<&str> = v.split(['.', '(']).take(if e == 'v' { 2 } else { 3 }).collect();
                out.push_str(&v.join("."));
            }
            'l' => out.push_str("tty"),
            '#' => out.push_str(&sh.commands.to_string()),
            'j' => out.push_str(&global().jobs.lock().unwrap().len().to_string()),
            // (A script's line is in the history already.)
            '!' => {
                let h = sh.history.lock().unwrap();
                let n = h.len() + sh.interactive as usize;
                out.push_str(&(if n == 0 { 1 } else { h.number(n - 1) }).to_string());
            }
            '?' => out.push_str(&sh.status.to_string()),
            'G' => {
                if let Some(b) = git_branch(&sh.cwd) {
                    literal(&mut out, &format!(" ({b})"), vars);
                }
            }
            't' | 'T' | '@' | 'A' | 'd' | 'D' => {
                let format = match e {
                    't' => "%H:%M:%S".to_string(),
                    'T' => "%I:%M:%S".to_string(),
                    '@' => "%I:%M %p".to_string(),
                    'A' => "%H:%M".to_string(),
                    'd' => "%a %b %d".to_string(),
                    // \D{%H:%M}
                    _ if it.next_if_eq(&'{').is_some() => {
                        let f: String = it.by_ref().take_while(|c| *c != '}').collect();
                        if f.is_empty() { "%X".to_string() } else { f }
                    }
                    _ => {
                        out.push_str("\\D");
                        continue;
                    }
                };
                literal(&mut out, &time_text(sh, &format), vars);
            }
            '0'..='7' => {
                let mut v = e.to_digit(8).unwrap();
                for _ in 0..2 {
                    match it.peek().and_then(|c| c.to_digit(8)) {
                        Some(d) => {
                            v = v * 8 + d;
                            it.next();
                        }
                        None => break,
                    }
                }
                let b = (v & 0xff) as u8;
                out.push(if b >= 0x80 { qcore::bytes::of_byte(b) } else { b as char });
            }
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    let out = qcore::bytes::joined(out);
    // Parameter expansion and command substitution, as in "...".
    if vars && out.contains(['$', '`', '\\']) {
        if let Ok(w) = Parser::text_word(&out, 1) {
            let st = sh.status;
            let r = sh.expand_word_str(&w);
            sh.status = st;
            if let Ok(s) = r {
                return s;
            }
        }
    }
    out
}

/// `${x@P}`: the same without the marks around what has no width.
pub fn prompt_value(sh: &mut Shell, text: &str) -> String {
    let mut s = expand_prompt(sh, text);
    s.retain(|c| !matches!(c, '\x01' | '\x02'));
    s
}

/// The time now, as strftime writes it.
fn time_text(sh: &mut Shell, format: &str) -> String {
    let env = sh.env_pairs().to_vec();
    let zone = qutils::time::zone_from_env(&env);
    qutils::time::strftime(format, &qutils::time::to_tm(qutils::time::now().0, 0, &zone))
}

// ------------------------------------------------------------ completion

struct ShellCompleter<'a> {
    sh: &'a mut Shell,
    nospace: bool,
    programs: Option<&'a highlight::Programs>,
}

impl ShellCompleter<'_> {
    /// `complete` specs: the command's own, `-D`, or `-E`/`-I` in
    /// command position. None when no spec applies (or it fell back to
    /// default completion).
    fn programmable(&mut self, line: &str, word_start: usize, word: &str, first: bool) -> Option<Vec<String>> {
        use crate::shell::complete::{self as c, Context};
        let sh = &mut *self.sh;
        if sh.compspecs.is_empty() {
            return None;
        }
        let before = &line[..word_start];
        let all = crate::shell::histexp::words(before);
        let start = all.iter().rposition(|w| matches!(w.as_str(), "|" | "||" | "&&" | ";" | "&" | "(" | "|&" | ";;")).map(|i| i + 1).unwrap_or(0);
        let mut cmd_words: Vec<String> = all[start..].to_vec();
        while cmd_words.first().is_some_and(|w| w.split_once('=').is_some_and(|(n, _)| crate::shell::parser::is_name(n))) {
            cmd_words.remove(0);
        }
        let raw = unescape_word(word);
        let mut spec = if first || cmd_words.is_empty() {
            let key = if line.trim().is_empty() { c::EMPTY_SPEC } else { c::INITIAL_SPEC };
            sh.compspecs.get(key).cloned()?
        } else {
            c::lookup(&sh.compspecs, &cmd_words[0])?
        };
        let cmd = cmd_words.first().cloned().unwrap_or_default();
        let mut words = cmd_words;
        words.push(word.to_string());
        let ctx = Context { cmd, cword: words.len() - 1, words, line: line.to_string(), point: line[..word_start].chars().count() + word.chars().count() };
        let (mut v, mut opts) = c::generate(sh, &spec, &raw, &ctx);
        // A function returning 124 loaded a new spec: try once more.
        if v.is_empty() && opts & c::O_RETRY != 0 {
            if let Some(s2) = c::lookup(&sh.compspecs, &ctx.cmd).filter(|s| *s != spec) {
                spec = s2;
                (v, opts) = c::generate(sh, &spec, &raw, &ctx);
            }
        }
        if v.is_empty() && opts & c::O_DIRNAMES != 0 {
            v = c::action(sh, "directory", &raw);
            opts |= c::O_FILENAMES;
        }
        if v.is_empty() {
            if opts & (c::O_DEFAULT | c::O_BASHDEFAULT) != 0 {
                return None;
            }
            return Some(Vec::new());
        }
        self.nospace = opts & c::O_NOSPACE != 0;
        if opts & c::O_NOSORT == 0 {
            v.sort();
        }
        v.dedup();
        if opts & c::O_FILENAMES != 0 {
            v = v
                .into_iter()
                .map(|m| {
                    let dir = qcore::resolve(&sh.cwd, &m).is_dir();
                    let mut s = if opts & c::O_NOQUOTE != 0 { m } else { escape_word(&m) };
                    if dir && !s.ends_with('/') {
                        s.push('/');
                    }
                    s
                })
                .collect();
        }
        Some(v)
    }
}

fn escape_word(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        if " \t\n'\"\\$`&|;()<>*?[]{}!#".contains(c) {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

fn unescape_word(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut esc = false;
    let mut sq = false;
    let mut dq = false;
    for c in s.chars() {
        if esc {
            o.push(c);
            esc = false;
        } else if sq {
            if c == '\'' { sq = false } else { o.push(c) }
        } else if c == '\\' {
            esc = true;
        } else if c == '\'' && !dq {
            sq = true;
        } else if c == '"' {
            dq = !dq;
        } else {
            o.push(c);
        }
    }
    o
}

fn starts_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

impl Completer for ShellCompleter<'_> {
    fn no_space(&self) -> bool {
        self.nospace
    }

    fn known(&self, name: &str) -> Option<bool> {
        use crate::shell::builtins;
        let sh = &*self.sh;
        if builtins::special(name).is_some() || builtins::regular(name).is_some() || crate::applets::find(name).is_some() || sh.aliases.contains_key(name) || sh.funcs.contains_key(name) {
            return Some(true);
        }
        match self.programs?.has(name) {
            // cl, clang and others that qpsh finds when they're needed.
            Some(false) if crate::envimport::may_find(name) => None,
            known => known,
        }
    }

    fn complete(&mut self, line: &str, word_start: usize, word: &str, first: bool) -> Vec<String> {
        self.nospace = false;
        if let Some(v) = self.programmable(line, word_start, word, first) {
            return v;
        }
        let sh = &mut *self.sh;
        // Variables.
        if let Some(v) = word.strip_prefix("${").or_else(|| word.strip_prefix('$')) {
            let brace = word.starts_with("${");
            let mut c: Vec<String> = sh
                .vars
                .keys()
                .filter(|k| k.starts_with(v) && crate::shell::parser::is_name(k))
                .map(|k| if brace { format!("${{{k}}}") } else { format!("${k}") })
                .collect();
            c.sort();
            return c;
        }
        let raw = unescape_word(word);
        if first && !raw.contains('/') && !raw.contains('\\') && !raw.starts_with('~') {
            let mut c: Vec<String> = Vec::new();
            for n in crate::shell::builtins::BUILTIN_NAMES {
                if n.starts_with(&raw) {
                    c.push(n.to_string());
                }
            }
            for n in crate::applets::names() {
                if n.starts_with(&raw) {
                    c.push(n.to_string());
                }
            }
            for k in sh.funcs.keys().chain(sh.aliases.keys()) {
                if k.starts_with(&raw) {
                    c.push(k.clone());
                }
            }
            for kw in ["if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac", "function", "select", "time"] {
                if kw.starts_with(&raw) {
                    c.push(kw.to_string());
                }
            }
            for n in lookup::path_commands(sh) {
                if starts_ci(&n, &raw) {
                    c.push(n);
                }
            }
            c.sort_unstable_by_key(|a| a.to_ascii_lowercase());
            c.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
            let c: Vec<String> = c.into_iter().map(|s| escape_word(&s)).collect();
            if !c.is_empty() {
                return c;
            }
        }
        // Files. Only directories after cd/pushd.
        let cmd = line[..word_start].split_whitespace().next().unwrap_or("");
        let dirs_only = matches!(cmd, "cd" | "pushd" | "rmdir") && line[..word_start].split_whitespace().count() <= 1;
        let (typed_dir, prefix) = match raw.rfind(['/', '\\']) {
            Some(i) => (raw[..=i].to_string(), raw[i + 1..].to_string()),
            None => (String::new(), raw.clone()),
        };
        let real_dir = if let Some(rest) = typed_dir.strip_prefix('~') {
            format!("{}{}", sh.get("HOME").unwrap_or_default(), rest)
        } else if typed_dir.is_empty() {
            ".".into()
        } else {
            typed_dir.clone()
        };
        let dir = qcore::resolve(&sh.cwd, &real_dir);
        let Ok(rd) = std::fs::read_dir(&dir) else { return Vec::new() };
        let mut c: Vec<String> = Vec::new();
        let show_hidden = prefix.starts_with('.');
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if !starts_ci(&n, &prefix) || (n.starts_with('.') && !show_hidden) {
                continue;
            }
            let is_dir = e.file_type().map(|t| t.is_dir() || (t.is_symlink() && e.path().is_dir())).unwrap_or(false);
            if dirs_only && !is_dir {
                continue;
            }
            let mut s = escape_word(&typed_dir);
            s.push_str(&escape_word(&n));
            if is_dir {
                s.push('/');
            }
            c.push(s);
        }
        c.sort_unstable_by_key(|a| a.to_ascii_lowercase());
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a folder or branch is called is never run or expanded.
    #[test]
    fn prompts() {
        let root = std::env::temp_dir().join(format!("qpsh-prompt-{}", std::process::id()));
        let d = root.join("$(echo RAN) `echo RAN` $HOME 'q'");
        std::fs::create_dir_all(d.join(".git")).unwrap();
        std::fs::write(d.join(".git/HEAD"), "ref: refs/heads/$(echo RAN)`echo RAN`\x1b]2;title\x07\"\\\n").unwrap();
        let mut sh = Shell::new();
        sh.eval_string("x='two  words' HOME=C:/none").unwrap();
        sh.cwd = d.clone();
        let name = "$(echo RAN) `echo RAN` $HOME 'q'";
        assert_eq!(expand_prompt(&mut sh, "\\W|"), format!("{name}|"));
        let git = " ($(echo RAN)`echo RAN`]2;title\"\\)";
        assert_eq!(expand_prompt(&mut sh, "$x \\W\\G $(echo ran)\\$ "), format!("two  words {name}{git} ran$ "));
        assert_eq!(expand_prompt(&mut sh, "`echo ran` \\w"), format!("ran {}", qcore::display_path(&d)));
        assert_eq!(expand_prompt(&mut sh, "\\\\ \"$x\" \\[\\e[1m\\]\\$x"), "\\ \"two  words\" \x01\x1b[1m\x02$x");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn programmable_completion() {
        let mut sh = Shell::new();
        sh.eval_string("_svc() { COMPREPLY=( $(compgen -W 'start stop status' -- \"$2\") ); [ \"$3\" = svc ] || COMPREPLY=(); }; complete -F _svc svc").unwrap();
        sh.eval_string("_t() { compopt -o nospace; COMPREPLY=(--prefix= --enable-x); }; complete -F _t tool").unwrap();
        sh.eval_string("complete -W 'debug release' -o nospace build").unwrap();
        let mut c = ShellCompleter { sh: &mut sh, nospace: false, programs: None };
        assert_eq!(c.complete("svc st", 4, "st", false), ["start", "status", "stop"]);
        assert!(!c.no_space());
        assert_eq!(c.complete("FOO=1 svc sta", 10, "sta", false), ["start", "status"]);
        assert_eq!(c.complete("echo x | svc s", 13, "s", false), ["start", "status", "stop"]);
        // Words after the first argument: the function sees $3 != svc.
        assert!(c.complete("svc start s", 10, "s", false).is_empty());
        assert_eq!(c.complete("tool --", 5, "--", false), ["--enable-x", "--prefix="]);
        assert!(c.no_space());
        assert_eq!(c.complete("build d", 6, "d", false), ["debug"]);
        assert!(c.no_space());
        // The COMP_ variables do not leak.
        assert!(c.sh.get("COMP_WORDS").is_none() && c.sh.get("COMPREPLY").is_none());
    }
}
