//! Word expansion: brace, tilde, parameter, command substitution,
//! arithmetic, field splitting, pathname expansion, quote removal.

use super::ast::*;
use super::exec::{Ctl, Ref, Shell};
use super::vars::{Value, Var};
use std::sync::Arc;

/// A field under construction. `pat` mirrors `s` with quoted glob
/// characters backslash-escaped, so it can be used as a glob pattern.
#[derive(Default, Clone)]
struct FieldBuf {
    s: String,
    pat: String,
    glob: bool,
    keep: bool,
    /// Escape everything quoted in `pat`, for `set -x` to show.
    escape: bool,
}

impl FieldBuf {
    fn push_quoted(&mut self, t: &str) {
        self.s.push_str(t);
        if self.escape {
            self.pat.extend(t.chars().flat_map(|c| ['\\', c]));
            self.keep = true;
            return;
        }
        // Quoted text is literal in patterns, extended groups included.
        const SPECIAL: &[u8; 11] = b"*?[]\\()|@+!";
        let mut rest = t;
        if qcore::glob::has_any(t, SPECIAL) {
            while let Some(i) = rest.bytes().position(|c| SPECIAL.contains(&c)) {
                self.pat.push_str(&rest[..i]);
                self.pat.push('\\');
                self.pat.push_str(&rest[i..=i]);
                rest = &rest[i + 1..];
            }
        }
        self.pat.push_str(rest);
        self.keep = true;
    }
    fn push_unquoted(&mut self, t: &str) {
        self.s.push_str(t);
        self.pat.push_str(t);
        if !self.glob && qcore::glob::has_any(t, b"*?[") {
            self.glob = true;
        }
        if !t.is_empty() {
            self.keep = true;
        }
    }
}

struct Exp {
    fields: Vec<FieldBuf>,
    cur: FieldBuf,
    /// Field splitting enabled (normal words, not assignments).
    split: bool,
}

impl Exp {
    fn new(split: bool) -> Exp {
        Exp { fields: Vec::new(), cur: FieldBuf::default(), split }
    }
    fn finish_field(&mut self) {
        let f = std::mem::take(&mut self.cur);
        self.fields.push(f);
    }
    /// Add an unquoted expansion result, splitting on IFS.
    fn push_split(&mut self, text: &str, ifs: &str) {
        if !self.split || ifs.is_empty() {
            self.cur.push_unquoted(text);
            return;
        }
        let none = if ifs == " \t\n" { !qcore::glob::has_any(text, b" \t\n") } else { ifs.is_ascii() && !text.bytes().any(|c| ifs.as_bytes().contains(&c)) };
        // `$PATH:/usr/bin`, as configure scripts write it, joined a Unix list to one of
        // Windows with `;`. A second `:/` can't be part of a path with a drive.
        let windows_list = ifs == ";" && text.contains(":/");
        if none {
            self.cur.push_unquoted(text);
            return;
        }
        let mut joined = false;
        let is_ws = |c: char| (c == ' ' || c == '\t' || c == '\n') && ifs.contains(c);
        let is_other = |c: char| ifs.contains(c) && !(c == ' ' || c == '\t' || c == '\n');
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        // Leading IFS whitespace separates from preceding text.
        if i < chars.len() && is_ws(chars[i]) {
            while i < chars.len() && is_ws(chars[i]) {
                i += 1;
            }
            if self.cur.keep {
                self.finish_field();
            }
        }
        let mut piece = String::new();
        while i < chars.len() {
            let c = chars[i];
            // A drive's colon (C:/x, D:\y) doesn't split a field: with
            // IFS=: a list of Windows paths splits into the paths.
            if c == ':' && piece.len() == 1 && piece.as_bytes()[0].is_ascii_alphabetic() && self.cur.s.is_empty() && matches!(chars.get(i + 1), Some('/') | Some('\\')) {
                piece.push(c);
                i += 1;
                continue;
            }
            let p = piece.as_bytes();
            joined = c != ';' && (joined || windows_list && c == ':' && chars.get(i + 1) == Some(&'/') && self.cur.s.is_empty() && p.len() > 2 && p[0].is_ascii_alphabetic() && p[1] == b':');
            if is_other(c) || joined && c == ':' && chars.get(i + 1) == Some(&'/') {
                self.cur.push_unquoted(&piece);
                piece.clear();
                self.cur.keep = true;
                self.finish_field();
                i += 1;
                while i < chars.len() && is_ws(chars[i]) {
                    i += 1;
                }
                continue;
            }
            if is_ws(c) {
                while i < chars.len() && is_ws(chars[i]) {
                    i += 1;
                }
                if i < chars.len() && is_other(chars[i]) {
                    continue; // ws + other = one separator
                }
                self.cur.push_unquoted(&piece);
                piece.clear();
                if self.cur.keep {
                    self.finish_field();
                }
                continue;
            }
            piece.push(c);
            i += 1;
        }
        self.cur.push_unquoted(&piece);
    }
}

/// GLOBIGNORE's patterns: the colon of [[:digit:]] doesn't end one.
fn split_globignore(g: &str) -> Vec<&str> {
    let (mut out, mut start, mut i) = (Vec::new(), 0, 0);
    let b = g.as_bytes();
    while i <= b.len() {
        if b[i..].starts_with(b"[:") {
            i += g[i + 2..].find(":]").map_or(1, |e| e + 4);
            continue;
        }
        if b.get(i).is_none_or(|&c| c == b':') {
            if i > start {
                out.push(&g[start..i]);
            }
            start = i + 1;
        }
        i += 1;
    }
    out
}

fn ifs_of(sh: &Shell) -> String {
    match sh.var("IFS") {
        Some(v) => v.value.as_ref().and_then(|v| v.scalar()).unwrap_or("").to_string(),
        None => " \t\n".to_string(),
    }
}

