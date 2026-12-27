//! Variable references and built-in functions.

use crate::ar;
use crate::state::*;
use std::sync::Arc;

const FUNCS: &[&str] = &[
    "subst", "patsubst", "strip", "findstring", "filter", "filter-out", "sort", "word", "wordlist", "words", "firstword",
    "lastword", "dir", "notdir", "suffix", "basename", "addsuffix", "addprefix", "join", "wildcard", "realpath", "abspath",
    "if", "or", "and", "intcmp", "foreach", "let", "call", "value", "eval", "origin", "flavor", "shell", "error", "warning",
    "info", "file",
];

/// Find the index of the closing delimiter matching an opening one at
/// `start` (which is just after the opener). Counts only the same type.
pub fn find_close(b: &[u8], start: usize, open: u8, close: u8) -> Option<usize> {
    let mut depth = 1;
    let mut i = start;
    while i < b.len() {
        if b[i] == open {
            depth += 1;
        } else if b[i] == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Split function arguments at top-level commas (at most `max` pieces).
pub fn split_args(s: &str, max: usize) -> Vec<&str> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut depth_p = 0i32;
    let mut depth_b = 0i32;
    let mut start = 0;
    for i in 0..b.len() {
        match b[i] {
            b'(' => depth_p += 1,
            b')' => depth_p -= 1,
            b'{' => depth_b += 1,
            b'}' => depth_b -= 1,
            b',' if depth_p == 0 && depth_b == 0 && out.len() + 1 < max => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

fn dir_of(w: &str) -> String {
    match w.rfind(['/', '\\']) {
        Some(i) => w[..=i].to_string(),
        None => "./".to_string(),
    }
}

fn notdir_of(w: &str) -> &str {
    match w.rfind(['/', '\\']) {
        Some(i) => &w[i + 1..],
        None => w,
    }
}

fn suffix_of(w: &str) -> Option<&str> {
    let nd = notdir_of(w);
    nd.rfind('.').map(|i| &nd[i..])
}

fn basename_of(w: &str) -> &str {
    let nd_start = w.len() - notdir_of(w).len();
    match w[nd_start..].rfind('.') {
        Some(i) => &w[..nd_start + i],
        None => w,
    }
}

fn join_words<'a>(it: impl Iterator<Item = &'a str>) -> String {
    let mut s = String::new();
    for w in it {
        if !s.is_empty() {
            s.push(' ');
        }
        s.push_str(w);
    }
    s
}

/// `$(patsubst)` on one word.
pub fn patsubst_word(pat: &str, rep: &str, w: &str) -> String {
    match find_percent(pat) {
        None => {
            if w == pat {
                rep.to_string()
            } else {
                w.to_string()
            }
        }
        Some(_) => match pattern_match(pat, w) {
            Some(stem) => {
                if find_percent(rep).is_some() {
                    subst_percent(rep, stem)
                } else {
                    rep.to_string()
                }
            }
            None => w.to_string(),
        },
    }
}

impl Make {
    pub fn expand(&mut self, s: &str) -> String {
        if !s.contains('$') {
            return s.to_string();
        }
        let mut out = String::with_capacity(s.len() + 16);
        self.expand_into(s, &mut out);
        out
    }

    pub fn expand_into(&mut self, s: &str, out: &mut String) {
        // A function that never stops calling itself: an error, not a
        // stack overflow (GNU make crashes).
        if qcore::stack_low() {
            if self.fatal.is_none() {
                self.fatal = Some(format!("{}: *** Recursion too deep while expanding (a function or variable that keeps calling itself).  Stop.", self.here()));
            }
            return;
        }
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let Some(off) = b[i..].iter().position(|&c| c == b'$') else {
                out.push_str(&s[i..]);
                return;
            };
            out.push_str(&s[i..i + off]);
            i += off + 1;
            if i >= b.len() {
                return;
            }
            match b[i] {
                b'$' => {
                    out.push('$');
                    i += 1;
                }
                b'(' | b'{' => {
                    let (open, close) = if b[i] == b'(' { (b'(', b')') } else { (b'{', b'}') };
                    match find_close(b, i + 1, open, close) {
                        Some(j) => {
                            let content = &s[i + 1..j];
                            self.expand_ref(content, out);
                            i = j + 1;
                        }
                        None => {
                            if self.fatal.is_none() {
                                self.fatal = Some(format!("{}: *** unterminated variable reference.  Stop.", self.here()));
                            }
                            return;
                        }
                    }
                }
                _ => {
                    let c = s[i..].chars().next().unwrap();
                    let mut buf = [0u8; 4];
                    let name: &str = c.encode_utf8(&mut buf);
                    let name = name.to_string();
                    self.var_value_into(&name, out);
                    i += c.len_utf8();
                }
            }
        }
    }

    fn expand_ref(&mut self, content: &str, out: &mut String) {
        // Function call?
        let fname_end = content.find([' ', '\t']).unwrap_or(content.len());
        let fname = &content[..fname_end];
        if fname_end < content.len() && FUNCS.contains(&fname) {
            let args = content[fname_end..].trim_start_matches([' ', '\t']);
            self.call_func(fname, args, out);
            return;
        }
        // What is inside is expanded before it is looked at: in $(var:$(p))
        // the `a=b` can come from p.
        let expanded;
        let content = if content.contains('$') {
            expanded = self.expand(content);
            expanded.as_str()
        } else {
            content
        };
        // Substitution reference $(var:a=b).
        if let Some((name, (from, to))) = content.split_once(':').and_then(|(n, r)| Some((n, r.split_once('=')?))) {
            let mut val = String::new();
            self.var_value_into(name, &mut val);
            let (pat, rep) = if find_percent(from).is_some() { (from.to_string(), to.to_string()) } else { (format!("%{from}"), format!("%{to}")) };
            out.push_str(&join_words(words(&val).map(|w| patsubst_word(&pat, &rep, w)).collect::<Vec<_>>().iter().map(|s| s.as_str())));
            return;
        }
        self.var_value_into(content, out);
    }

    /// Look up a variable: locals, automatics, target scope, globals.
    /// Returns (raw value pieces, recursive) — appends are resolved.
    pub fn lookup(&self, name: &str) -> Option<(String, bool)> {
        let mut pieces = self.lookup_pieces(name)?;
        if pieces.len() == 1 {
            return pieces.pop();
        }
        let recursive = pieces.iter().any(|(_, r)| *r);
        let mut v = String::new();
        for (a, r) in pieces {
            if !v.is_empty() {
                v.push(' ');
            }
            if recursive && !r {
                // Expanded already: any `$` left is a plain character.
                v.push_str(&a.replace('$', "$$"));
            } else {
                v.push_str(&a);
            }
        }
        Some((v, recursive))
    }

    /// The same, with what target-specific `+=` adds as separate pieces.
    fn lookup_pieces(&self, name: &str) -> Option<Vec<(String, bool)>> {
        for (k, v) in self.locals.iter().rev() {
            if k == name {
                return Some(vec![(v.clone(), false)]);
            }
        }
        if let Some(a) = &self.auto {
            if let Some(v) = auto_var(a, name) {
                return Some(vec![(v, false)]);
            }
        }
        // Target-specific scopes, innermost first; `+=` appends to outer.
        let mut appends: Vec<(&str, bool)> = Vec::new();
        let mut base: Option<(String, bool)> = None;
        for t in &self.scope {
            if let Some(d) = t.get(name) {
                if d.append {
                    appends.push((&d.value, d.recursive));
                    continue;
                }
                if d.cond {
                    // ?= : only if nothing further out defines it.
                    let outer = self.scope.iter().skip_while(|x| !Arc::ptr_eq(x, t)).skip(1).any(|x| x.get(name).is_some()) || self.vars.contains_key(name);
                    if outer {
                        continue;
                    }
                }
                base = Some((d.value.clone(), d.recursive));
                break;
            }
        }
        if base.is_none() {
            // (A recipe doesn't see the private ones.)
            if let Some(d) = self.vars.get(name).filter(|d| !d.private || self.auto.is_none()) {
                // A command-line value beats target-specific assignments
                // that are not `override`.
                base = Some((d.value.clone(), d.recursive));
            }
        }
        if appends.is_empty() {
            return base.or_else(|| Some((self.special(name)?, false))).map(|b| vec![b]);
        }
        Some(base.into_iter().chain(appends.into_iter().rev().map(|(a, r)| (a.to_string(), r))).collect())
    }

    /// Variables that make itself knows the value of.
    fn special(&self, name: &str) -> Option<String> {
        match name {
            ".DEFAULT_GOAL" => self.default_goal.clone(),
            ".VARIABLES" => {
                let mut names: Vec<&str> = self.vars.keys().map(|k| k.as_str()).filter(|k| !k.starts_with('\u{1}')).collect();
                names.sort_unstable();
                Some(names.join(" "))
            }
            _ => None,
        }
    }

    pub fn var_value_into(&mut self, name: &str, out: &mut String) {
        let Some(pieces) = self.lookup_pieces(name) else {
            if self.opts.warn_undefined {
                self.err(&format!("{}: warning: undefined variable '{name}'", self.here()));
            }
            return;
        };
        if !pieces.iter().any(|(v, recursive)| *recursive && v.contains('$')) {
            push_pieces(out, pieces.iter().map(|(v, _)| v.as_str()));
            return;
        }
        if self.expanding.iter().any(|e| e == name) {
            if self.fatal.is_none() {
                // GNU names the variable's definition.
                let at = self.vars.get(name).and_then(|d| d.at.clone()).map(|(f, l)| format!("{f}:{l}")).unwrap_or_else(|| self.here());
                self.fatal = Some(format!("{at}: *** Recursive variable '{name}' references itself (eventually).  Stop."));
            }
            return;
        }
        self.expanding.push(name.to_string());
        if let [(v, _)] = pieces.as_slice() {
            self.expand_into(v, out);
        } else {
            // Each is expanded by itself: no space after an empty one.
            let done: Vec<String> = pieces.into_iter().map(|(v, recursive)| if recursive { self.expand(&v) } else { v }).collect();
            push_pieces(out, done.iter().map(|s| s.as_str()));
        }
        self.expanding.pop();
    }

    pub fn var(&mut self, name: &str) -> String {
        let mut s = String::new();
        self.var_value_into(name, &mut s);
        s
    }

    fn call_func(&mut self, f: &str, args: &str, out: &mut String) {
        self.depth += 1;
        if self.depth > 2000 {
            self.fatal.get_or_insert_with(|| "*** function nesting too deep.  Stop.".into());
            self.depth -= 1;
            return;
        }
        self.call_func_inner(f, args, out);
        self.depth -= 1;
    }

    fn call_func_inner(&mut self, f: &str, args: &str, out: &mut String) {
        match f {
            "subst" => {
                let a = split_args(args, 3);
                if a.len() < 3 {
                    return self.bad_args(f);
                }
                let from = self.expand(a[0]);
                let to = self.expand(a[1]);
                let text = self.expand(a[2]);
                if from.is_empty() {
                    out.push_str(&text);
                    out.push_str(&to);
                } else {
                    out.push_str(&text.replace(&from, &to));
                }
            }
            "patsubst" => {
                let a = split_args(args, 3);
                if a.len() < 3 {
                    return self.bad_args(f);
                }
                let pat = self.expand(a[0]);
                let rep = self.expand(a[1]);
                let text = self.expand(a[2]);
                let r: Vec<String> = words(&text).map(|w| patsubst_word(&pat, &rep, w)).collect();
                out.push_str(&r.join(" "));
            }
            "strip" => {
                let t = self.expand(args);
                out.push_str(&join_words(words(&t)));
            }
            "findstring" => {
                let a = split_args(args, 2);
                if a.len() < 2 {
                    return self.bad_args(f);
                }
                let find = self.expand(a[0]);
                let inp = self.expand(a[1]);
                if inp.contains(&find) {
                    out.push_str(&find);
                }
            }
            "filter" | "filter-out" => {
                let a = split_args(args, 2);
                if a.len() < 2 {
                    return self.bad_args(f);
                }
                let pats = self.expand(a[0]);
                let text = self.expand(a[1]);
                let pats: Vec<&str> = words(&pats).collect();
                let keep = f == "filter";
                out.push_str(&join_words(words(&text).filter(|w| pats.iter().any(|p| pattern_match(p, w).is_some()) == keep)));
            }
            "sort" => {
                let t = self.expand(args);
                let mut v: Vec<&str> = words(&t).collect();
                v.sort_unstable();
                v.dedup();
                out.push_str(&v.join(" "));
            }
            "word" => {
                let a = split_args(args, 2);
                if a.len() < 2 {
                    return self.bad_args(f);
                }
                let n = self.expand(a[0]);
                let text = self.expand(a[1]);
                match n.trim().parse::<usize>() {
                    Ok(0) => self.fatal_at("first argument to 'word' function must be greater than 0"),
                    Ok(n) => {
                        if let Some(w) = words(&text).nth(n - 1) {
                            out.push_str(w);
                        }
                    }
                    Err(_) => self.fatal_at(&format!("non-numeric first argument to 'word' function: '{}'", n.trim())),
                }
            }
            "wordlist" => {
                let a = split_args(args, 3);
                if a.len() < 3 {
                    return self.bad_args(f);
                }
                let s = self.expand(a[0]).trim().parse::<usize>().unwrap_or(1).max(1);
                let e = self.expand(a[1]).trim().parse::<usize>().unwrap_or(0);
                let text = self.expand(a[2]);
                if e >= s {
                    out.push_str(&join_words(words(&text).skip(s - 1).take(e + 1 - s)));
                }
            }
            "words" => {
                let t = self.expand(args);
                out.push_str(&words(&t).count().to_string());
            }
            "firstword" => {
                let t = self.expand(args);
                if let Some(w) = words(&t).next() {
                    out.push_str(w);
                }
            }
            "lastword" => {
                let t = self.expand(args);
                if let Some(w) = words(&t).last() {
                    out.push_str(w);
                }
            }
            "dir" => {
                let t = self.expand(args);
                let v: Vec<String> = words(&t).map(dir_of).collect();
                out.push_str(&v.join(" "));
            }
            "notdir" => {
                let t = self.expand(args);
                out.push_str(&join_words(words(&t).map(notdir_of)));
            }
            "suffix" => {
                let t = self.expand(args);
                out.push_str(&join_words(words(&t).filter_map(suffix_of)));
            }
            "basename" => {
                let t = self.expand(args);
                out.push_str(&join_words(words(&t).map(basename_of)));
            }
            "addsuffix" | "addprefix" => {
                let a = split_args(args, 2);
                if a.len() < 2 {
                    return self.bad_args(f);
                }
                let x = self.expand(a[0]);
                let text = self.expand(a[1]);
                let v: Vec<String> = words(&text).map(|w| if f == "addsuffix" { format!("{w}{x}") } else { format!("{x}{w}") }).collect();
                out.push_str(&v.join(" "));
            }
            "join" => {
                let a = split_args(args, 2);
                if a.len() < 2 {
                    return self.bad_args(f);
                }
                let x = self.expand(a[0]);
                let y = self.expand(a[1]);
                let xv: Vec<&str> = words(&x).collect();
                let yv: Vec<&str> = words(&y).collect();
                let n = xv.len().max(yv.len());
                let v: Vec<String> = (0..n).map(|i| format!("{}{}", xv.get(i).unwrap_or(&""), yv.get(i).unwrap_or(&""))).collect();
                out.push_str(&v.join(" "));
            }
            "wildcard" => {
                let t = self.expand(args);
                let mut res: Vec<String> = Vec::new();
                for p in words(&t) {
                    res.extend(self.glob(p));
                }
                out.push_str(&res.join(" "));
            }
            "realpath" | "abspath" => {
                let t = self.expand(args);
                let mut res = Vec::new();
                for w in words(&t) {
                    let p = self.resolve_path(w);
                    if f == "realpath" {
                        match std::fs::canonicalize(&p) {
                            Ok(c) => res.push(qcore::display_path(&c)),
                            Err(_) => continue,
                        }
                    } else {
                        res.push(qcore::normalize(&qcore::display_path(&p)));
                    }
                }
                out.push_str(&res.join(" "));
            }
            "if" => {
                let a = split_args(args, 3);
                let c = self.expand(a[0].trim());
                if !c.trim().is_empty() {
                    if let Some(t) = a.get(1) {
                        self.expand_into(t, out);
                    }
                } else if let Some(e) = a.get(2) {
                    self.expand_into(e, out);
                }
            }
            "or" => {
                for a in split_args(args, usize::MAX) {
                    let v = self.expand(a.trim());
                    if !v.is_empty() {
                        out.push_str(&v);
                        return;
                    }
                }
            }
            "and" => {
                let mut last = String::new();
                for a in split_args(args, usize::MAX) {
                    last = self.expand(a.trim());
                    if last.is_empty() {
                        return;
                    }
                }
                out.push_str(&last);
            }
            "intcmp" => {
                let a = split_args(args, 5);
                if a.len() < 2 {
                    return self.bad_args(f);
                }
                let x: i128 = self.expand(a[0]).trim().parse().unwrap_or(0);
                let y: i128 = self.expand(a[1]).trim().parse().unwrap_or(0);
                if a.len() == 2 {
                    if x == y {
                        out.push_str(&x.to_string());
                    }
                    return;
                }
                // lt-part, eq-part (default empty), gt-part (default eq-part).
                let pick = match x.cmp(&y) {
                    std::cmp::Ordering::Less => a.get(2).copied(),
                    std::cmp::Ordering::Equal => a.get(3).copied(),
                    std::cmp::Ordering::Greater => a.get(4).or(a.get(3)).copied(),
                };
                if let Some(p) = pick {
                    self.expand_into(p, out);
                }
            }
            "foreach" => {
                let a = split_args(args, 3);
                if a.len() < 3 {
                    return self.bad_args(f);
                }
                let var = self.expand(a[0].trim());
                let list = self.expand(a[1]);
                let mut first = true;
                for w in words(&list) {
                    self.locals.push((var.clone(), w.to_string()));
                    if !first {
                        out.push(' ');
                    }
                    self.expand_into(a[2], out);
                    first = false;
                    self.locals.pop();
                }
            }
            "let" => {
                let a = split_args(args, 3);
                if a.len() < 3 {
                    return self.bad_args(f);
                }
                let names = self.expand(a[0]);
                let list = self.expand(a[1]);
                let names: Vec<&str> = words(&names).collect();
                let vals: Vec<&str> = words(&list).collect();
                let n = self.locals.len();
                for (i, nm) in names.iter().enumerate() {
                    let v = if i + 1 == names.len() { vals.get(i..).map(|r| r.join(" ")).unwrap_or_default() } else { vals.get(i).map(|s| s.to_string()).unwrap_or_default() };
                    self.locals.push((nm.to_string(), v));
                }
                self.expand_into(a[2], out);
                self.locals.truncate(n);
            }
            "call" => {
                let a = split_args(args, usize::MAX);
                let name = self.expand(a[0].trim());
                let vals: Vec<String> = a[1..].iter().map(|x| self.expand(x)).collect();
                let n = self.locals.len();
                self.locals.push(("0".into(), name.clone()));
                for (i, v) in vals.iter().enumerate() {
                    self.locals.push(((i + 1).to_string(), v.clone()));
                }
                // Hide outer $(N) beyond our arguments.
                for i in vals.len() + 1..10 {
                    self.locals.push((i.to_string(), String::new()));
                }
                if FUNCS.contains(&name.as_str()) {
                    let joined = vals.join(",");
                    self.call_func(&name, &joined, out);
                } else if let Some((body, recursive)) = self.lookup(&name) {
                    if recursive {
                        if self.expanding.iter().filter(|e| **e == name).count() > 200 {
                            self.fatal_at(&format!("Recursive variable '{name}' references itself (eventually)"));
                        } else {
                            self.expanding.push(String::new());
                            self.expand_into(&body, out);
                            self.expanding.pop();
                        }
                    } else {
                        out.push_str(&body);
                    }
                }
                self.locals.truncate(n);
            }
            "value" => {
                let name = self.expand(args.trim());
                if let Some((v, _)) = self.lookup(&name) {
                    out.push_str(&v);
                }
            }
            "eval" => {
                let text = self.expand(args);
                let pos = self.pos.clone();
                if let Err(e) = self.parse_text(&text, pos.0.clone(), pos.1) {
                    self.fatal.get_or_insert(e.0);
                }
                self.pos = pos;
            }
            "origin" => {
                let name = self.expand(args.trim());
                let o = if self.locals.iter().any(|(k, _)| *k == name) {
                    "automatic"
                } else if self.auto.is_some() && auto_var(self.auto.as_ref().unwrap(), &name).is_some() {
                    "automatic"
                } else if let Some(d) = self.vars.get(&name) {
                    d.origin.name()
                } else {
                    "undefined"
                };
                out.push_str(o);
            }
            "flavor" => {
                let name = self.expand(args.trim());
                out.push_str(match self.lookup(&name) {
                    None => "undefined",
                    Some((_, true)) => "recursive",
                    Some((_, false)) => "simple",
                });
            }
            "shell" => {
                let cmd = self.expand(args);
                let (o, st) = self.run_shell(&cmd);
                self.vars.insert(".SHELLSTATUS".into(), VarDef::new(st.to_string(), false, Origin::Automatic));
                out.push_str(&o);
            }
            "error" => {
                let m = self.expand(args);
                let here = self.here();
                self.fatal.get_or_insert_with(|| format!("{here}: *** {m}.  Stop."));
            }
            "warning" => {
                let m = self.expand(args);
                self.host.write_err(format!("{}: {m}\n", self.here()).as_bytes());
            }
            "info" => {
                let m = self.expand(args);
                self.host.write_out(format!("{m}\n").as_bytes());
            }
            "file" => {
                let a = split_args(args, 2);
                let spec = self.expand(a[0]);
                let spec = spec.trim();
                let text = a.get(1).map(|t| self.expand(t));
                let (mode, name) = if let Some(n) = spec.strip_prefix(">>") {
                    (">>", n.trim())
                } else if let Some(n) = spec.strip_prefix('>') {
                    (">", n.trim())
                } else if let Some(n) = spec.strip_prefix('<') {
                    ("<", n.trim())
                } else {
                    ("?", spec)
                };
                let p = self.resolve_path(name);
                match mode {
                    "<" => {
                        if let Ok(s) = std::fs::read_to_string(&p) {
                            out.push_str(s.strip_suffix('\n').unwrap_or(&s));
                        }
                    }
                    ">" | ">>" => {
                        use std::io::Write;
                        let r = std::fs::OpenOptions::new().create(true).write(true).append(mode == ">>").truncate(mode == ">").open(&p).and_then(|mut fh| {
                            if let Some(t) = &text {
                                fh.write_all(t.as_bytes())?;
                                if !t.ends_with('\n') {
                                    fh.write_all(b"\n")?;
                                }
                            }
                            Ok(())
                        });
                        if let Err(e) = r {
                            self.fatal_at(&format!("open: {name}: {}", qcore::strerror(&e)));
                        }
                        self.forget_mtime(name);
                    }
                    _ => self.fatal_at(&format!("file: invalid file operation: {spec}")),
                }
            }
            _ => {}
        }
    }

    fn bad_args(&mut self, f: &str) {
        self.fatal_at(&format!("insufficient number of arguments to function '{f}'"));
    }

    pub fn fatal_at(&mut self, m: &str) {
        if self.fatal.is_none() {
            self.fatal = Some(format!("{}: *** {m}.  Stop.", self.here()));
        }
    }

    pub fn glob(&self, pat: &str) -> Vec<String> {
        if !qcore::has_glob_meta(pat) {
            return if self.exists(pat) { vec![pat.to_string()] } else { Vec::new() };
        }
        if let Some((archive, member)) = ar::split(pat) {
            return self.glob(archive).iter().flat_map(|a| self.glob_members(a, member)).collect();
        }
        let mut v = qcore::glob(&self.cwd, pat);
        v.sort();
        v
    }

    /// `lib.a(*.o)`: the members of `archive` that match.
    fn glob_members(&self, archive: &str, pat: &str) -> Vec<String> {
        let mut v: Vec<String> = ar::members(&self.resolve_path(archive)).unwrap_or_default().into_iter().map(|m| m.name).filter(|m| qcore::fnmatch(pat, m, Default::default())).collect();
        v.sort();
        v.dedup();
        v.iter().map(|m| format!("{archive}({m})")).collect()
    }

    /// Run a command for `$(shell)` / `!=`: newlines become spaces.
    pub fn run_shell(&mut self, cmd: &str) -> (String, i32) {
        let shell = self.var("SHELL");
        let flags = self.var(".SHELLFLAGS");
        let env = self.recipe_env();
        let (o, st) = self.host.capture(cmd, &self.cwd, &env, &shell, if flags.is_empty() { "-c" } else { &flags });
        let mut s = String::from_utf8_lossy(&o).into_owned();
        while s.ends_with('\n') {
            s.pop();
        }
        (s.replace('\n', " "), st)
    }
}

pub fn auto_var(a: &Auto, name: &str) -> Option<String> {
    let (base, mode) = match name.len() {
        1 => (name, ' '),
        2 if name.ends_with('D') || name.ends_with('F') => (&name[..1], name.as_bytes()[1] as char),
        _ => return None,
    };
    // Of an archive member, `$@` is the archive and `$%` the member. The
    // others give the member, but `$<` both, as in GNU make.
    let member = |w: &String| ar::member(w).to_string();
    let list: Vec<String> = match base {
        "@" => vec![ar::split(&a.target).map_or(a.target.as_str(), |(archive, _)| archive).to_string()],
        "<" => a.deps.first().cloned().into_iter().collect(),
        "^" => {
            let mut seen = std::collections::HashSet::new();
            a.deps.iter().filter(|d| seen.insert(d.as_str())).map(member).collect()
        }
        "+" => a.deps.iter().map(member).collect(),
        "?" => a.newer.iter().map(member).collect(),
        "|" => a.order_only.iter().map(member).collect(),
        "*" => vec![a.stem.clone()],
        "%" => ar::split(&a.target).map(|(_, m)| m.to_string()).into_iter().collect(),
        _ => return None,
    };
    let f = |w: &String| -> String {
        match mode {
            'D' => {
                let d = dir_of(w);
                if d == "./" { ".".into() } else { d.trim_end_matches(['/', '\\']).to_string() }
            }
            'F' => notdir_of(w).to_string(),
            _ => w.clone(),
        }
    };
    Some(list.iter().map(f).collect::<Vec<_>>().join(" "))
}

/// Append the values that `+=` put together, with a space between them.
fn push_pieces<'a>(out: &mut String, pieces: impl Iterator<Item = &'a str>) {
    let start = out.len();
    for p in pieces {
        if out.len() > start {
            out.push(' ');
        }
        out.push_str(p);
    }
}
