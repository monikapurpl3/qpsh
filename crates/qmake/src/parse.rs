//! Makefile reader.

use crate::ar;
use crate::expand::find_close;
use crate::state::*;
use std::sync::Arc;

pub const DEFAULT_SUFFIXES: &str = ".out .a .ln .o .c .cc .C .cpp .p .f .F .m .r .y .l .ym .yl .s .S .mod .sym .def .h .info .dvi .tex .texinfo .texi .txinfo .w .ch .web .sh .elc .el .obj .exe .lo .la .cxx .f90 .F90 .rc .res";

enum Ctx {
    None,
    /// Explicit targets (keys) receiving recipe lines; rule index per
    /// target; line of the rule.
    /// (key, rule index, first dep added by this line, count), rule line.
    Targets(Vec<(String, usize, usize, usize)>, usize),
    Pattern(usize),
    Suffix(usize),
    /// Special target or inactive rule: swallow recipe lines.
    Ignore,
}

struct Cond {
    /// 0: this part is read. 1: none was yet. 2: one was, or an outer one isn't.
    skip: u8,
    /// An `else` without another condition was there.
    last: bool,
}

/// What a line that sets a variable does.
enum Setting<'a> {
    /// name, operator, value
    Is(&'a str, &'static str, &'a str),
    Define(&'a str),
    Undefine(&'a str),
}

const BLANK: [char; 2] = [' ', '\t'];

/// The first word and what comes after it.
fn first_word(s: &str) -> (&str, &str) {
    match s.find(BLANK) {
        Some(p) => (&s[..p], s[p..].trim_start_matches(BLANK)),
        None => (s, ""),
    }
}

fn odd_backslashes(s: &str) -> bool {
    s.bytes().rev().take_while(|&c| c == b'\\').count() % 2 == 1
}

/// The line at `i` with the ones it continues on, joined by a space.
fn logical_line(lines: &[&str], i: &mut usize) -> String {
    let mut line = lines[*i].to_string();
    *i += 1;
    while odd_backslashes(&line) && *i < lines.len() {
        line.pop();
        line.truncate(line.trim_end().len());
        line.push(' ');
        line.push_str(lines[*i].trim_start());
        *i += 1;
    }
    line
}

/// The first of `stops` at or after `from` that no backslash quotes; with `refs`, not one
/// inside `$(...)` either. The backslashes before one are for it: half of them go.
fn find_unquoted(s: &mut String, from: usize, stops: &[u8], refs: bool) -> Option<usize> {
    let mut i = from;
    loop {
        let b = s.as_bytes();
        let p = i + b[i..].iter().position(|c| stops.contains(c) || refs && *c == b'$')?;
        if b[p] == b'$' {
            i = after_ref(b, p)?;
            continue;
        }
        if b[p] == b':' && is_drive_colon(b, p) {
            i = p + 1;
            continue;
        }
        let n = b[from..p].iter().rev().take_while(|c| **c == b'\\').count();
        if n == 0 {
            return Some(p);
        }
        let gone = n - n / 2;
        s.replace_range(p - gone..p, "");
        if n % 2 == 0 {
            return Some(p - gone);
        }
        i = p - gone + 1;
    }
}

/// Where the reference that starts with the `$` at `p` ends. None: it is the last byte.
fn after_ref(b: &[u8], p: usize) -> Option<usize> {
    Some(match *b.get(p + 1)? {
        b'(' => find_close(b, p + 2, b'(', b')').map_or(b.len(), |e| e + 1),
        b'{' => find_close(b, p + 2, b'{', b'}').map_or(b.len(), |e| e + 1),
        _ => p + 2,
    })
}

/// Strip a `#` comment (not escaped with `\`, nor in a reference). `\#` becomes `#`.
fn strip_comment(mut s: String) -> String {
    if s.contains('#') {
        if let Some(p) = find_unquoted(&mut s, 0, b"#", true) {
            s.truncate(p);
        }
    }
    s
}

/// `NAME OP VALUE`: a name is one word, in which references may have any characters.
pub fn find_assign(line: &str) -> Option<(&str, &'static str, &str)> {
    let b = line.as_bytes();
    // (Lines of a dependency file have none and can be long.)
    if !b.contains(&b'=') {
        return None;
    }
    let blank = |c: u8| c == b' ' || c == b'\t';
    let start = b.iter().position(|c| !blank(*c))?;
    let mut i = start;
    // Where the name ended, once a blank came.
    let mut end = None;
    while i < b.len() {
        let c = b[i];
        if blank(c) {
            if end.is_some() {
                return None;
            }
            end = Some(i);
            while b.get(i).is_some_and(|c| blank(*c)) {
                i += 1;
            }
            continue;
        }
        let op = match c {
            b'#' => return None,
            b'=' => Some("="),
            b':' => Some([":::=", "::=", ":="].into_iter().find(|op| line[i..].starts_with(op))?),
            b'+' | b'?' | b'!' if b.get(i + 1) == Some(&b'=') => Some(match c {
                b'+' => "+=",
                b'?' => "?=",
                _ => "!=",
            }),
            _ => None,
        };
        if let Some(op) = op {
            return Some((&line[start..end.unwrap_or(i)], op, &line[i + op.len()..]));
        }
        if end.is_some() {
            return None;
        }
        i = if c == b'$' { after_ref(b, i)? } else { i + 1 };
    }
    None
}

/// A line that sets a variable, with its modifiers. `target`: after `NAME:`.
fn setting(line: &str, target: bool) -> Option<(Vec<&'static str>, Setting<'_>)> {
    let mut mods = Vec::new();
    let mut p = line.trim_start_matches(BLANK);
    while !p.is_empty() {
        if let Some((name, op, value)) = find_assign(p) {
            return Some((mods, Setting::Is(name, op, value)));
        }
        let (word, rest) = first_word(p);
        mods.push(match word {
            "export" => "export",
            "unexport" => "unexport",
            "override" => "override",
            "private" => "private",
            "define" if !target => return Some((mods, Setting::Define(rest))),
            "undefine" if !target => return Some((mods, Setting::Undefine(rest))),
            _ => return None,
        });
        p = rest;
    }
    None
}

pub fn is_drive_colon(b: &[u8], i: usize) -> bool {
    i >= 1
        && b[i - 1].is_ascii_alphabetic()
        && (i == 1 || matches!(b[i - 2], b' ' | b'\t' | b'(' | b',' | b':'))
        && matches!(b.get(i + 1), Some(b'/') | Some(b'\\'))
}

impl Make {
    pub fn can_set(&self, name: &str, origin: Origin) -> bool {
        match self.vars.get(name) {
            None => true,
            Some(old) => !matches!(
                (old.origin, origin),
                (Origin::CommandLine, Origin::File | Origin::Environment | Origin::Default)
                    | (Origin::Override, Origin::File | Origin::Environment | Origin::Default)
                    | (Origin::EnvOverride, Origin::File | Origin::Default)
                    | (Origin::Environment, Origin::Default)
            ) && !(old.origin == Origin::Environment && origin == Origin::File && self.opts.env_override),
        }
    }

    pub fn assign(&mut self, name: &str, op: &str, value: &str, origin: Origin) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        if !self.can_set(name, origin) {
            return;
        }
        let value = value.trim_start_matches([' ', '\t']);
        let (val, recursive) = match op {
            "=" => (value.to_string(), true),
            ":=" | "::=" | ":::=" => (self.expand(value), false),
            "?=" => {
                if self.vars.contains_key(name) {
                    return;
                }
                (value.to_string(), true)
            }
            "+=" => match self.vars.get(name) {
                Some(old) => {
                    let (ov, orec) = (old.value.clone(), old.recursive);
                    let add = if orec { value.to_string() } else { self.expand(value) };
                    let v = if ov.is_empty() { add } else if add.is_empty() { ov } else { format!("{ov} {add}") };
                    (v, orec)
                }
                None => (value.to_string(), true),
            },
            "!=" => {
                let cmd = self.expand(value);
                let (o, st) = self.run_shell(&cmd);
                self.vars.insert(".SHELLSTATUS".into(), VarDef::new(st.to_string(), false, Origin::Automatic));
                (o, true)
            }
            _ => return,
        };
        let export = self.vars.get(name).and_then(|v| v.export);
        let origin = if origin == Origin::File && self.vars.get(name).is_some_and(|v| v.origin == Origin::Environment) && self.opts.env_override {
            return;
        } else {
            origin
        };
        let mut d = VarDef::new(val, recursive, origin);
        d.export = export;
        if matches!(origin, Origin::File | Origin::Override) {
            d.at = Some(self.pos.clone());
        }
        self.vars.insert(name.to_string(), d);
        match name {
            // Emptied: the next target is the default goal.
            ".DEFAULT_GOAL" if self.var(name).trim().is_empty() => {
                self.default_goal = None;
                self.vars.remove(name);
            }
            ".EXTRA_PREREQS" => self.any_extra = true,
            _ => {}
        }
    }

    /// Read a makefile. Returns false if it does not exist.
    pub fn read_makefile(&mut self, name: &str) -> MResult<bool> {
        let p = self.resolve_path(name);
        let data = match std::fs::read(&p) {
            Ok(d) => d,
            Err(_) => return Ok(false),
        };
        let text = String::from_utf8_lossy(&data).into_owned();
        self.makefiles.push(name.to_string());
        let list = self.makefiles.join(" ");
        self.vars.insert("MAKEFILE_LIST".into(), VarDef::new(list, false, Origin::File));
        let file: Arc<str> = Arc::from(name);
        let saved = self.pos.clone();
        let r = self.parse_text(&text, file, 1);
        self.pos = saved;
        r.map(|_| true)
    }

    /// The makefile `name` to include: one that isn't here may be in a folder of `-I`.
    fn included(&mut self, name: String) -> String {
        if std::path::Path::new(&name).is_absolute() || name.starts_with('/') || self.resolve_path(&name).exists() {
            return name;
        }
        // (The makefile may have added some since.)
        let mut dirs = self.opts.include_dirs.clone();
        dirs.extend(crate::include_dirs(&self.expand("$(MAKEFLAGS)")));
        dirs.iter().map(|d| format!("{}/{name}", d.trim_end_matches('/'))).find(|n| self.resolve_path(n).exists()).unwrap_or(name)
    }

    fn recipe_prefix(&self) -> char {
        self.vars.get(".RECIPEPREFIX").and_then(|v| v.value.chars().next()).unwrap_or('\t')
    }

    pub fn parse_text(&mut self, text: &str, file: Arc<str>, line0: usize) -> MResult<()> {
        let lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
        let mut conds: Vec<Cond> = Vec::new();
        let mut ctx = Ctx::None;
        let mut i = 0;
        while i < lines.len() {
            let lineno = line0 + i;
            let raw = lines[i];
            i += 1;
            self.pos = (file.clone(), lineno);
            if let Some(f) = self.fatal.take() {
                return Err(MakeError(f));
            }
            let active = conds.iter().all(|c| c.skip == 0);
            let prefix = self.recipe_prefix();
            if raw.starts_with(prefix) && !matches!(ctx, Ctx::None) {
                let mut text = raw[prefix.len_utf8()..].to_string();
                while odd_backslashes(&text) && i < lines.len() {
                    text.push('\n');
                    let next = lines[i];
                    i += 1;
                    text.push_str(next.strip_prefix(prefix).unwrap_or(next));
                }
                if active {
                    self.add_recipe_line(&ctx, text, &file, lineno);
                }
                continue;
            }
            // Logical line.
            i -= 1;
            let first = i;
            let line = strip_comment(logical_line(&lines, &mut i));
            // (The value keeps trailing blanks, as in GNU make.)
            let t = line.trim_start();
            // A variable first: its name may be `ifeq` or `export`.
            if let Some((mods, what)) = setting(t, false) {
                if !active {
                    // Skip define bodies in inactive regions too.
                    if let Setting::Define(_) = what {
                        let mut depth = 1;
                        while i < lines.len() && depth > 0 {
                            depth += define_level(&logical_line(&lines, &mut i), prefix).0;
                        }
                    }
                    continue;
                }
                ctx = Ctx::None;
                let origin = if mods.contains(&"override") { Origin::Override } else { Origin::File };
                let name = match what {
                    Setting::Undefine(n) => {
                        let n = self.expand(n).trim().to_string();
                        if self.can_set(&n, origin) {
                            self.vars.remove(&n);
                        }
                        continue;
                    }
                    Setting::Is(name, op, value) => {
                        let name = self.variable_name(name)?;
                        self.assign(&name, op, value, origin);
                        name
                    }
                    Setting::Define(spec) => {
                        let (name, op) = match find_assign(spec) {
                            Some((name, op, value)) => {
                                if !value.trim().is_empty() {
                                    self.extra_text("define");
                                }
                                (name, op)
                            }
                            None => (spec, "="),
                        };
                        let name = self.variable_name(name)?;
                        let mut body: Vec<String> = Vec::new();
                        let mut depth = 1;
                        loop {
                            if i >= lines.len() {
                                return Err(MakeError(format!("{}:{lineno}: *** missing 'endef', unterminated 'define'.  Stop.", file)));
                            }
                            self.pos.1 = line0 + i;
                            let l = logical_line(&lines, &mut i);
                            let (level, more) = define_level(&l, prefix);
                            if more {
                                self.extra_text("endef");
                            }
                            depth += level;
                            if depth == 0 {
                                break;
                            }
                            body.push(l);
                        }
                        self.pos.1 = lineno;
                        let value = body.join("\n");
                        if op == "=" {
                            if self.can_set(&name, origin) {
                                self.vars.insert(name.clone(), VarDef::new(value, true, origin));
                            }
                        } else {
                            self.assign(&name, op, &value, origin);
                        }
                        name
                    }
                };
                if let Some(v) = self.vars.get_mut(&name) {
                    v.private |= mods.contains(&"private");
                    if mods.contains(&"export") {
                        v.export = Some(true);
                    }
                    if mods.contains(&"unexport") {
                        v.export = Some(false);
                    }
                }
                continue;
            }
            let t = t.trim_end();
            if t.is_empty() {
                continue;
            }
            // Conditionals are processed even in inactive regions.
            let (kw, rest) = cond_word(t);
            if self.conditional(&mut conds, kw, rest)? {
                continue;
            }
            if !active {
                continue;
            }
            ctx = Ctx::None;
            let (kw2, rest2) = first_word(t);
            match kw2 {
                "include" | "-include" | "sinclude" => {
                    let names = self.expand(rest2);
                    let optional = kw2 != "include";
                    for w in words(&names).map(|s| s.to_string()).collect::<Vec<_>>() {
                        let list = if qcore::has_glob_meta(&w) { self.glob(&w) } else { vec![w.clone()] };
                        for n in list {
                            let n = Make::plain_name(&n).to_string();
                            let at = self.include_at.entry(Make::key(&n)).or_insert((file.clone(), 0));
                            if !optional && at.1 == 0 {
                                *at = (file.clone(), lineno);
                            }
                            let n = self.included(n);
                            if !self.read_makefile(&n)? {
                                self.missing_includes.push((n.clone(), file.clone(), if optional { 0 } else { lineno }));
                            }
                        }
                    }
                    self.pos = (file.clone(), lineno);
                    continue;
                }
                "vpath" => {
                    let r = self.expand(rest2);
                    let mut it = r.split_whitespace();
                    match it.next() {
                        None => self.vpaths.clear(),
                        Some(pat) => {
                            let dirs: Vec<String> = it.flat_map(|d| split_path_list(d)).collect();
                            if dirs.is_empty() {
                                self.vpaths.retain(|(p, _)| p != pat);
                            } else {
                                self.vpaths.push((pat.to_string(), dirs));
                            }
                        }
                    }
                    continue;
                }
                "export" | "unexport" => {
                    let exp = kw2 == "export";
                    if rest2.is_empty() {
                        self.export_all = exp;
                    }
                    let names = self.expand(rest2);
                    for n in words(&names) {
                        let d = self.vars.entry(n.to_string()).or_insert_with(|| VarDef::new(String::new(), true, Origin::File));
                        d.export = Some(exp);
                    }
                    continue;
                }
                _ => {}
            }
            if raw.starts_with(prefix) {
                return Err(MakeError(format!("{file}:{lineno}: *** recipe commences before first target.  Stop.")));
            }
            // The recipe after a `;` keeps its line breaks.
            let whole = if lines[first..i].iter().all(|l| !l.contains(';') && !l.contains('#')) {
                line
            } else if i - first > 1 {
                let mut s = lines[first].to_string();
                for l in &lines[first + 1..i] {
                    s.push('\n');
                    s.push_str(l.strip_prefix(prefix).unwrap_or(l));
                }
                s
            } else {
                raw.to_string()
            };
            ctx = self.parse_rule(whole, &file, lineno)?;
        }
        if let Some(f) = self.fatal.take() {
            return Err(MakeError(f));
        }
        if !conds.is_empty() {
            return Err(MakeError(format!("{}:{}: *** missing 'endif'.  Stop.", file, line0 + lines.len() - lines.last().is_some_and(|l| l.is_empty()) as usize)));
        }
        Ok(())
    }

    /// The expanded name of a variable that is set.
    fn variable_name(&mut self, name: &str) -> MResult<String> {
        let name = self.expand(name).trim().to_string();
        if name.is_empty() {
            return Err(MakeError(format!("{}: *** empty variable name.  Stop.", self.here())));
        }
        Ok(name)
    }

    fn extra_text(&mut self, directive: &str) {
        let m = format!("{}: extraneous text after '{directive}' directive\n", self.here());
        self.host.write_err(m.as_bytes());
    }

    /// A line with a condition, or `else` or `endif`. False: it is something else.
    fn conditional(&mut self, conds: &mut Vec<Cond>, word: &str, rest: &str) -> MResult<bool> {
        let stop = |m: &str| Err(MakeError(format!("{}: *** {m}.  Stop.", self.here())));
        match word {
            "endif" => {
                if !rest.is_empty() {
                    self.extra_text(word);
                }
                if conds.pop().is_none() {
                    return Err(MakeError(format!("{}: *** extraneous 'endif'.  Stop.", self.here())));
                }
            }
            "else" => {
                let Some(c) = conds.last_mut() else { return stop("extraneous 'else'") };
                if c.last {
                    return stop("only one 'else' per conditional");
                }
                c.skip = if c.skip == 1 { 0 } else { 2 };
                if rest.is_empty() {
                    c.last = true;
                    return Ok(true);
                }
                let n = conds.len();
                let (word, rest) = cond_word(rest);
                if matches!(word, "else" | "endif") || !matches!(self.conditional(conds, word, rest), Ok(true)) {
                    conds.truncate(n);
                    self.extra_text("else");
                } else if let Some(inner) = conds.pop() {
                    let c = &mut conds[n - 1];
                    if c.skip < 2 {
                        c.skip = inner.skip;
                    }
                }
            }
            "ifdef" | "ifndef" | "ifeq" | "ifneq" => {
                // Inside one that isn't read, conditions aren't looked at.
                let skip = if conds.iter().any(|c| c.skip != 0) {
                    1
                } else {
                    match self.condition(word, rest) {
                        Some(yes) => !yes as u8,
                        None => return Err(MakeError(format!("{}: *** invalid syntax in conditional.  Stop.", self.here()))),
                    }
                };
                conds.push(Cond { skip, last: false });
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Whether a condition is true. None: it isn't written as one.
    fn condition(&mut self, word: &str, rest: &str) -> Option<bool> {
        if word.ends_with("def") {
            let name = self.expand(rest);
            // One name, right at the start.
            let (name, more) = name.split_at(name.find(char::is_whitespace).unwrap_or(name.len()));
            let set = more.trim().is_empty().then(|| self.lookup(name).is_some_and(|(v, _)| !v.is_empty()))?;
            return Some(set == (word == "ifdef"));
        }
        // The text up to `end`, which isn't one inside parentheses, and what is after it.
        fn until(s: &str, end: u8) -> Option<(&str, &str)> {
            let mut depth = 0;
            for (i, c) in s.bytes().enumerate() {
                match c {
                    c if c == end && depth <= 0 => return Some((&s[..i], &s[i + 1..])),
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
            }
            None
        }
        let quote = |c: char| c == '"' || c == '\'';
        let (a, b, more) = if let Some(r) = rest.strip_prefix('(') {
            let (a, r) = until(r, b',')?;
            let (b, r) = until(r.trim_start_matches(BLANK), b')')?;
            (a.trim_end_matches(BLANK), b, r)
        } else {
            let q = rest.chars().next().filter(|c| quote(*c))?;
            let (a, r) = rest[1..].split_once(q)?;
            let r = r.trim_start_matches(BLANK);
            let q = r.chars().next().filter(|c| quote(*c))?;
            let (b, r) = r[1..].split_once(q)?;
            (a, b, r)
        };
        if !more.trim().is_empty() {
            self.extra_text(word);
        }
        let a = self.expand(a);
        Some((a == self.expand(b)) == (word == "ifeq"))
    }

    fn add_recipe_line(&mut self, ctx: &Ctx, text: String, file: &Arc<str>, lineno: usize) {
        let push = |r: &mut Option<Recipe>| match r {
            Some(rc) => rc.lines.push(text.clone()),
            None => *r = Some(Recipe { lines: vec![text.clone()], file: file.clone(), line: lineno }),
        };
        match ctx {
            Ctx::Targets(ts, rule_line) => {
                let mut warns = String::new();
                for (k, idx, start, len) in ts {
                    if let Some(t) = self.targets.get_mut(k) {
                        if let Some(r) = t.rules.get_mut(*idx) {
                            // The rule with the recipe lists its prerequisites first.
                            let stale = r.recipe.as_ref().is_some_and(|rc| *rc.file != **file || rc.line < *rule_line);
                            if (stale || r.recipe.is_none()) && *start > 0 && start + len <= r.deps.len() {
                                r.deps[..start + len].rotate_right(*len);
                            }
                            if stale {
                                let old = r.recipe.take().unwrap();
                                warns.push_str(&format!(
                                    "{file}:{lineno}: warning: overriding recipe for target '{k}'\n{}:{}: warning: ignoring old recipe for target '{k}'\n",
                                    old.file, old.line
                                ));
                            }
                            push(&mut r.recipe);
                        }
                    }
                }
                if !warns.is_empty() {
                    self.host.write_err(warns.as_bytes());
                }
            }
            Ctx::Pattern(i) => {
                if let Some(r) = self.pattern_rules.get_mut(*i) {
                    push(&mut r.recipe);
                }
            }
            Ctx::Suffix(i) => {
                if let Some(r) = self.suffix_rules.get_mut(*i) {
                    push(&mut r.2);
                }
            }
            Ctx::Ignore | Ctx::None => {}
        }
    }

    pub(crate) fn split_words_glob(&self, s: &str) -> Vec<String> {
        let mut v = Vec::new();
        let mut words = name_words(s);
        if ar::has_group(s) {
            words = ar::join_groups(words);
        }
        for w in words {
            // One file has one name: clang writes `a\b.h` in its dependency
            // files, and a recipe with that in $^ would lose the backslash.
            let w = if w.contains('\\') && !w.contains("\\%") { w.replace('\\', "/") } else { w };
            let w = if w.starts_with("./") { Make::plain_name(&w).to_string() } else { w };
            if qcore::has_glob_meta(&w) && !w.contains('%') {
                let g = self.glob(&w);
                if !g.is_empty() {
                    v.extend(g);
                    continue;
                }
            }
            v.push(w);
        }
        v
    }

    fn known_suffix(&self, s: &str) -> bool {
        self.vars.get(".SUFFIXES").map(|v| words(&v.value).any(|x| x == s)).unwrap_or(false)
    }

    /// A target's (or pattern's) variable `d`, given the one it has: `+=`
    /// adds to that, `?=` leaves it alone, and only `override` changes what
    /// the command line set. None keeps the old one.
    fn merge_local(&mut self, name: &str, old: Option<VarDef>, mut d: VarDef) -> Option<VarDef> {
        if d.origin < Origin::Override && self.vars.get(name).is_some_and(|v| matches!(v.origin, Origin::CommandLine | Origin::EnvOverride)) {
            return None;
        }
        let Some(old) = old.filter(|o| !o.cond || !self.vars.contains_key(name)) else {
            return Some(d);
        };
        if d.cond || old.origin > d.origin {
            return None;
        }
        if d.append {
            // What is added to a simple variable is expanded now.
            let more = if old.recursive { d.value } else { self.expand(&d.value) };
            let sep = if old.value.is_empty() || more.is_empty() { "" } else { " " };
            d = VarDef { value: format!("{}{sep}{more}", old.value), export: d.export.or(old.export), origin: d.origin, ..old };
        }
        Some(d)
    }

    /// A line that is a rule, or a variable for a target. Where its parts are is seen from
    /// left to right, in expanded text: `$(RULE)` can have the colon and even the recipe.
    fn parse_rule(&mut self, mut text: String, file: &Arc<str>, lineno: usize) -> MResult<Ctx> {
        let stop = |m: &str| Err(MakeError(format!("{file}:{lineno}: *** {m}.  Stop.")));
        let spaces = text.starts_with("        ");
        let mut inline = None;
        let special = text.contains(';') || text.contains('#');
        if let Some(p) = special.then(|| find_unquoted(&mut text, 0, b";#", true)).flatten() {
            if text.as_bytes()[p] == b';' {
                inline = Some(text[p + 1..].to_string());
            }
            text.truncate(p);
        }
        if text.contains('\n') {
            let lines: Vec<&str> = text.split('\n').collect();
            text = logical_line(&lines, &mut 0);
        }
        // Word by word, up to the one with the colon.
        let b = text.as_bytes();
        let blank = |c: &u8| *c == b' ' || *c == b'\t';
        let (mut buf, mut at) = (String::new(), 0);
        let colon = loop {
            let start = at + b[at..].iter().take_while(|c| blank(c)).count();
            if start == b.len() {
                if !buf.trim().is_empty() {
                    let hint = if spaces { " (did you mean TAB instead of 8 spaces?)" } else { "" };
                    return stop(&format!("missing separator{hint}"));
                }
                // It turned out to have nothing in it.
                return if inline.is_some() && text.trim().is_empty() { stop("missing rule before recipe") } else { Ok(Ctx::None) };
            }
            let mut end = start;
            while end < b.len() && !blank(&b[end]) && (b[end] != b':' || end == start || is_drive_colon(b, end) || b[end - 1] == b'\\') {
                end = if b[end] == b'$' { after_ref(b, end).unwrap_or(b.len()) } else { end + 1 };
            }
            if start > at && !buf.is_empty() {
                buf.push(' ');
            }
            let from = buf.len();
            if text[start..end].contains('$') {
                self.expand_into(&text[start..end], &mut buf);
            } else {
                buf.push_str(&text[start..end]);
            }
            at = end;
            if inline.is_none() && buf[from..].contains(';') {
                if let Some(p) = find_unquoted(&mut buf, from, b";", false) {
                    let rest = self.expand(&text[at..]);
                    inline = Some(format!("{}{rest}", &buf[p + 1..]));
                    buf.truncate(p);
                    at = b.len();
                }
            }
            if let Some(p) = find_unquoted(&mut buf, from, b":", false) {
                break p;
            }
        };
        // `a b &: deps`: one run of the recipe makes all targets.
        let (targets, grouped) = match buf[..colon].strip_suffix('&') {
            Some(t) => (t, true),
            None => (&buf[..colon], false),
        };
        let targets = self.split_words_glob(targets);
        let group = if grouped && targets.len() > 1 { targets.clone() } else { Vec::new() };
        // What is after the colon: expanded, and still to be.
        let mut known = &buf[colon + 1..];
        let mut raw = &text[at..];
        let double = known.starts_with(':') || known.is_empty() && raw.starts_with(':');
        if double && known.is_empty() {
            raw = &raw[1..];
        } else if double {
            known = &known[1..];
        }
        if targets.is_empty() {
            return Ok(Ctx::Ignore);
        }
        // Target-specific variable?
        let rest = format!("{known}{raw}");
        if let Some((mods, Setting::Is(name, op, value))) = setting(&rest, true) {
            let name = self.variable_name(name)?;
            let mut value = value.trim_start().to_string();
            if let Some(more) = &inline {
                value.push(';');
                value.push_str(&logical_line(&more.split('\n').collect::<Vec<_>>(), &mut 0));
            }
            let origin = if mods.contains(&"override") { Origin::Override } else { Origin::File };
            let private = mods.contains(&"private");
            self.any_private |= private;
            self.any_extra |= name == ".EXTRA_PREREQS";
            for t in &targets {
                let pattern = find_percent(t).is_some();
                let k = if pattern { t.clone() } else { Make::key(t) };
                let at = self.pattern_vars.iter().position(|(p, _)| pattern && *p == k);
                let own = if pattern { at.map(|i| self.pattern_vars[i].1.clone()) } else { self.target_vars.get(&k).cloned() };
                // The target's variables so far count for the value.
                let old = own.as_ref().and_then(|t| t.get(&name)).cloned();
                self.scope = own.into_iter().collect();
                let mut d = match op {
                    ":=" | "::=" | ":::=" => VarDef::new(self.expand(&value), false, origin),
                    "!=" => {
                        let c = self.expand(&value);
                        VarDef::new(self.run_shell(&c).0, true, origin)
                    }
                    _ => VarDef::new(value.clone(), true, origin),
                };
                d.append = op == "+=";
                d.cond = op == "?=";
                d.private = private;
                if mods.contains(&"export") {
                    d.export = Some(true);
                }
                let d = self.merge_local(&name, old, d);
                self.scope.clear();
                let Some(d) = d else { continue };
                let tbl = match at {
                    Some(i) => &mut self.pattern_vars[i].1,
                    None if pattern => {
                        self.pattern_vars.push((k, Arc::default()));
                        &mut self.pattern_vars.last_mut().unwrap().1
                    }
                    None => self.target_vars.entry(k).or_default(),
                };
                Arc::make_mut(tbl).insert(name.clone(), d);
            }
            return Ok(Ctx::None);
        }
        let mut deps_s = if raw.contains('$') { format!("{known}{}", self.expand(raw)) } else { rest };
        if inline.is_none() && deps_s.contains(';') {
            if let Some(p) = find_unquoted(&mut deps_s, 0, b";", false) {
                inline = Some(deps_s[p + 1..].to_string());
                deps_s.truncate(p);
            }
        }
        if deps_s.contains('=') {
            deps_s = deps_s.replacen("\\=", "=", 1);
        }
        // Static pattern rule: targets: tpat: deps
        let mut static_pat = None;
        if deps_s.contains(':') {
            if let Some(p) = find_unquoted(&mut deps_s, 0, b":", false) {
                let pats = name_words(&deps_s[..p]);
                static_pat = match pats.as_slice() {
                    [] => return stop("missing target pattern"),
                    [p] if find_percent(p).is_none() => return stop("target pattern contains no '%'"),
                    [p] => Some(Make::plain_name(p).to_string()),
                    _ => return stop("multiple target patterns"),
                };
                deps_s.replace_range(..p + 1, "");
            }
        }
        let (normal_s, oo_s) = match deps_s.find('|') {
            Some(p) => (&deps_s[..p], &deps_s[p + 1..]),
            None => (deps_s.as_str(), ""),
        };
        let again = self.second_expansion && deps_s.contains('$');
        let (deps, order_only) = if again {
            // (A `|` may also be part of a function's text.)
            let mut w = split_top_words(&deps_s);
            let bar = w.iter().position(|w| w == "|").unwrap_or(w.len());
            let oo = w.split_off(bar);
            (w, oo.into_iter().filter(|w| w != "|").collect())
        } else {
            (self.split_words_glob(normal_s), self.split_words_glob(oo_s))
        };
        if let Some(w) = targets.iter().chain(&deps).chain(&order_only).find(|w| w.ends_with("))") && w.find("((").is_some_and(|p| p > 0 && !w[..p].contains(['(', '$']))) {
            return Err(MakeError(format!("*** attempt to use unsupported feature: '{w}'.  Stop.")));
        }
        let recipe = inline.map(|r| Recipe { lines: vec![r.trim_start().to_string()], file: file.clone(), line: lineno });

        // Special targets.
        let first = targets[0].as_str();
        if targets.len() == 1 && first.starts_with('.') && static_pat.is_none() {
            let all = deps.is_empty();
            let handled = match first {
                ".PHONY" => {
                    for d in &deps {
                        self.phony.insert(Make::key(d));
                    }
                    true
                }
                ".SUFFIXES" => {
                    if all {
                        self.vars.insert(".SUFFIXES".into(), VarDef::new(String::new(), false, Origin::Default));
                    } else {
                        let cur = self.vars.get(".SUFFIXES").map(|v| v.value.clone()).unwrap_or_default();
                        let add = deps.join(" ");
                        self.vars.insert(".SUFFIXES".into(), VarDef::new(format!("{cur} {add}").trim().to_string(), false, Origin::Default));
                    }
                    true
                }
                ".PRECIOUS" => {
                    self.precious.extend(deps.iter().map(|d| Make::key(d)));
                    true
                }
                ".INTERMEDIATE" => {
                    self.intermediate.extend(deps.iter().map(|d| Make::key(d)));
                    true
                }
                ".SECONDARY" => {
                    if all {
                        self.all_secondary = true;
                    }
                    self.secondary.extend(deps.iter().map(|d| Make::key(d)));
                    true
                }
                ".NOTINTERMEDIATE" => {
                    self.all_kept |= all;
                    self.kept.extend(deps.iter().map(|d| Make::key(d)));
                    true
                }
                ".LOW_RESOLUTION_TIME" => true,
                ".DELETE_ON_ERROR" => {
                    self.delete_on_error = true;
                    true
                }
                ".IGNORE" => {
                    if all {
                        self.all_ignore = true;
                    }
                    self.ignore_targets.extend(deps.iter().map(|d| Make::key(d)));
                    true
                }
                ".SILENT" => {
                    if all {
                        self.all_silent = true;
                    }
                    self.silent_targets.extend(deps.iter().map(|d| Make::key(d)));
                    true
                }
                ".EXPORT_ALL_VARIABLES" => {
                    self.export_all = true;
                    true
                }
                ".NOTPARALLEL" => {
                    self.not_parallel = true;
                    true
                }
                ".ONESHELL" => {
                    self.oneshell = true;
                    true
                }
                ".POSIX" => {
                    self.posix = true;
                    if self.vars.get(".SHELLFLAGS").is_none_or(|v| v.origin == Origin::Default) {
                        self.vars.insert(".SHELLFLAGS".into(), VarDef::new("-ec".into(), false, Origin::Default));
                    }
                    true
                }
                ".SECONDEXPANSION" => {
                    self.second_expansion = true;
                    true
                }
                _ => false,
            };
            if handled {
                return Ok(Ctx::Ignore);
            }
            // Suffix rule: .c.o: or .c:
            if deps.is_empty() && !first.contains('/') && !first.contains('%') {
                let rest_s = &first[1..];
                let (s1, s2) = match rest_s.find('.') {
                    Some(p) => (format!(".{}", &rest_s[..p]), rest_s[p..].to_string()),
                    None => (first.to_string(), String::new()),
                };
                if self.known_suffix(&s1) && (s2.is_empty() || self.known_suffix(&s2)) {
                    self.suffix_rules.push((s1, s2, recipe));
                    return Ok(Ctx::Suffix(self.suffix_rules.len() - 1));
                }
            }
        }

        // Pattern rule.
        if static_pat.is_none() && targets.iter().any(|t| find_percent(t).is_some()) {
            if !targets.iter().all(|t| find_percent(t).is_some()) {
                return Err(MakeError(format!("{}:{lineno}: *** mixed implicit and normal rules.  Stop.", file)));
            }
            // Same targets and deps: replace. A rule left without a recipe
            // cancels matching rules (resolved in all_pattern_rules).
            if let Some(pos) = self.pattern_rules.iter().position(|r| r.targets == targets && r.deps == deps) {
                self.pattern_rules.remove(pos);
            }
            self.pattern_rules.push(PatternRule { targets, deps, order_only, recipe, terminal: double, extra: false, again });
            return Ok(Ctx::Pattern(self.pattern_rules.len() - 1));
        }

        // Explicit (possibly static pattern) rule.
        let mut ctx_targets = Vec::with_capacity(targets.len());
        let mut deps = deps;
        for (n, t) in targets.iter().enumerate() {
            let k = Make::key(t);
            let (tdeps, stem) = match &static_pat {
                Some(sp) => match pattern_match(sp, t) {
                    Some(stem) => (deps.iter().map(|d| subst_percent(d, stem)).collect::<Vec<_>>(), Some(stem.to_string())),
                    None => {
                        self.err(&format!("{}:{lineno}: target '{t}' doesn't match the target pattern", file));
                        (Vec::new(), None)
                    }
                },
                None if n + 1 == targets.len() => (std::mem::take(&mut deps), None),
                None => (deps.clone(), None),
            };
            let too = match (&static_pat, &stem) {
                (Some(_), Some(s)) => order_only.iter().map(|d| subst_percent(d, s)).collect(),
                _ => order_only.clone(),
            };
            if self.default_goal.is_none() && (!t.starts_with('.') || t.contains('/')) {
                self.default_goal = Some(t.clone());
            }
            let is_new = !self.targets.contains_key(&k);
            if is_new {
                self.target_order.push(k.clone());
            }
            let entry = self.targets.entry(k.clone()).or_default();
            if !is_new && entry.double_colon != double && !entry.rules.is_empty() {
                return Err(MakeError(format!("{}:{lineno}: *** target file '{t}' has both : and :: entries.  Stop.", file)));
            }
            entry.double_colon = double;
            let idx;
            let (mut dep_start, dep_len) = (0usize, tdeps.len());
            if double || entry.rules.is_empty() {
                entry.rules.push(Rule { deps: tdeps, order_only: too, recipe: recipe.clone(), stem, group: group.clone() });
                idx = entry.rules.len() - 1;
            } else {
                let r = &mut entry.rules[0];
                if recipe.is_some() {
                    // The rule with the recipe lists its prerequisites first.
                    let old = std::mem::take(&mut r.deps);
                    r.deps = tdeps;
                    r.deps.extend(old);
                } else {
                    dep_start = r.deps.len();
                    r.deps.extend(tdeps);
                }
                r.order_only.extend(too);
                if stem.is_some() {
                    r.stem = stem;
                }
                if grouped {
                    r.group = group.clone();
                }
                if let Some(new) = &recipe {
                    if let Some(old) = r.recipe.replace(new.clone()) {
                        let msg = format!(
                            "{}:{lineno}: warning: overriding recipe for target '{t}'\n{}:{}: warning: ignoring old recipe for target '{t}'\n",
                            file, old.file, old.line
                        );
                        self.host.write_err(msg.as_bytes());
                    }
                }
                idx = 0;
            }
            ctx_targets.push((k, idx, dep_start, dep_len));
        }
        Ok(Ctx::Targets(ctx_targets, lineno))
    }
}

/// Target/prerequisite names: blanks separate, `\ ` is a space inside a
/// name (dependency files write `C:/Program\ Files/...`).
fn name_words(s: &str) -> Vec<String> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        while b.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        if i >= b.len() {
            return out;
        }
        let start = i;
        let mut escapes = 0;
        while i < b.len() && !b[i].is_ascii_whitespace() {
            if b[i] == b'\\' && matches!(b.get(i + 1), Some(b' ' | b'\t')) {
                escapes += 1;
                i += 1;
            }
            i += 1;
        }
        let w = &s[start..i];
        if escapes == 0 {
            out.push(w.to_string());
            continue;
        }
        let mut name = String::with_capacity(w.len() - escapes);
        let mut from = 0;
        for (at, _) in w.match_indices(['\\']).filter(|(at, _)| matches!(w.as_bytes().get(at + 1), Some(b' ' | b'\t'))) {
            name.push_str(&w[from..at]);
            from = at + 1;
        }
        name.push_str(&w[from..]);
        out.push(name);
    }
}

/// Split on blanks outside `$(...)` / `${...}` (for second expansion).
fn split_top_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    for c in s.chars() {
        match c {
            '(' | '{' => depth += 1,
            ')' | '}' => depth -= 1,
            _ => {}
        }
        if (c == ' ' || c == '\t') && depth <= 0 {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The word a condition starts with. (`ifeq(a,b)` will do.)
fn cond_word(s: &str) -> (&str, &str) {
    match s.find([' ', '\t', '(']) {
        Some(p) if s[p..].starts_with('(') && !matches!(&s[..p], "ifeq" | "ifneq") => first_word(s),
        Some(p) => (&s[..p], s[p..].trim_start_matches(BLANK)),
        None => (s, ""),
    }
}

/// What a line in a `define` does to how deep they are nested, and whether there is more
/// after an `endef`.
fn define_level(line: &str, prefix: char) -> (i32, bool) {
    if line.starts_with(prefix) {
        return (0, false);
    }
    match first_word(line.trim()) {
        ("define", _) => (1, false),
        ("endef", more) => (-1, !strip_comment(more.to_string()).trim().is_empty()),
        _ => (0, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assign_detection() {
        assert_eq!(find_assign("CC = gcc"), Some(("CC", "=", " gcc")));
        assert_eq!(find_assign("X := $(Y)"), Some(("X", ":=", " $(Y)")));
        assert_eq!(find_assign("X += a"), Some(("X", "+=", " a")));
        assert_eq!(find_assign("all: foo"), None);
        assert_eq!(find_assign("C:/x/y.o: foo"), None);
        assert_eq!(find_assign("$(A:.c=.o): x"), None);
        assert_eq!(find_assign("a b = c"), None);
        assert_eq!(find_assign(" x$(a =) ?=y"), Some(("x$(a =)", "?=", "y")));
        let colon = |s: &str| {
            let mut s = s.to_string();
            find_unquoted(&mut s, 0, b":", true).map(|p| (p, s))
        };
        assert_eq!(colon("C:/x/y.o: foo").map(|c| c.0), Some(8));
        assert_eq!(colon("$(A:.c=.o): foo").map(|c| c.0), Some(10));
        assert_eq!(colon(" C:/x/y.h D:/z.h"), None);
        assert_eq!(colon("a\\:b\\\\: c"), Some((4, "a:b\\: c".into())));
        assert_eq!(name_words("a  b\tC:/Program\\ Files/x\\ y.h \\ z\\\n"), ["a", "b", "C:/Program Files/x y.h", " z\\"]);
        assert_eq!(name_words(" \t"), Vec::<String>::new());
        assert_eq!(name_words("č\\ ž 日本"), ["č ž", "日本"]);
    }

    #[test]
    fn comments() {
        assert_eq!(strip_comment("a # b".into()), "a ");
        assert_eq!(strip_comment("a \\# b".into()), "a # b");
    }
}