impl Shell {
    /// Expand words into argv (all expansions incl. splitting and globbing).
    pub fn expand_words(&mut self, words: &[Word]) -> Result<Vec<String>, Ctl> {
        let mut out = Vec::with_capacity(words.len());
        for w in words {
            // Fast path: plain literal without glob/brace characters.
            if w.parts.len() == 1 {
                if let WordPart::Lit(s) = &w.parts[0] {
                    if !s.contains(['*', '?', '[', '{', '(']) {
                        out.push(s.clone());
                        continue;
                    }
                }
            }
            // One value that stays one word.
            if let [part] = w.parts.as_slice() {
                match part {
                    WordPart::Quoted(s) => {
                        out.push(s.clone());
                        continue;
                    }
                    WordPart::DQuoted(inner) => {
                        let mut s = String::new();
                        if self.join_plain(inner, &mut s) {
                            out.push(s);
                            continue;
                        }
                    }
                    WordPart::Param(pe) => {
                        if let Some(v) = self.plain_value(pe) {
                            let ifs = match self.vars.get("IFS") {
                                None => Some(" \t\n"),
                                Some(Var { value: Some(Value::Str(i)), .. }) if i.is_ascii() => Some(i.as_str()),
                                _ => None,
                            };
                            let odd = |c: u8, ifs: &str| matches!(c, b'*' | b'?' | b'[' | b'(' | b'\\') || ifs.as_bytes().contains(&c);
                            if ifs.is_some_and(|i| !v.is_empty() && !v.bytes().any(|c| odd(c, i))) {
                                out.push(v.to_string());
                                continue;
                            }
                        }
                    }
                    _ => {}
                }
            }
            let expanded = has_braces(w).then(|| brace_expand(w));
            let ws = expanded.as_deref().unwrap_or(std::slice::from_ref(w));
            let braced = ws.len() > 1;
            for w in ws {
                // Brace expansion comes before tilde expansion: {a,~}/x.
                if braced {
                    if let Some(WordPart::Lit(s)) = w.parts.first() {
                        if let Some(rest) = s.strip_prefix('~') {
                            let end = rest.find('/').unwrap_or(rest.len());
                            let user = &rest[..end];
                            if user.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.')) {
                                let mut w2 = w.clone();
                                let mut parts = vec![WordPart::Tilde(user.to_string())];
                                if end < rest.len() {
                                    parts.push(WordPart::Lit(rest[end..].to_string()));
                                }
                                parts.extend(w.parts[1..].iter().cloned());
                                w2.parts = parts;
                                self.expand_one(&w2, true, &mut out)?;
                                continue;
                            }
                        }
                    }
                }
                self.expand_one(w, true, &mut out)?;
            }
        }
        Ok(out)
    }

    /// A redirection's target, expanded like a command word: brace
    /// expansion, splitting and globbing (more than one result is an
    /// "ambiguous redirect"). It splits on IFS whitespace only: a Windows
    /// path has a colon after its drive letter, and IFS=: must not cut it.
    pub fn expand_redir_target(&mut self, w: &Word) -> Result<Vec<String>, Ctl> {
        // A plain name (> /dev/null, > out.txt): nothing to expand.
        if let [WordPart::Lit(s)] = w.parts.as_slice() {
            if !s.contains(['*', '?', '[', '{', '~', '(']) {
                return Ok(vec![s.clone()]);
            }
        }
        let ifs: String = ifs_of(self).chars().filter(|c| c.is_whitespace()).collect();
        let ws = if has_braces(w) { brace_expand(w) } else { vec![w.clone()] };
        let mut out = Vec::new();
        // (POSIX mode: a script's `< name*` means just that name.)
        let noglob = self.opts.noglob;
        self.opts.noglob |= self.opts.posix && !self.interactive;
        let done = ws.iter().try_for_each(|w| self.expand_one_ifs(w, true, ifs.clone(), &mut out));
        self.opts.noglob = noglob;
        done?;
        Ok(out)
    }

    /// Text and plain variables in double quotes, one after the other. False
    /// if there is anything else.
    fn join_plain(&self, parts: &[WordPart], out: &mut String) -> bool {
        parts.iter().all(|p| match p {
            WordPart::Lit(s) | WordPart::Quoted(s) => {
                out.push_str(s);
                true
            }
            WordPart::Param(pe) => match self.plain_value(pe) {
                Some(v) => {
                    out.push_str(v);
                    true
                }
                None => false,
            },
            _ => false,
        })
    }

    fn expand_one(&mut self, w: &Word, split: bool, out: &mut Vec<String>) -> Result<(), Ctl> {
        let ifs = if split { ifs_of(self) } else { String::new() };
        self.expand_one_ifs(w, split, ifs, out)
    }

    fn expand_one_ifs(&mut self, w: &Word, split: bool, ifs: String, out: &mut Vec<String>) -> Result<(), Ctl> {
        let mut e = Exp::new(split);
        self.expand_parts(&w.parts, &mut e, false, &ifs)?;
        e.finish_field();
        for f in e.fields {
            if !f.keep && f.s.is_empty() {
                continue;
            }
            if ((f.glob && qcore::glob::has_glob_meta(&f.pat)) || (self.opts.extglob && qcore::glob::has_extglob(&f.pat))) && split && !self.opts.noglob {
                // GLOBIGNORE: matches it names are dropped, as are . and
                // ..; setting it also turns on dotglob (bash).
                let ignore = self.get("GLOBIGNORE").filter(|g| !g.is_empty());
                let opts = qcore::glob::GlobOpts { dotglob: self.opts.dotglob || ignore.is_some(), nocase: self.opts.nocaseglob, globstar: self.opts.globstar, extglob: self.opts.extglob, dots: self.dot_names };
                let mut m = qcore::glob::glob_with(&self.cwd, &f.pat, opts);
                if let Some(g) = ignore {
                    let fl = qcore::glob::FnmatchFlags { pathname: true, extglob: self.opts.extglob, casefold: self.opts.nocaseglob, ..Default::default() };
                    let pats = split_globignore(&g);
                    m.retain(|name| {
                        let base = name.rsplit('/').next().unwrap_or(name);
                        base != "." && base != ".." && !pats.iter().any(|p| qcore::glob::fnmatch(p, name, fl))
                    });
                }
                if !m.is_empty() {
                    out.extend(m);
                    continue;
                }
                if self.opts.nullglob {
                    continue;
                }
                if self.opts.failglob {
                    self.error(format!("no match: {}", f.s));
                    // (The end of a script with `set -e`, other than an error in `$((...))`.)
                    return Err(if self.opts.errexit && self.suppress_errexit == 0 && !self.interactive { Ctl::Exit(1) } else { Ctl::CmdFail(1) });
                }
            }
            out.push(f.s);
        }
        Ok(())
    }

    /// Expand to a single string: no field splitting or globbing
    /// (assignments, case subjects, redirection targets, heredocs).
    pub fn expand_word_str(&mut self, w: &Word) -> Result<String, Ctl> {
        if let [part] = w.parts.as_slice() {
            let part = match part {
                WordPart::DQuoted(inner) if inner.len() == 1 => &inner[0],
                p => p,
            };
            match part {
                WordPart::Lit(s) | WordPart::Quoted(s) => return Ok(s.clone()),
                WordPart::Param(pe) => {
                    if let Some(v) = self.plain_value(pe) {
                        return Ok(v.to_string());
                    }
                }
                _ => {}
            }
        }
        let mut s = String::new();
        let quoted = if let [WordPart::DQuoted(inner)] = w.parts.as_slice() { inner } else { &w.parts };
        if self.join_plain(quoted, &mut s) {
            return Ok(s);
        }
        let mut e = Exp::new(false);
        self.expand_parts(&w.parts, &mut e, false, "")?;
        if e.fields.is_empty() {
            return Ok(e.cur.s);
        }
        let mut s = String::new();
        for (i, f) in e.fields.iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            s.push_str(&f.s);
        }
        if !e.fields.is_empty() {
            s.push(' ');
        }
        s.push_str(&e.cur.s);
        Ok(s)
    }

    /// The replacement of ${v/pattern/replacement}: a `&` that isn't quoted
    /// is what the pattern matched (bash 5.2's patsub_replacement).
    fn expand_replacement(&mut self, w: &Word) -> Result<Rep, Ctl> {
        // A `&` can only be in the text, or come from an expansion.
        let mut text = String::new();
        let mut whole = String::new();
        for p in &w.parts {
            let quoted = matches!(p, WordPart::Quoted(_) | WordPart::DQuoted(_));
            let s = match p {
                WordPart::Lit(s) | WordPart::Quoted(s) => s.clone(),
                p => self.expand_word_str(&Word { raw: None, parts: vec![p.clone()] })?,
            };
            whole.push_str(&s);
            if quoted {
                text.push_str(&s.replace('\\', "\\\\").replace('&', "\\&"));
            } else {
                text.push_str(&s);
            }
        }
        if !whole.contains('&') || !super::builtins::shopt_on(self, "patsub_replacement") {
            return Ok(Rep::Text(whole));
        }
        let mut parts = vec![String::new()];
        let mut it = text.chars().peekable();
        while let Some(c) = it.next() {
            match c {
                '&' => parts.push(String::new()),
                '\\' if matches!(it.peek(), Some('&' | '\\')) => parts.last_mut().unwrap().extend(it.next()),
                c => parts.last_mut().unwrap().push(c),
            }
        }
        Ok(if parts.len() == 1 { Rep::Text(parts.remove(0)) } else { Rep::Around(parts) })
    }

    /// Expand to a glob pattern (quoted characters escaped).
    pub fn expand_pattern(&mut self, w: &Word) -> Result<String, Ctl> {
        if let ([WordPart::Lit(s)], false) = (w.parts.as_slice(), self.trace_pattern) {
            return Ok(s.clone());
        }
        let mut e = Exp::new(false);
        e.cur.escape = self.trace_pattern;
        self.expand_parts(&w.parts, &mut e, false, "")?;
        let mut s = String::new();
        for f in &e.fields {
            s.push_str(&f.pat);
            s.push(' ');
        }
        s.push_str(&e.cur.pat);
        Ok(s)
    }

    /// An expansion error (bad arithmetic, bad substitution, a readonly
    /// target): bash abandons the rest of the line and the script goes on;
    /// in POSIX mode the shell exits.
    /// An expansion error: the command line is abandoned (bash), the shell
    /// exits in POSIX mode or under set -e.
    pub fn soft_err(&self) -> Ctl {
        if self.opts.posix || (self.opts.errexit && self.suppress_errexit == 0) { Ctl::Error(1) } else { Ctl::CmdFail(1) }
    }

    /// A builtin usage error bash answers by discarding the rest of the
    /// command line (exit/shift/break/continue with too many arguments):
    /// status 1 and a script goes on; a `-c` string ends, as does POSIX
    /// mode.
    pub fn discard_err(&self) -> Ctl {
        if self.opts.posix || (!self.interactive && self.opts.invoked == Some('c')) { Ctl::Error(1) } else { Ctl::CmdFail(1) }
    }

    /// Exit status for an unset variable under set -u, or ${x?}: bash
    /// gives 127 for `bash -c`, 1 for a script, stdin or interactively.
    pub fn unbound_status(&self) -> i32 {
        if !self.interactive && self.opts.invoked == Some('c') { 127 } else { 1 }
    }

    /// An unset variable under set -u ends a script like `exit` (its EXIT
    /// trap sees the function it happened in), `bash -c` like an error (it
    /// doesn't); at a prompt it drops the command.
    fn unbound_err(&self) -> Ctl {
        let st = self.unbound_status();
        if self.interactive || self.opts.invoked == Some('c') { Ctl::Error(st) } else { Ctl::Exit(st) }
    }

    fn expand_parts(&mut self, parts: &[WordPart], e: &mut Exp, in_dq: bool, ifs: &str) -> Result<(), Ctl> {
        for p in parts {
            match p {
                WordPart::Lit(s) => {
                    if in_dq {
                        e.cur.push_quoted(s)
                    } else {
                        e.cur.push_unquoted(s)
                    }
                }
                WordPart::Quoted(s) => e.cur.push_quoted(s),
                WordPart::DQuoted(inner) => {
                    // "" yields an empty field; "$@" with no params yields
                    // none, nor does "$empty$@".
                    let at = inner.iter().any(|p| matches!(p, WordPart::Param(pe) if is_at_expansion(pe)));
                    if !at {
                        e.cur.keep = true;
                        self.expand_parts(inner, e, true, ifs)?;
                        continue;
                    }
                    let before = (e.fields.len(), e.cur.s.len(), e.cur.keep);
                    self.expand_parts(inner, e, true, ifs)?;
                    if inner.len() > 1 && !before.2 && before.0 == e.fields.len() && before.1 == e.cur.s.len() {
                        e.cur.keep = !inner.iter().all(|p| match p {
                            WordPart::Param(pe) if is_at_expansion(pe) && pe.name == "@" => self.positional.is_empty(),
                            WordPart::Param(pe) if is_at_expansion(pe) => self.var(&pe.name).and_then(|v| v.value.as_ref()).is_none_or(|v| v.len() == 0),
                            _ => true,
                        });
                    }
                }
                WordPart::Tilde(user) => {
                    let t = self.tilde(user);
                    e.cur.push_quoted(&t);
                }
                WordPart::Bare(name) => {
                    let pe = ParamExp { name: name.clone(), index: None, indirect: false, braces: false, op: ParamOp::Plain };
                    self.expand_param(&pe, e, in_dq, ifs)?;
                }
                WordPart::Value(w) => {
                    let v = self.expand_word_str(w)?;
                    e.cur.push_quoted(&v);
                }
                WordPart::ArithIndex(name, w) => {
                    use super::arith::{ArithEnv, KEY, KEY_END};
                    let t = self.expand_word_str(w)?;
                    // (An expression of its own, or the key of an associative array.)
                    let key = !t.contains(KEY_END) && (!t.is_empty() || self.is_assoc(name));
                    e.cur.push_quoted(&if key { format!("[{KEY}{t}{KEY_END}]") } else { format!("[{t}]") });
                }
                WordPart::Arith(w) => {
                    let s = self.expand_word_str(w)?;
                    let v = match self.arith(&s) {
                        Ok(v) => v,
                        Err(msg) => {
                            let fatal = msg.ends_with("unbound variable");
                            self.error(msg);
                            return Err(if fatal { self.unbound_err() } else { self.soft_err() });
                        }
                    };
                    let t = v.to_string();
                    if in_dq { e.cur.push_quoted(&t) } else { e.push_split(&t, ifs) }
                }
                WordPart::CmdSub(node) => {
                    let out = self.command_subst(node)?;
                    if in_dq {
                        e.cur.push_quoted(&out)
                    } else {
                        e.push_split(&out, ifs)
                    }
                }
                WordPart::ProcSub(node, out) => {
                    let path = self.process_subst(node.clone(), *out)?;
                    e.cur.push_quoted(&path);
                }
                WordPart::Param(pe) => self.expand_param(pe, e, in_dq, ifs)?,
                WordPart::ArrayLit(_) => {}
                WordPart::BadSubst(text) => {
                    self.error(format!("{text}: bad substitution"));
                    return Err(self.soft_err());
                }
            }
        }
        Ok(())
    }

    pub fn tilde(&self, user: &str) -> String {
        match user {
            "" => self.get("HOME").unwrap_or_else(|| "~".into()),
            "+" => qcore::display_path(&self.cwd),
            "-" => self.get("OLDPWD").unwrap_or_else(|| "~-".into()),
            u => {
                let home = self.get("HOME").unwrap_or_default();
                if let Some(parent) = std::path::Path::new(&home).parent() {
                    let cand = parent.join(u);
                    if cand.is_dir() {
                        return qcore::display_path(&cand);
                    }
                }
                format!("~{u}")
            }
        }
    }

    /// Values of a parameter as a list (for $@, ${a[@]} etc.).
    /// The value of `$x` where x is an ordinary variable with one value:
    /// most expansions, and nothing is copied. None: param_values knows.
    fn plain_value(&self, pe: &ParamExp) -> Option<&str> {
        if matches!(pe.op, ParamOp::Plain) { self.one_value(pe) } else { None }
    }

    /// The same for `${x#...}` and the others: what they start from.
    fn one_value(&self, pe: &ParamExp) -> Option<&str> {
        if pe.indirect || pe.index.is_some() || pe.name == "_" {
            return None;
        }
        // $1 to $9
        if let [n @ b'1'..=b'9'] = pe.name.as_bytes() {
            return self.positional.get((n - b'1') as usize).map(|s| s.as_str());
        }
        match self.vars.get(pe.name.as_str()) {
            Some(Var { value: Some(Value::Str(s)), nameref: false, .. }) => Some(s),
            _ => None,
        }
    }

    /// `$r` after `declare -n r='a[@]'`: a list.
    fn ref_to_all(&self, pe: &ParamExp) -> bool {
        self.namerefs && !pe.indirect && pe.index.is_none() && self.ref_target(&pe.name).is_some_and(|t| t.ends_with("[@]") || t.ends_with("[*]"))
    }

    fn param_values(&mut self, pe: &ParamExp) -> Result<(Vec<String>, bool), Ctl> {
        // Returns (values, is_list). is_list = "@"-style multi-field.
        let name = pe.name.as_str();
        if name.starts_with("BASH_") && matches!(name, "BASH_CMDS" | "BASH_ALIASES") {
            self.sync_special_assoc(name);
        }
        // A nameref: ${!ref} is the name it holds; anything else reads the
        // variable it names.
        if self.namerefs && self.vars.get(name).is_some_and(|v| v.nameref) {
            if pe.indirect && pe.index.is_none() {
                let held = self.vars.get(name).and_then(|v| v.value.as_ref()).and_then(|v| v.scalar()).unwrap_or("").to_string();
                // (See HIDDEN: such a name is shown as it was.)
                let held = super::exec::shown_ref(&held).to_string();
                return Ok((if held.is_empty() { vec![] } else { vec![held] }, false));
            }
            if !pe.indirect {
                let r = self.follow(name);
                if matches!(r, Some(Ref::Circle)) || matches!(&r, Some(Ref::To(t)) if t.starts_with(super::exec::HIDDEN)) {
                    self.warn_circle(name);
                }
                if let Some(Ref::To(t)) = r {
                    let (base, idx) = match t.split_once('[') {
                        Some((b, _)) if pe.index.is_some() => (b.to_string(), pe.index.clone()),
                        Some((b, k)) => {
                            let key = self.ref_key(b, k.trim_end_matches(']')).map_err(|e| {
                                self.error(e);
                                self.soft_err()
                            })?;
                            (b.to_string(), Some(Word::lit(&key)))
                        }
                        None => (t.clone(), pe.index.clone()),
                    };
                    let inner = ParamExp { name: base, index: idx, indirect: false, braces: false, op: ParamOp::Plain };
                    return self.param_values(&inner);
                }
                return Ok((vec![], false));
            }
        }
        if pe.indirect {
            if name.ends_with('*') || name.ends_with('@') {
                let prefix = &name[..name.len() - 1];
                let mut names: Vec<String> = self.vars.keys().filter(|k| k.starts_with(prefix) && super::parser::is_name(k)).cloned().collect();
                names.sort();
                return Ok((names, name.ends_with('@')));
            }
            if let Some(idx) = &pe.index {
                let i = self.expand_word_str(idx)?;
                if i == "@" || i == "*" {
                    let keys = self.vars.get(name).and_then(|v| v.value.as_ref()).map(|v| v.keys()).unwrap_or_default();
                    return Ok((keys, i == "@"));
                }
            }
            // ${!a[1]}: the element names the variable.
            let direct = ParamExp { name: pe.name.clone(), index: pe.index.clone(), indirect: false, braces: false, op: ParamOp::Plain };
            let Some(target) = self.param_values(&direct)?.0.into_iter().next() else {
                // bash: a reference that doesn't exist is an error; an
                // array without element 0 just gives nothing.
                if matches!(pe.op, ParamOp::Default(..) | ParamOp::Alt(..)) && !super::parser::is_name(&pe.name) {
                    return Ok((vec![], false));
                }
                let is_ref = self.follow(name).is_some();
                if (pe.index.is_none() || is_ref) && !self.var(&pe.name).is_some_and(|v| v.value.is_some()) {
                    let sub = pe.index.as_ref().map(|w| format!("[{}]", super::print::word(w))).unwrap_or_default();
                    self.error(format!("{}{sub}: invalid indirect expansion", pe.name));
                    return Err(self.soft_err());
                }
                return Ok((vec![], false));
            };
            if target.is_empty() {
                return Ok((vec![], false));
            }
            let base = target.split('[').next().unwrap_or("");
            let valid = super::parser::is_name(base) || base.bytes().all(|b| b.is_ascii_digit()) || matches!(target.as_str(), "@" | "*" | "#" | "?" | "-" | "$" | "!");
            if !valid || (target.contains('[') && !target.ends_with(']')) {
                self.error(format!("{target}: invalid variable name"));
                return Err(self.soft_err());
            }
            let inner = if let Some(br) = target.find('[') {
                // (`a[$b]` and `m["k"]` expand, but run nothing.)
                let key = self.ref_key(&target[..br], target[br + 1..].strip_suffix(']').unwrap_or_default()).map_err(|e| {
                    self.error(e);
                    self.soft_err()
                })?;
                ParamExp {
                    name: target[..br].to_string(),
                    index: Some(Word::lit(&key)),
                    indirect: false,
                    braces: false,
                    op: ParamOp::Plain,
                }
            } else {
                ParamExp { name: target, index: None, indirect: false, braces: false, op: ParamOp::Plain }
            };
            return self.param_values(&inner);
        }
        match name {
            "@" | "*" => return Ok((self.positional.clone(), name == "@")),
            "#" => return Ok((vec![self.positional.len().to_string()], false)),
            "?" => return Ok((vec![self.status.to_string()], false)),
            "$" => return Ok((vec![self.top_sig.pid().to_string()], false)),
            "!" => return Ok((self.last_bg.map(|p| vec![p.to_string()]).unwrap_or_default(), false)),
            "-" => return Ok((vec![self.flags_string()], false)),
            "0" => return Ok((vec![self.arg0.clone()], false)),
            "_" => return Ok((vec![self.last_arg.clone()], false)),
            _ => {}
        }
        if name.as_bytes()[0].is_ascii_digit() {
            let n: usize = name.parse().unwrap_or(0);
            return Ok((self.positional.get(n.wrapping_sub(1)).cloned().map(|v| vec![v]).unwrap_or_default(), false));
        }
        if let Some(idx) = &pe.index {
            if idx.parts.is_empty() {
                self.error(format!("${{{name}[]}}: bad substitution"));
                return Err(self.soft_err());
            }
            let i = self.expand_word_str(idx)?;
            // (A key that is `*` or `@` in a variable is a key.)
            let all = matches!(idx.parts.as_slice(), [WordPart::Lit(s)] if s == "@" || s == "*");
            if name == "PIPESTATUS" {
                let ps: Vec<String> = self.pipestatus.iter().map(|s| s.to_string()).collect();
                if all {
                    return Ok((ps, i == "@"));
                }
                let n = self.arith(&i).unwrap_or(0) as usize;
                return Ok((ps.get(n).cloned().into_iter().collect(), false));
            }
            if self.opts.extdebug && matches!(name, "BASH_ARGV" | "BASH_ARGC") {
                let v = self.special_arrays().into_iter().find(|(n, _)| *n == name).and_then(|(_, v)| v.value);
                let Some(Value::Arr(m)) = v else { return Ok((Vec::new(), false)) };
                if all {
                    return Ok((m.into_values().collect(), i == "@"));
                }
                let n = self.arith(&i).unwrap_or(0);
                return Ok((m.get(&n).cloned().into_iter().collect(), false));
            }
            if matches!(name, "FUNCNAME" | "BASH_SOURCE" | "BASH_LINENO") {
                // One element: no whole array (${FUNCNAME[0]} in every call).
                if let Ok(n) = i.trim().parse::<usize>() {
                    let which = match name {
                        "FUNCNAME" => 'n',
                        "BASH_SOURCE" => 's',
                        _ => 'l',
                    };
                    return Ok((self.stack_entry(n, which).into_iter().collect(), false));
                }
                let f: Vec<String> = match name {
                    "FUNCNAME" => self.stack_names(),
                    "BASH_SOURCE" => self.stack_sources(),
                    _ => self.stack_lines().iter().map(|n| n.to_string()).collect(),
                };
                if all {
                    return Ok((f, i == "@"));
                }
                let n = self.arith(&i).unwrap_or(0) as usize;
                return Ok((f.get(n).cloned().into_iter().collect(), false));
            }
            // Look at the value in place: copying an array to read one
            // element made ${a[i]} cost as much as the whole array.
            if all {
                let vals = self.vars.get(name).and_then(|v| v.value.as_ref()).map(|v| v.elements()).unwrap_or_default();
                return Ok((vals, i == "@"));
            }
            let kind = self.vars.get(name).and_then(|v| v.value.as_ref()).map(|v| match v {
                Value::Assoc(_) => 'A',
                Value::Arr(_) => 'a',
                Value::Str(_) => 's',
            });
            let index = |sh: &mut Shell, i: &str| -> Result<i64, Ctl> {
                if let Some(n) = super::arith::decimal(i.trim()) {
                    return Ok(n);
                }
                sh.arith(i).map_err(|msg| {
                    sh.error(msg);
                    sh.soft_err()
                })
            };
            let n = match kind {
                Some('A') => -((i.is_empty()) as i64),
                _ => {
                    let n = index(self, &i)?;
                    match self.vars.get(name).and_then(|v| v.value.as_ref()) {
                        Some(Value::Arr(a)) if n < 0 => a.keys().next_back().map(|k| k.saturating_add(1)).unwrap_or(0) + n,
                        _ => n,
                    }
                }
            };
            if n < 0 {
                if matches!(pe.op, ParamOp::Length) {
                    self.error(format!("{}]: bad array subscript", super::print::word(idx)));
                    return Err(self.soft_err());
                }
                self.error(format!("{name}: bad array subscript"));
                return Ok((vec![], false));
            }
            return Ok((
                match kind {
                    Some('A') => match self.vars.get(name).and_then(|v| v.value.as_ref()) {
                        Some(Value::Assoc(m)) => m.get(&i).cloned().into_iter().collect(),
                        _ => vec![],
                    },
                    Some('a') => match self.vars.get(name).and_then(|v| v.value.as_ref()) {
                        Some(Value::Arr(a)) => a.get(&n).cloned().into_iter().collect(),
                        _ => vec![],
                    },
                    Some(_) => {
                        if n == 0 {
                            self.vars.get(name).and_then(|v| v.value.as_ref()).and_then(|v| v.scalar()).map(|s| vec![s.to_string()]).unwrap_or_default()
                        } else {
                            vec![]
                        }
                    }
                    None => vec![],
                },
                false,
            ));
        }
        Ok((self.get(name).map(|v| vec![v]).unwrap_or_default(), false))
    }

    /// $-: the letters in bash's order, then c (-c) or s (stdin).
    pub fn flags_string(&self) -> String {
        let o = &self.opts;
        let mut s = String::new();
        for (on, c) in [
            (o.allexport, 'a'),
            (o.notify, 'b'),
            (o.errexit, 'e'),
            (o.noglob, 'f'),
            (o.hashall, 'h'),
            (self.interactive, 'i'),
            (o.keyword, 'k'),
            (o.monitor, 'm'),
            (o.noexec, 'n'),
            (o.privileged, 'p'),
            (o.restricted, 'r'),
            (o.onecmd, 't'),
            (o.nounset, 'u'),
            (o.verbose, 'v'),
            (o.xtrace, 'x'),
            (true, 'B'),
            (o.noclobber, 'C'),
            (o.errtrace, 'E'),
            (o.histexpand, 'H'),
            (o.physical, 'P'),
            (o.functrace, 'T'),
        ] {
            if on {
                s.push(c);
            }
        }
        if let Some(c) = o.invoked {
            s.push(c);
        }
        s
    }

    fn param_is_set(&mut self, pe: &ParamExp) -> Result<bool, Ctl> {
        let name = pe.name.as_str();
        if pe.indirect {
            let (v, _) = self.param_values(pe)?;
            return Ok(!v.is_empty());
        }
        Ok(match name {
            "@" | "*" => !self.positional.is_empty(),
            "#" | "?" | "$" | "-" | "0" | "_" => true,
            "!" => self.last_bg.is_some(),
            _ if name.as_bytes()[0].is_ascii_digit() => {
                let n: usize = name.parse().unwrap_or(0);
                n == 0 || n <= self.positional.len()
            }
            _ => {
                if pe.index.is_some() {
                    let (v, _) = self.param_values(pe)?;
                    !v.is_empty()
                } else {
                    // An array without a subscript is its element 0.
                    match self.var(name).and_then(|v| v.value.as_ref()) {
                        Some(Value::Arr(m)) => m.contains_key(&0),
                        Some(Value::Assoc(m)) => m.contains_key("0"),
                        _ => self.is_set(name),
                    }
                }
            }
        })
    }

    /// LC_ALL=C and the like: text is bytes.
    fn c_locale(&self) -> bool {
        let set = ["LC_ALL", "LC_CTYPE", "LANG"].iter().find_map(|n| self.get(n).filter(|v| !v.is_empty()));
        matches!(set.as_deref(), Some("C" | "POSIX"))
    }

    fn expand_param(&mut self, pe: &ParamExp, e: &mut Exp, in_dq: bool, ifs: &str) -> Result<(), Ctl> {
        let star_sep = |ifs_full: &Option<String>| -> String {
            match ifs_full {
                None => " ".into(),
                Some(s) => s.chars().next().map(|c| c.to_string()).unwrap_or_default(),
            }
        };
        // ${!r[@]:2}: with an operator it isn't about the keys; what r holds names the variable.
        if pe.indirect && !matches!(pe.op, ParamOp::Plain) && pe.index.as_ref().is_some_and(|w| matches!(w.as_plain().as_deref(), Some("@" | "*"))) {
            let direct = ParamExp { name: pe.name.clone(), index: pe.index.clone(), indirect: false, braces: false, op: ParamOp::Plain };
            let t = self.param_values(&direct)?.0.join(" ");
            let (base, index) = match t.strip_suffix(']').and_then(|t| t.split_once('[')) {
                Some((b, k)) => (b.to_string(), Some(Word::lit(k))),
                None => (t.clone(), None),
            };
            if !super::parser::is_name(&base) {
                self.error(if t.is_empty() { format!("{}[@]: invalid indirect expansion", pe.name) } else { format!("{t}: invalid variable name") });
                return Err(self.soft_err());
            }
            let target = ParamExp { name: base, index, indirect: false, braces: true, op: pe.op.clone() };
            return self.expand_param(&target, e, in_dq, ifs);
        }
        // $IFS only for joins ($*, a[*]): looked up when needed, not for
        // every $x.
        let ifs_of_var = |sh: &Shell| -> Option<String> { sh.var("IFS").and_then(|v| v.value.as_ref()).and_then(|v| v.scalar()).map(|s| s.to_string()) };
        match &pe.op {
            ParamOp::Length => {
                // ${#a[@]} of a plain array: its size, nothing copied.
                if !pe.indirect && pe.index.as_ref().is_some_and(|w| matches!(w.as_plain().as_deref(), Some("@") | Some("*"))) && !matches!(pe.name.as_str(), "FUNCNAME" | "BASH_SOURCE" | "BASH_LINENO" | "PIPESTATUS") {
                    if let Some(n) = self.var(&pe.name).map(|v| v.value.as_ref().map(|x| x.len()).unwrap_or(0)) {
                        let t = n.to_string();
                        if in_dq { e.cur.push_quoted(&t) } else { e.push_split(&t, ifs) }
                        return Ok(());
                    }
                }
                let (vals, is_list) = self.param_values(pe)?;
                let is_arr = pe.index.as_ref().is_some_and(|w| matches!(w.as_plain().as_deref(), Some("@") | Some("*")));
                let n = if is_arr || ((pe.name == "@" || pe.name == "*") && is_list) || pe.name == "*" {
                    vals.len()
                } else {
                    if vals.is_empty() && self.opts.nounset && !self.param_is_set(pe)? {
                        self.error(format!("{}: unbound variable", shown_name(pe)));
                        return Err(self.unbound_err());
                    }
                    vals.first().map_or(0, |s| char_count(s, !s.is_ascii() && self.c_locale()))
                };
                let t = n.to_string();
                // Unquoted, the length splits like any expansion (IFS=5).
                if in_dq { e.cur.push_quoted(&t) } else { e.push_split(&t, ifs) }
                return Ok(());
            }
            ParamOp::Plain => {
                if let Some(v) = self.plain_value(pe) {
                    if in_dq { e.cur.push_quoted(v) } else { e.push_split(v, ifs) }
                    return Ok(());
                }
                let (vals, is_list) = self.param_values(pe)?;
                // bash 5.2: ${name[@]} is never "unbound", set or not.
                let all_elems = pe.index.as_ref().is_some_and(|w| matches!(w.as_plain().as_deref(), Some("@") | Some("*")));
                if vals.is_empty() && self.opts.nounset && !all_elems && !matches!(pe.name.as_str(), "@" | "*") && !self.param_is_set(pe)? {
                    // bash names the element: array[7].
                    let what = match &pe.index {
                        Some(i) => format!("{}[{}]", pe.name, super::print::word(i)),
                        None => shown_name(pe),
                    };
                    self.error(format!("{what}: unbound variable"));
                    return Err(self.unbound_err());
                }
                let mut multi = pe.name == "@" || pe.name == "*" || pe.index.as_ref().is_some_and(|w| matches!(w.as_plain().as_deref(), Some("@") | Some("*"))) || (pe.indirect && (pe.name.ends_with('@') || pe.name.ends_with('*')));
                // ${!ref} where ref holds @, * or name[@]: a list too.
                if pe.indirect && pe.index.is_none() && !multi {
                    let direct = ParamExp { name: pe.name.clone(), index: None, indirect: false, braces: false, op: ParamOp::Plain };
                    let t = self.param_values(&direct)?.0.into_iter().next().unwrap_or_default();
                    multi = t == "@" || t == "*" || t.ends_with("[@]") || t.ends_with("[*]");
                }
                multi |= self.ref_to_all(pe);
                if multi {
                    let ifs_var = ifs_of_var(self);
                    let sep = star_sep(&ifs_var);
                    // (Names and keys with a null IFS: ${!a*} and ${!a[*]} are one word each.)
                    if pe.indirect && !in_dq && !is_list && vals.len() > 1 && ifs_var.as_deref() == Some("") {
                        e.cur.push_quoted(&vals.join(if pe.index.is_some() { " " } else { "" }));
                        return Ok(());
                    }
                    self.push_list(e, &vals, is_list, in_dq, ifs, &sep);
                } else if let Some(v) = vals.first() {
                    if in_dq { e.cur.push_quoted(v) } else { e.push_split(v, ifs) }
                }
                return Ok(());
            }
            _ => {}
        }
        let one = self.one_value(pe).map(|v| v.to_string());
        let ifs_var = if one.is_some() { None } else { ifs_of_var(self) };
        // (A subscript counts once: ${a[i++]-x}.)
        let (set, (vals, is_list)) = if let Some(v) = one {
            (true, (vec![v], false))
        } else if pe.indirect || pe.index.is_some() {
            let v = self.param_values(pe)?;
            (!v.0.is_empty(), v)
        } else {
            (self.param_is_set(pe)?, self.param_values(pe)?)
        };
        let mut multi = pe.name == "@" || pe.name == "*" || pe.index.as_ref().is_some_and(|w| matches!(w.as_plain().as_deref(), Some("@") | Some("*")));
        if pe.indirect && pe.index.is_none() && !multi {
            // ${!ref:-x} where ref holds a[@].
            let direct = ParamExp { name: pe.name.clone(), index: None, indirect: false, braces: false, op: ParamOp::Plain };
            let t = self.param_values(&direct)?.0.into_iter().next().unwrap_or_default();
            multi = t == "@" || t == "*" || t.ends_with("[@]") || t.ends_with("[*]");
        }
        multi |= self.ref_to_all(pe);
        // ${s[@]:0:1} of a text that is no array: its letters.
        if multi && matches!(pe.op, ParamOp::Substr(..)) && pe.index.is_some() && matches!(self.var(&pe.name).and_then(|v| v.value.as_ref()), Some(Value::Str(_))) {
            multi = false;
        }
        // set -u: an operator other than those for unset variables needs one.
        if self.opts.nounset && !set && !multi && !matches!(pe.op, ParamOp::Default(..) | ParamOp::Alt(..) | ParamOp::Assign(..) | ParamOp::Error(..)) {
            let what = match &pe.index {
                Some(i) => format!("{}[{}]", pe.name, super::print::word(i)),
                None => shown_name(pe),
            };
            self.error(format!("{what}: unbound variable"));
            return Err(self.unbound_err());
        }
        let joined = if matches!(pe.op, ParamOp::TrimPrefix(..) | ParamOp::TrimSuffix(..) | ParamOp::Replace(..) | ParamOp::Case(..) | ParamOp::Substr(..)) { String::new() } else { vals.join(&star_sep(&ifs_var)) };
        // For $@ / a[@], "null" means joined with spaces ("" "" isn't null);
        // for $* / a[*], joined with IFS.
        let null = if multi {
            // (Unquoted with a null IFS they are still several.)
            let apart = !in_dq && vals.len() > 1 && ifs_var.as_deref() == Some("");
            if is_list { vals.is_empty() || (vals.len() == 1 && vals[0].is_empty()) } else { joined.is_empty() && !apart }
        } else {
            vals.iter().all(|v| v.is_empty())
        };
        match &pe.op {
            ParamOp::Default(colon, w) | ParamOp::Alt(colon, w) => {
                let use_word_default = if *colon { !set || null } else { !set };
                let is_alt = matches!(pe.op, ParamOp::Alt(..));
                let take_word = if is_alt { !use_word_default } else { use_word_default };
                if take_word {
                    // Expand word in the same quoting context. Unquoted, its
                    // literal text splits like an expansion result:
                    // ${x:-a "b c"} gives two fields.
                    if in_dq {
                        self.expand_parts(&w.parts, e, true, ifs)?;
                        // ("${@-}" is a word, if an empty one.)
                        e.cur.keep |= is_at_expansion(pe);
                    } else {
                        // `$@` in it is one text like the rest, which is split then.
                        let all = |p: &WordPart| matches!(p, WordPart::Param(q) if q.name == "@" && matches!(q.op, ParamOp::Plain) && q.index.is_none() && !q.indirect);
                        for p in &w.parts {
                            match p {
                                p if e.split && !ifs.is_empty() && !ifs.contains(' ') && all(p) => e.push_split(&self.positional.join(" "), ifs),
                                WordPart::Lit(s) => e.push_split(s, ifs),
                                _ => self.expand_parts(std::slice::from_ref(p), e, false, ifs)?,
                            }
                        }
                    }
                } else if !is_alt {
                    if multi {
                        self.push_list(e, &vals, is_list, in_dq, ifs, &star_sep(&ifs_var));
                    } else if in_dq {
                        e.cur.push_quoted(&joined)
                    } else {
                        e.push_split(&joined, ifs)
                    }
                }
            }
            ParamOp::Assign(colon, w) => {
                let need = if *colon { !set || null } else { !set };
                if need {
                    let v = self.expand_word_str(w)?;
                    if pe.index.is_none() && !pe.indirect && !super::parser::is_name(&pe.name) {
                        self.error(format!("${}: cannot assign in this way", pe.name));
                        return Err(self.soft_err());
                    }
                    let v = if pe.indirect { v } else {
                        self.as_stored(&pe.name, v).map_err(|e| {
                            self.error(e);
                            self.soft_err()
                        })?
                    };
                    let r = match &pe.index {
                        // ${!ref:=x}: the variable ref names.
                        None if pe.indirect => {
                            let direct = ParamExp { name: pe.name.clone(), index: None, indirect: false, braces: false, op: ParamOp::Plain };
                            let target = self.param_values(&direct)?.0.into_iter().next().unwrap_or_default();
                            match target.split_once('[') {
                                Some((b, k)) => self.set_elem(b, k.trim_end_matches(']'), v.clone(), false),
                                None => self.set(&target, v.clone()),
                            }
                        }
                        Some(iw) => {
                            let k = self.expand_word_str(iw)?;
                            self.set_elem(&pe.name, &k, v.clone(), false)
                        }
                        None => self.set(&pe.name, v.clone()),
                    };
                    if let Err(msg) = r {
                        self.error(msg);
                        return Err(self.soft_err());
                    }
                    if in_dq { e.cur.push_quoted(&v) } else { e.push_split(&v, ifs) }
                } else if in_dq {
                    e.cur.push_quoted(&joined)
                } else {
                    e.push_split(&joined, ifs)
                }
            }
            ParamOp::Error(colon, w) => {
                let bad = if *colon { !set || null } else { !set };
                if bad {
                    let msg = self.expand_word_str(w)?;
                    let msg = if msg.is_empty() {
                        if *colon { "parameter null or not set".to_string() } else { "parameter not set".to_string() }
                    } else {
                        msg
                    };
                    self.error(format!("{}: {}", pe.name, msg));
                    return Err(if self.interactive { Ctl::Error(1) } else { Ctl::Exit(self.unbound_status()) });
                }
                if in_dq { e.cur.push_quoted(&joined) } else { e.push_split(&joined, ifs) }
            }
            ParamOp::TrimPrefix(long, w) | ParamOp::TrimSuffix(long, w) => {
                let pat = self.expand_pattern(w)?;
                let prefix = matches!(pe.op, ParamOp::TrimPrefix(..));
                let ext = self.opts.extglob;
                let res: Vec<String> = vals.iter().map(|v| trim_match_ext(v, &pat, prefix, *long, ext)).collect();
                self.push_results(e, res, multi, is_list, in_dq, ifs, &star_sep(&ifs_var));
            }
            ParamOp::Replace(all, anchor, pw, rw) => {
                let pat = self.expand_pattern(pw)?;
                let rep = match rw {
                    Some(r) => self.expand_replacement(r)?,
                    None => Rep::Text(String::new()),
                };
                let ext = self.opts.extglob;
                let res: Vec<String> = vals.iter().map(|v| replace_match_ext(v, &pat, &rep, *all, *anchor, ext)).collect();
                self.push_results(e, res, multi, is_list, in_dq, ifs, &star_sep(&ifs_var));
            }
            ParamOp::Substr(ow, lw) => {
                // (bash: nothing of nothing, however long.)
                if !set && (!multi || pe.index.is_some()) {
                    return Ok(());
                }
                let os = self.expand_word_str(&super::parser::Parser::arith_word(ow))?;
                let off = match self.arith(&os) {
                    Ok(v) => v,
                    Err(m) => {
                        self.error(format!("{}: {m}", pe.name));
                        return Err(self.soft_err());
                    }
                };
                let mut len_text = String::new();
                let len = match lw {
                    Some(w) => {
                        let ls = self.expand_word_str(&super::parser::Parser::arith_word(w))?;
                        len_text = super::print::word(w);
                        match self.arith(&ls) {
                            Ok(v) => Some(v),
                            Err(m) => {
                                self.error(format!("{}: {m}", pe.name));
                                return Err(self.soft_err());
                            }
                        }
                    }
                    None => None,
                };
                if multi {
                    // (Past the end there is nothing to count.)
                    let end = if pe.name == "@" || pe.name == "*" {
                        self.positional.len() as i64 + 1
                    } else {
                        match self.var(&pe.name).and_then(|v| v.value.as_ref()) {
                            Some(Value::Arr(m)) => m.keys().next_back().map_or(0, |k| k.saturating_add(1)),
                            _ => vals.len() as i64,
                        }
                    };
                    if len.is_some_and(|l| l < 0) && off >= end {
                        return Ok(());
                    }
                    if len.is_some_and(|l| l < 0) {
                        self.error(format!("{len_text}: substring expression < 0"));
                        return Err(self.soft_err());
                    }
                    // A named array is sliced by index: from the first
                    // element whose index is at least the offset.
                    let keyed: Option<Vec<(i64, String)>> = if pe.name == "@" || pe.name == "*" || pe.indirect {
                        None
                    } else {
                        match self.var(&pe.name).and_then(|v| v.value.as_ref()) {
                            Some(Value::Arr(m)) => Some(m.iter().map(|(k, v)| (*k, v.clone())).collect()),
                            _ => None,
                        }
                    };
                    let slice: Vec<String> = match keyed {
                        Some(kv) => {
                            let end_key = kv.last().map(|(k, _)| k + 1).unwrap_or(0);
                            let from = if off < 0 { end_key + off } else { off };
                            if from < 0 {
                                Vec::new()
                            } else {
                                let it = kv.into_iter().filter(|(k, _)| *k >= from).map(|(_, v)| v);
                                match len {
                                    Some(l) => it.take(l as usize).collect(),
                                    None => it.collect(),
                                }
                            }
                        }
                        None => {
                            let mut items: Vec<String> = vals.clone();
                            if pe.name == "@" || pe.name == "*" {
                                items.insert(0, self.arg0.clone());
                            }
                            let n = items.len() as i64;
                            if off < 0 && n + off < 0 {
                                Vec::new()
                            } else {
                                let start = if off < 0 { n + off } else { off.min(n) } as usize;
                                let end = match len {
                                    Some(l) => (start + l as usize).min(items.len()),
                                    None => items.len(),
                                };
                                items[start..end].to_vec()
                            }
                        }
                    };
                    self.push_list(e, &slice, is_list, in_dq, ifs, &star_sep(&ifs_var));
                } else {
                    let v = vals.first().map_or("", |s| s.as_str());
                    let ascii = v.is_ascii();
                    // (In the C locale each byte counts.)
                    let single = (!ascii && self.c_locale()).then(|| qcore::bytes::raw(v).iter().map(|&b| if b < 0x80 { b as char } else { qcore::bytes::of_byte(b) }).collect::<String>());
                    let v = single.as_deref().unwrap_or(v);
                    let count = if ascii { v.len() } else { v.chars().count() };
                    let n = count as i64;
                    // An offset outside the text gives nothing, whatever the
                    // length.
                    let start = if off < 0 { n + off } else { off };
                    let outside = start < 0 || start > n;
                    let start = start.clamp(0, n) as usize;
                    if let Some(l) = len {
                        if l < 0 && n + l < start as i64 && !outside {
                            self.error(format!("{len_text}: substring expression < 0"));
                            return Err(self.soft_err());
                        }
                    }
                    let end = match len {
                        _ if outside => start,
                        Some(l) if l < 0 => ((n + l).max(start as i64)) as usize,
                        Some(l) => (start + l as usize).min(count),
                        None => count,
                    };
                    // Where the character is that `i` others precede.
                    let at = |s: &str, i: usize| if ascii { i.min(s.len()) } else { s.char_indices().nth(i).map_or(s.len(), |(b, _)| b) };
                    let t = &v[at(v, start)..];
                    let t = &t[..at(t, end.max(start) - start)];
                    let t = if single.is_some() { std::borrow::Cow::Owned(qcore::bytes::joined(t.to_string())) } else { t.into() };
                    if in_dq { e.cur.push_quoted(&t) } else { e.push_split(&t, ifs) }
                }
            }
            ParamOp::Case(op, all, pw) => {
                let pat = self.expand_pattern(pw)?;
                let res: Vec<String> = vals.iter().map(|v| case_convert(v, *op, *all, &pat)).collect();
                self.push_results(e, res, multi, is_list, in_dq, ifs, &star_sep(&ifs_var));
            }
            ParamOp::Transform(t) if !super::parser::TRANSFORMS.contains(*t) => {
                if set {
                    self.error(format!("${{{}@{t}}}: bad substitution", pe.name));
                    return Err(if self.interactive { self.soft_err() } else { Ctl::Error(1) });
                }
            }
            ParamOp::Transform(t @ ('a' | 'A')) => {
                // About the variable, set or not: the one a reference names.
                let name = if pe.indirect {
                    let direct = ParamExp { name: pe.name.clone(), index: pe.index.clone(), indirect: false, braces: false, op: ParamOp::Plain };
                    self.param_values(&direct)?.0.into_iter().next().unwrap_or_default()
                } else {
                    self.ref_target(&pe.name).unwrap_or_else(|| pe.name.clone())
                };
                let name = name.split('[').next().unwrap_or("");
                if *t == 'A' && matches!(name, "@" | "*") && set {
                    let mut res = vec!["set".to_string(), "--".to_string()];
                    res.extend(vals.iter().map(|v| super::builtins::single_quoted(v)));
                    self.push_results(e, res, true, is_list, in_dq, ifs, &star_sep(&ifs_var));
                    return Ok(());
                }
                let Some(var) = self.var(name) else {
                    if multi {
                        self.push_results(e, vec![String::new(); vals.len()], multi, is_list, in_dq, ifs, &star_sep(&ifs_var));
                    }
                    return Ok(());
                };
                let res = if *t == 'a' {
                    vec![super::builtins::attributes(var); if multi { vals.len() } else { 1 }]
                } else if multi && !matches!(var.value, Some(Value::Str(_)) | None) {
                    let text = super::builtins::print_var_decl(name, var, "declare");
                    // Three words: declare, -a and name=(...).
                    if is_list { text.trim_end().splitn(3, ' ').map(str::to_string).collect() } else { vec![text.trim_end().to_string()] }
                } else {
                    let flags = super::builtins::attributes(var);
                    let decl = if flags.is_empty() { String::new() } else { format!("declare -{flags} ") };
                    match vals.first() {
                        Some(v) => vec![format!("{decl}{name}={}", super::builtins::single_quoted(v))],
                        None if flags.is_empty() => vec![],
                        None => vec![format!("{decl}{name}")],
                    }
                };
                self.push_results(e, res, multi, is_list, in_dq, ifs, &star_sep(&ifs_var));
            }
            ParamOp::Transform('K' | 'k') if multi && self.var(&pe.name).is_some_and(|v| !matches!(v.value, Some(Value::Str(_)) | None)) => {
                let mut res = Vec::new();
                let quoted = matches!(pe.op, ParamOp::Transform('K'));
                let pairs: Vec<(String, String)> = match self.var(&pe.name).and_then(|v| v.value.as_ref()) {
                    Some(Value::Arr(m)) => m.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
                    Some(Value::Assoc(m)) => crate::shell::vars::assoc_order(m).into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                    _ => Vec::new(),
                };
                for (k, v) in pairs {
                    if quoted {
                        res.push(format!("{} {}", super::builtins::assoc_key(&k), super::builtins::dq_value(&v)));
                    } else {
                        res.extend([k, v]);
                    }
                }
                if quoted {
                    // One word: `k "v" k2 "v2"`.
                    let end = if matches!(self.var(&pe.name).and_then(|v| v.value.as_ref()), Some(Value::Assoc(m)) if !m.is_empty()) { " " } else { "" };
                    res = vec![res.join(" ") + end];
                }
                self.push_results(e, res, multi, is_list, in_dq, ifs, &star_sep(&ifs_var));
            }
            ParamOp::Transform('P') => {
                let res: Vec<String> = vals.iter().map(|v| crate::interactive::prompt_value(self, v)).collect();
                self.push_results(e, res, multi, is_list, in_dq, ifs, &star_sep(&ifs_var));
            }
            ParamOp::Transform(t) => {
                let res: Vec<String> = vals
                    .iter()
                    .map(|v| match t {
                        'Q' if v == "'" => "\\'".into(),
                        'Q' => {
                            if v.chars().any(|c| c.is_control()) { super::builtins::ansi_c_quote(v) } else { format!("'{}'", v.replace('\'', "'\\''")) }
                        }
                        'K' | 'k' => {
                            if v.chars().any(|c| c.is_control()) { super::builtins::ansi_c_quote(v) } else { format!("'{}'", v.replace('\'', "'\\''")) }
                        }
                        'U' => qcore::upper(v),
                        'L' => qcore::lower(v),
                        'u' => case_convert(v, '^', false, ""),
                        'E' => unescape_ansi(v),
                        _ => v.clone(),
                    })
                    .collect();
                self.push_results(e, res, multi, is_list, in_dq, ifs, &star_sep(&ifs_var));
            }
            ParamOp::Plain | ParamOp::Length => unreachable!(),
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn push_results(&mut self, e: &mut Exp, res: Vec<String>, multi: bool, is_list: bool, in_dq: bool, ifs: &str, sep: &str) {
        if multi {
            self.push_list(e, &res, is_list, in_dq, ifs, sep);
        } else if let Some(v) = res.first() {
            if in_dq { e.cur.push_quoted(v) } else { e.push_split(v, ifs) }
        }
    }

    fn push_list(&mut self, e: &mut Exp, vals: &[String], is_list: bool, in_dq: bool, ifs: &str, sep: &str) {
        if in_dq {
            if is_list {
                for (i, v) in vals.iter().enumerate() {
                    if i > 0 {
                        e.finish_field();
                    }
                    e.cur.push_quoted(v);
                }
            } else {
                e.cur.push_quoted(&vals.join(sep));
            }
        } else {
            // Not split (an assignment): $@ joins with spaces, $* with IFS.
            let sep = if is_list && !e.split { " " } else { sep };
            // With IFS=x (no blank) an empty one between two others stays.
            let strict = ifs.chars().next().is_some_and(|c| !c.is_whitespace());
            for (i, v) in vals.iter().enumerate() {
                if i > 0 && e.split {
                    if strict {
                        e.cur.keep = true;
                    }
                    if e.cur.keep {
                        e.finish_field();
                    }
                } else if i > 0 {
                    e.cur.push_unquoted(sep);
                }
                e.push_split(v, ifs);
            }
        }
    }

    fn process_subst(&mut self, node: Arc<Node>, out: bool) -> Result<String, Ctl> {
        let g = super::exec::global();
        let n = g.counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!(r"\\.\pipe\qpsh-{}-{}", g.pid, n);
        let pool = match crate::sys::ProcSubPool::new(&name) {
            Ok(p) => p,
            Err(err) => {
                self.error(format!("process substitution: {err}"));
                return Err(Ctl::Error(1));
            }
        };
        // The command talks to an anonymous pipe; a relay thread serves
        // the named pipe (tolerating clients that only probe the path).
        let (r, w) = match crate::sys::pipe(65536) {
            Ok(p) => p,
            Err(err) => {
                self.error(format!("process substitution: {err}"));
                return Err(Ctl::Error(1));
            }
        };
        let (mine, theirs) = if out { (w, r) } else { (r, w) };
        std::thread::spawn(move || crate::sys::serve_procsub(pool, mine, !out));
        self.start_procsub(node, theirs, out);
        Ok(name.replace('\\', "/"))
    }

    /// `< <(...)` and `> >(...)`: nobody needs a name for the pipe.
    pub(super) fn procsub_fd(&mut self, node: Arc<Node>, out: bool) -> Result<super::io::Fd, String> {
        let (r, w) = crate::sys::pipe(65536).map_err(|e| format!("process substitution: {e}"))?;
        let (mine, theirs) = if out { (w, r) } else { (r, w) };
        self.start_procsub(node, theirs, out);
        Ok(super::io::Fd::from_handle(mine))
    }

    /// The command of a process substitution, with `theirs` as its output (its
    /// input if `out`).
    fn start_procsub(&mut self, node: Arc<Node>, theirs: std::os::windows::io::OwnedHandle, out: bool) {
        let mut sub = self.subshell();
        sub.trace_depth += 1;
        let signal = Arc::new(qcore::signals::Signal::new());
        let view = qcore::signals::view().beside(signal.clone());
        let pid = sub.own_pid();
        // Shell code: the stack pipeline stages get.
        let job = std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
            qcore::signals::set_view(view);
            let fd = super::io::Fd::from_handle(theirs);
            if out {
                sub.fds.set(0, Some(fd));
            } else {
                sub.fds.set(1, Some(fd));
            }
            let r = sub.run(&node);
            let (st, _) = sub.finish(r);
            drop(sub);
            super::exec::flush_pending_io();
            st
        });
        // $! is its number, for `wait $!`.
        if let Ok(h) = job {
            self.add_procsub(pid, super::exec::JobKind::Thread(Some(h), signal));
        }
    }

    // ------------------------------------------------------------ [[ ]]

    /// `set -x` for one test of a `[[ ]]`.
    fn trace_cond(&mut self, not: bool, words: &[&str]) {
        if self.opts.xtrace {
            let words: Vec<&str> = words.iter().map(|w| if w.is_empty() { "''" } else { w }).collect();
            self.trace(&format!("[[ {}{} ]]", if not { "! " } else { "" }, words.join(" ")));
        }
    }

    pub fn eval_cond(&mut self, c: &CondExpr) -> Result<bool, Ctl> {
        self.eval_cond_as(c, false)
    }

    /// `not`: a `!` is before it (for `set -x`).
    fn eval_cond_as(&mut self, c: &CondExpr, not: bool) -> Result<bool, Ctl> {
        match c {
            CondExpr::Not(a) => Ok(!self.eval_cond_as(a, !not)?),
            CondExpr::Group(a) => self.eval_cond_as(a, not),
            CondExpr::And(a, b) => Ok(self.eval_cond(a)? && self.eval_cond(b)?),
            CondExpr::Or(a, b) => {
                if self.eval_cond(a)? {
                    return Ok(true);
                }
                self.cond_status = 1;
                self.eval_cond(b)
            }
            CondExpr::Word(w) => {
                let v = self.expand_word_str(w)?;
                self.trace_cond(not, &["-n", &v]);
                Ok(!v.is_empty())
            }
            CondExpr::Unary(op, w) => {
                let v = self.expand_word_str(w)?;
                self.trace_cond(not, &[op, &v]);
                Ok(match op.as_str() {
                    "-z" => v.is_empty(),
                    "-n" => !v.is_empty(),
                    "-v" => self.is_set_expr(&v),
                    "-o" => self.option_on(&v),
                    "-t" => {
                        let n: usize = v.parse().unwrap_or(99);
                        self.fds.get(n).is_some_and(|f| f.is_console())
                    }
                    _ => {
                        let args = vec!["test".to_string(), op.clone(), v];
                        self.run_test(&args) == 0
                    }
                })
            }
            CondExpr::Binary(op, a, b) => {
                let number = matches!(op.as_str(), "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge");
                let left = if number { super::parser::Parser::arith_word(a) } else { std::borrow::Cow::Borrowed(a) };
                let l = self.expand_word_str(&left)?;
                match op.as_str() {
                    "==" | "=" | "!=" => {
                        self.trace_pattern = self.opts.xtrace;
                        let pat = self.expand_pattern(b);
                        self.trace_pattern = false;
                        let pat = pat?;
                        self.trace_cond(not, &[&l, op, &pat]);
                        // bash 5.2: [[ == ]] always has extended patterns.
                        let flags = qcore::FnmatchFlags { casefold: self.opts.nocasematch, extglob: true, ..Default::default() };
                        let m = qcore::fnmatch(&pat, &l, flags);
                        Ok(if op == "!=" { !m } else { m })
                    }
                    "=~" => {
                        let re = self.expand_regex_word(b)?;
                        self.trace_cond(not, &[&l, op, &re]);
                        self.regex_match(&l, &re)
                    }
                    "<" | ">" => {
                        let r = self.expand_word_str(b)?;
                        self.trace_cond(not, &[&l, op, &r]);
                        Ok(if op == "<" { l < r } else { l > r })
                    }
                    _ if number => {
                        let r = self.expand_word_str(&super::parser::Parser::arith_word(b))?;
                        if self.opts.xtrace {
                            let plain = |s: &str| s.replace([super::arith::KEY, super::arith::KEY_END], "");
                            self.trace_cond(not, &[&plain(&l), op, &plain(&r)]);
                        }
                        // An arithmetic error fails the [[ ]] (status 1), as
                        // in bash, without ending the script.
                        let x = match self.arith(&l) {
                            Ok(v) => v,
                            Err(m) => {
                                self.error(format!("[[: {m}"));
                                return Ok(false);
                            }
                        };
                        let y = match self.arith(&r) {
                            Ok(v) => v,
                            Err(m) => {
                                self.error(format!("[[: {m}"));
                                return Ok(false);
                            }
                        };
                        Ok(match op.as_str() {
                            "-eq" => x == y,
                            "-ne" => x != y,
                            "-lt" => x < y,
                            "-le" => x <= y,
                            "-gt" => x > y,
                            _ => x >= y,
                        })
                    }
                    _ => {
                        let r = self.expand_word_str(b)?;
                        self.trace_cond(not, &[&l, op, &r]);
                        let args = vec!["test".to_string(), l, op.clone(), r];
                        Ok(self.run_test(&args) == 0)
                    }
                }
            }
        }
    }

    /// Regex operand of =~: quoted parts are literal (escaped).
    fn expand_regex_word(&mut self, w: &Word) -> Result<String, Ctl> {
        let mut out = String::new();
        fn esc(s: &str, out: &mut String) {
            // (Within [...] they do that already.)
            let mut open = false;
            let mut before = out.chars();
            while let Some(c) = before.next() {
                match c {
                    '\\' if !open => {
                        before.next();
                    }
                    '[' => open = true,
                    ']' => open = false,
                    _ => {}
                }
            }
            for c in s.chars() {
                if "\\.[]()*+?{}|^$".contains(c) && (!open || c == '\\') {
                    out.push('\\');
                }
                out.push(c);
            }
        }
        for p in &w.parts {
            match p {
                WordPart::Lit(s) => out.push_str(s),
                WordPart::Quoted(s) => esc(s, &mut out),
                WordPart::DQuoted(_) => {
                    let s = self.expand_word_str(&Word { raw: None, parts: vec![p.clone()] })?;
                    esc(&s, &mut out);
                }
                _ => {
                    let s = self.expand_word_str(&Word { raw: None, parts: vec![p.clone()] })?;
                    out.push_str(&s);
                }
            }
        }
        Ok(out)
    }

    pub fn option_on(&self, name: &str) -> bool {
        let o = &self.opts;
        match name {
            "errexit" => o.errexit,
            "nounset" => o.nounset,
            "xtrace" => o.xtrace,
            "verbose" => o.verbose,
            "noglob" => o.noglob,
            "noclobber" => o.noclobber,
            "allexport" => o.allexport,
            "noexec" => o.noexec,
            "pipefail" => o.pipefail,
            "monitor" => o.monitor,
            "ignoreeof" => o.ignoreeof,
            "posix" => o.posix,
            // On at a prompt; a script starts without it, as in bash.
            "emacs" => o.emacs,
            "vi" => o.vi,
            "notify" => o.notify,
            "keyword" => o.keyword,
            "privileged" => o.privileged,
            "physical" => o.physical,
            "onecmd" => o.onecmd,
            "hashall" => o.hashall,
            "histexpand" => o.histexpand,
            "interactive" => self.interactive,
            // Always on in qpsh.
            "braceexpand" | "interactive-comments" => true,
            "history" => o.history,
            "errtrace" => o.errtrace,
            "functrace" => o.functrace,
            // Accepted and remembered (set -o nolog).
            other => self.vars.contains_key(&format!("\u{1}seto_{other}")),
        }
    }
}

/// "$@"-like: with no elements, the quoted word disappears ("${a[@]+x}",
/// "${a[@]:1}", "${a[@]#p}" included).
/// How a message calls a parameter: `x`, `$1`.
fn shown_name(pe: &ParamExp) -> String {
    if pe.braces || super::parser::is_name(&pe.name) { pe.name.clone() } else { format!("${}", pe.name) }
}

/// `${#x}`. (Two bytes that came one by one may be one character by now.)
fn char_count(s: &str, c_locale: bool) -> usize {
    if c_locale && !s.is_ascii() {
        return qcore::bytes::raw(s).len();
    }
    if qcore::bytes::has(s) { qcore::bytes::joined(s.to_string()).chars().count() } else { s.chars().count() }
}

fn is_at_expansion(pe: &ParamExp) -> bool {
    !matches!(pe.op, ParamOp::Length | ParamOp::Assign(..) | ParamOp::Error(..))
        && (pe.name == "@" || pe.index.as_ref().is_some_and(|w| w.as_plain().as_deref() == Some("@")))
}

/// Remove the shortest/longest prefix/suffix matching `pat`.
/// ${v^p} family: change the case of the first character (or of every
/// one, `all`) that matches `p` (empty: any), character by character as
/// bash does with towupper/towlower.
fn case_convert(v: &str, op: char, all: bool, pat: &str) -> String {
    let fl = qcore::FnmatchFlags::default();
    let mut out = String::with_capacity(v.len());
    let mut buf = [0u8; 4];
    for (i, c) in v.chars().enumerate() {
        if i > 0 && !all {
            out.push(c);
            continue;
        }
        if !pat.is_empty() && !qcore::fnmatch(pat, c.encode_utf8(&mut buf), fl) {
            out.push(c);
            continue;
        }
        out.push(match op {
            '^' => qcore::upper_char(c),
            ',' => qcore::lower_char(c),
            _ if c.is_lowercase() => qcore::upper_char(c),
            _ => qcore::lower_char(c),
        });
    }
    out
}

#[cfg(test)]
pub fn trim_match(v: &str, pat: &str, prefix: bool, long: bool) -> String {
    trim_match_ext(v, pat, prefix, long, false)
}

pub fn trim_match_ext(v: &str, pat: &str, prefix: bool, long: bool, extglob: bool) -> String {
    let fl = qcore::FnmatchFlags { extglob, ..Default::default() };
    if let Some(s) = qcore::glob::quick_trim(v, pat, prefix, long, fl) {
        return s.to_string();
    }
    let m = qcore::glob::Compiled::new(pat, fl);
    let chars: Vec<char> = v.chars().collect();
    let n = chars.len();
    let rest = |from: usize| chars[from..].iter().collect::<String>();
    let head = |to: usize| chars[..to].iter().collect::<String>();
    if prefix {
        // Every prefix the pattern matches, in one pass.
        let ends = m.prefix_ends(&chars);
        let pick = if long { (0..=n).rev().find(|&e| ends[e]) } else { (0..=n).find(|&e| ends[e]) };
        return match pick {
            Some(e) => rest(e),
            None => v.to_string(),
        };
    }
    if let Some(len) = m.fixed_len() {
        return if len <= n && m.whole(&chars[n - len..]) { head(n - len) } else { v.to_string() };
    }
    let starts: Box<dyn Iterator<Item = usize>> = if long { Box::new(0..=n) } else { Box::new((0..=n).rev()) };
    for i in starts {
        if m.whole(&chars[i..]) {
            return head(i);
        }
    }
    v.to_string()
}

/// What ${v/pattern/replacement} puts in.
pub enum Rep {
    Text(String),
    /// Texts with the match between them.
    Around(Vec<String>),
}

impl Rep {
    fn put(&self, out: &mut String, matched: &str) {
        match self {
            Rep::Text(t) => out.push_str(t),
            Rep::Around(parts) => out.push_str(&parts.join(matched)),
        }
    }
}

/// ${v/pat/rep} family.
#[cfg(test)]
pub fn replace_match(v: &str, pat: &str, rep: &str, all: bool, anchor: u8) -> String {
    replace_match_ext(v, pat, &Rep::Text(rep.into()), all, anchor, false)
}

pub fn replace_match_ext(v: &str, pat: &str, rep: &Rep, all: bool, anchor: u8, extglob: bool) -> String {
    let fl = qcore::FnmatchFlags { extglob, ..Default::default() };
    if let Some(t) = qcore::glob::plain_text(pat, fl).filter(|t| !t.is_empty()) {
        let mut out = String::with_capacity(v.len() + 16);
        let mut at = 0;
        match anchor {
            1 if v.starts_with(t) => {
                rep.put(&mut out, t);
                at = t.len();
            }
            2 if v.ends_with(t) => {
                out.push_str(&v[..v.len() - t.len()]);
                rep.put(&mut out, t);
                at = v.len();
            }
            0 => {
                for (i, _) in v.match_indices(t).take(if all { usize::MAX } else { 1 }) {
                    out.push_str(&v[at..i]);
                    rep.put(&mut out, t);
                    at = i + t.len();
                }
            }
            _ => {}
        }
        out.push_str(&v[at..]);
        return out;
    }
    if anchor == 0 && !pat.is_empty() {
        return replace_all_compiled(v, pat, rep, all, fl);
    }
    let idx: Vec<usize> = v.char_indices().map(|(i, _)| i).chain(std::iter::once(v.len())).collect();
    match anchor {
        1 => {
            for &j in idx.iter().rev() {
                if qcore::fnmatch(pat, &v[..j], fl) {
                    let mut out = String::new();
                    rep.put(&mut out, &v[..j]);
                    return out + &v[j..];
                }
            }
            v.to_string()
        }
        2 => {
            for &i in idx.iter() {
                if qcore::fnmatch(pat, &v[i..], fl) {
                    let mut out = v[..i].to_string();
                    rep.put(&mut out, &v[i..]);
                    return out;
                }
            }
            v.to_string()
        }
        _ => v.to_string(),
    }
}

/// ${v/pat/rep} and ${v//pat/rep}: the longest match at each position,
/// found in one pass per position (a single test for fixed-length
/// patterns), so long strings don't take cubic time.
fn replace_all_compiled(v: &str, pat: &str, rep: &Rep, all: bool, fl: qcore::FnmatchFlags) -> String {
    let m = qcore::glob::Compiled::new(pat, fl);
    let chars: Vec<char> = v.chars().collect();
    let fixed = m.fixed_len();
    let first = m.first_lit();
    let mut out = String::with_capacity(v.len());
    let mut k = 0;
    let mut replaced = false;
    while k < chars.len() {
        if replaced && !all {
            break;
        }
        if first.is_some_and(|c| chars[k] != c) {
            out.push(chars[k]);
            k += 1;
            continue;
        }
        let found = match fixed {
            Some(0) => None,
            Some(n) => (k + n <= chars.len() && m.whole(&chars[k..k + n])).then_some(k + n),
            None => {
                let ends = m.prefix_ends(&chars[k..]);
                // The longest non-empty match.
                (1..ends.len()).rev().find(|&e| ends[e]).map(|e| k + e)
            }
        };
        match found {
            Some(e) => {
                match rep {
                    Rep::Text(t) => out.push_str(t),
                    r => r.put(&mut out, &chars[k..e].iter().collect::<String>()),
                }
                k = e;
                replaced = true;
            }
            None => {
                out.push(chars[k]);
                k += 1;
            }
        }
    }
    out.extend(chars[k..].iter());
    out
}

fn unescape_ansi(v: &str) -> String {
    let mut p = super::parser::Parser::new(&format!("$'{}'", v.replace('\'', "\\'")), 1);
    match p.parse_program() {
        Ok(Node::List(items)) if !items.is_empty() => {
            if let Node::Simple { words, .. } = &items[0].0 {
                if let Some(WordPart::Quoted(s)) = words.first().and_then(|w| w.parts.first()) {
                    return s.clone();
                }
            }
            v.to_string()
        }
        _ => v.to_string(),
    }
}

// ------------------------------------------------------------ brace expansion

#[derive(Clone)]
enum Tok {
    C(char),
    P(WordPart),
}

pub fn has_braces(w: &Word) -> bool {
    w.parts.iter().any(|p| matches!(p, WordPart::Lit(s) if s.contains('{') && (s.contains(',') || s.contains(".."))))
        || (w.parts.iter().any(|p| matches!(p, WordPart::Lit(s) if s.contains('{')))
            && w.parts.iter().any(|p| matches!(p, WordPart::Lit(s) if s.contains('}'))))
}

pub fn brace_expand(w: &Word) -> Vec<Word> {
    let mut toks = Vec::new();
    for p in &w.parts {
        match p {
            WordPart::Lit(s) => toks.extend(s.chars().map(Tok::C)),
            other => toks.push(Tok::P(other.clone())),
        }
    }
    let mut out = Vec::new();
    for t in expand_toks(&toks, 0) {
        out.push(rebuild(&t));
    }
    out
}

fn rebuild(toks: &[Tok]) -> Word {
    let mut parts = Vec::new();
    let mut lit = String::new();
    let mut toks = toks.iter().peekable();
    while let Some(t) = toks.next() {
        match t {
            // $x{1,2} is $x1 $x2.
            Tok::P(WordPart::Bare(name)) => {
                let mut name = name.clone();
                while let Some(Tok::C(c)) = toks.next_if(|t| matches!(t, Tok::C(c) if c.is_ascii_alphanumeric() || *c == '_')) {
                    name.push(*c);
                }
                if !lit.is_empty() {
                    parts.push(WordPart::Lit(std::mem::take(&mut lit)));
                }
                parts.push(WordPart::Param(Box::new(ParamExp { name, index: None, indirect: false, braces: false, op: ParamOp::Plain })));
            }
            Tok::C(c) => lit.push(*c),
            Tok::P(p) => {
                if !lit.is_empty() {
                    parts.push(WordPart::Lit(std::mem::take(&mut lit)));
                }
                parts.push(p.clone());
            }
        }
    }
    if !lit.is_empty() {
        parts.push(WordPart::Lit(lit));
    }
    Word { parts, raw: None }
}

fn expand_toks(toks: &[Tok], depth: u32) -> Vec<Vec<Tok>> {
    if depth > 32 {
        return vec![toks.to_vec()];
    }
    // find first '{' with a matching '}' that forms a valid brace expr
    let mut i = 0;
    while i < toks.len() {
        if let Tok::C('{') = toks[i] {
            // find matching close and top-level commas
            let mut d = 0;
            let mut commas = Vec::new();
            let mut close = None;
            for (j, t) in toks.iter().enumerate().skip(i + 1) {
                match t {
                    Tok::C('{') => d += 1,
                    Tok::C('}') => {
                        if d == 0 {
                            close = Some(j);
                            break;
                        }
                        d -= 1;
                    }
                    Tok::C(',') if d == 0 => commas.push(j),
                    _ => {}
                }
            }
            if let Some(cl) = close {
                let pre = &toks[..i];
                let post = &toks[cl + 1..];
                let mut alts: Vec<Vec<Tok>> = Vec::new();
                let mut listed = true;
                if !commas.is_empty() {
                    let mut st = i + 1;
                    for &c in &commas {
                        alts.push(toks[st..c].to_vec());
                        st = c + 1;
                    }
                    alts.push(toks[st..cl].to_vec());
                } else if let Some(seq) = sequence(&toks[i + 1..cl]) {
                    listed = false;
                    alts = seq.into_iter().map(|s| s.chars().map(Tok::C).collect()).collect();
                } else {
                    i += 1;
                    continue;
                }
                let mut out = Vec::new();
                // (An empty one among them stays a word.)
                for a in alts.iter_mut().filter(|a| a.is_empty() && pre.is_empty() && post.is_empty() && !listed) {
                    a.push(Tok::P(WordPart::Quoted(String::new())));
                }
                let posts = expand_toks(post, depth + 1);
                for a in alts {
                    for ae in expand_toks(&a, depth + 1) {
                        for p in &posts {
                            let mut v = pre.to_vec();
                            v.extend(ae.iter().cloned());
                            v.extend(p.iter().cloned());
                            out.push(v);
                        }
                    }
                }
                return out;
            }
        }
        i += 1;
    }
    vec![toks.to_vec()]
}

/// {a..b[..step]} for integers or single characters.
fn sequence(toks: &[Tok]) -> Option<Vec<String>> {
    let mut s = String::new();
    for t in toks {
        match t {
            Tok::C(c) => s.push(*c),
            Tok::P(_) => return None,
        }
    }
    let parts: Vec<&str> = s.split("..").collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let step: i64 = if parts.len() == 3 { parts[2].parse().ok()? } else { 1 };
    let step = step.unsigned_abs().max(1) as i64;
    if let (Ok(a), Ok(b)) = (parts[0].parse::<i64>(), parts[1].parse::<i64>()) {
        let width = if (parts[0].starts_with('0') && parts[0].len() > 1) || (parts[1].starts_with('0') && parts[1].len() > 1) {
            parts[0].len().max(parts[1].len())
        } else {
            0
        };
        let mut v = Vec::new();
        let mut x = a;
        // (Also from one end of the 64 bits to the other.)
        let n = (a.abs_diff(b) / step.unsigned_abs().max(1)).min(999_999) + 1;
        for _ in 0..n {
            v.push(if width > 0 { format!("{:0width$}", x, width = width) } else { x.to_string() });
            x = x.wrapping_add(if a <= b { step } else { step.wrapping_neg() });
        }
        return Some(v);
    }
    let (ca, cb) = (parts[0].chars().collect::<Vec<_>>(), parts[1].chars().collect::<Vec<_>>());
    if ca.len() == 1 && cb.len() == 1 && ca[0].is_ascii_alphabetic() && cb[0].is_ascii_alphabetic() {
        let (a, b) = (ca[0] as i64, cb[0] as i64);
        let mut v = Vec::new();
        let mut x = a;
        loop {
            // (A backslash quotes the nothing after it, so nothing is left of it.)
            v.push(if x == '\\' as i64 { String::new() } else { ((x as u8) as char).to_string() });
            if x == b {
                break;
            }
            x += if a <= b { step } else { -step };
            if (a <= b && x > b) || (a > b && x < b) {
                break;
            }
        }
        return Some(v);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims() {
        assert_eq!(trim_match("foo.tar.gz", "*.", true, false), "tar.gz");
        assert_eq!(trim_match("foo.tar.gz", "*.", true, true), "gz");
        assert_eq!(trim_match("foo.tar.gz", ".*", false, false), "foo.tar");
        assert_eq!(trim_match("foo.tar.gz", ".*", false, true), "foo");
        assert_eq!(replace_match("aXbXc", "X", "-", false, 0), "a-bXc");
        assert_eq!(replace_match("aXbXc", "X", "-", true, 0), "a-b-c");
        assert_eq!(replace_match("abc", "a", "Z", false, 1), "Zbc");
        assert_eq!(replace_match("abc", "c", "Z", false, 2), "abZ");
        assert_eq!(replace_match("a.b.c", ".", "", true, 0), "abc");
    }

    #[test]
    fn braces() {
        let w = Word::lit("a{b,c}d");
        let out: Vec<String> = brace_expand(&w).iter().map(|w| w.as_plain().unwrap()).collect();
        assert_eq!(out, vec!["abd", "acd"]);
        let w = Word::lit("{1..3}");
        let out: Vec<String> = brace_expand(&w).iter().map(|w| w.as_plain().unwrap()).collect();
        assert_eq!(out, vec!["1", "2", "3"]);
        let w = Word::lit("x{a,b{1,2}}");
        let out: Vec<String> = brace_expand(&w).iter().map(|w| w.as_plain().unwrap()).collect();
        assert_eq!(out, vec!["xa", "xb1", "xb2"]);
        let w = Word::lit("{}");
        assert_eq!(brace_expand(&w).len(), 1);
    }
}

// ------------------------------------------------------------ [[ =~ ]]

impl Shell {
    /// ERE match for `[[ s =~ re ]]`; sets BASH_REMATCH.
    pub fn regex_match(&mut self, s: &str, re: &str) -> Result<bool, Ctl> {
        let icase = self.opts.nocasematch;
        let rx = match self.regexes.iter().find(|r| r.0 == re && r.1 == icase) {
            Some(r) => r.2.clone(),
            None => {
                use qregex::{Config, LeadingRepeat, Regex, Syntax};
                let cfg = Config { syntax: Syntax::Extended, icase, lone_paren: true, leading_repeat: LeadingRepeat::Error, ..Default::default() };
                match Regex::with_config(&[re], &cfg) {
                    Ok(r) => {
                        // The ones of a loop's body.
                        self.regexes.truncate(7);
                        self.regexes.insert(0, (re.to_string(), icase, r.clone()));
                        r
                    }
                    Err(e) => {
                        self.error(format!("[[: invalid regular expression `{re}': {e}"));
                        self.cond_status = 2;
                        return Ok(false);
                    }
                }
            }
        };
        match rx.captures_at(s.as_bytes(), 0) {
            Some(caps) => {
                let items: Vec<String> = caps
                    .iter()
                    .map(|c| c.map(|(a, b)| String::from_utf8_lossy(&s.as_bytes()[a..b]).into_owned()).unwrap_or_default())
                    .collect();
                let _ = self.set_array("BASH_REMATCH", items);
                Ok(true)
            }
            None => {
                let _ = self.set_array("BASH_REMATCH", Vec::new());
                Ok(false)
            }
        }
    }
}
