//! Makefile reader.

use crate::ar;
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
    active: bool,
    taken: bool,
    outer: bool,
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

/// Strip a `#` comment (not escaped with `\`). `\#` becomes `#`.
fn strip_comment(s: &str) -> String {
    if !s.contains('#') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() && b[i + 1] == b'#' {
            out.push('#');
            i += 2;
            continue;
        }
        if b[i] == b'#' {
            break;
        }
        let c = s[i..].chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Find an assignment operator at top level before any rule colon.
/// Returns (name, op, value).
pub fn find_assign(line: &str) -> Option<(&str, &'static str, &str)> {
    let b = line.as_bytes();
    // (Lines of a dependency file have none and can be long.)
    if !b.contains(&b'=') {
        return None;
    }
    let mut depth = 0i32;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'(' | b'{' => depth += 1,
            b')' | b'}' => depth -= 1,
            _ if depth > 0 => {}
            b'=' => return Some((line[..i].trim_end(), "=", &line[i + 1..])),
            b':' => {
                // Drive letter in a path (C:/x) is not a rule colon.
                if is_drive_colon(b, i) {
                    i += 1;
                    continue;
                }
                for op in [":::=", "::=", ":="] {
                    if line[i..].starts_with(op) {
                        return Some((line[..i].trim_end(), op, &line[i + op.len()..]));
                    }
                }
                return None;
            }
            b'+' | b'?' | b'!' if b.get(i + 1) == Some(&b'=') => {
                let op = match b[i] {
                    b'+' => "+=",
                    b'?' => "?=",
                    _ => "!=",
                };
                return Some((line[..i].trim_end(), op, &line[i + 2..]));
            }
            b';' => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

pub fn is_drive_colon(b: &[u8], i: usize) -> bool {
    i >= 1
        && b[i - 1].is_ascii_alphabetic()
        && (i == 1 || matches!(b[i - 2], b' ' | b'\t' | b'(' | b','))
        && matches!(b.get(i + 1), Some(b'/') | Some(b'\\'))
}

/// Index of the first top-level rule colon.
fn find_colon(line: &str) -> Option<usize> {
    let b = line.as_bytes();
    if !b.contains(&b'(') && !b.contains(&b'{') {
        return line.match_indices(':').map(|(i, _)| i).find(|&i| !is_drive_colon(b, i));
    }
    let mut depth = 0i32;
    for i in 0..b.len() {
        match b[i] {
            b'(' | b'{' => depth += 1,
            b')' | b'}' => depth -= 1,
            b':' if depth == 0 && !is_drive_colon(b, i) => return Some(i),
            _ => {}
        }
    }
    None
}

fn find_top(line: &str, ch: u8) -> Option<usize> {
    let b = line.as_bytes();
    if !b.contains(&ch) {
        return None;
    }
    let mut depth = 0i32;
    for i in 0..b.len() {
        match b[i] {
            b'(' | b'{' => depth += 1,
            b')' | b'}' => depth -= 1,
            c if c == ch && depth == 0 => return Some(i),
            _ => {}
        }
    }
    None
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
            let active = conds.iter().all(|c| c.active);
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
            let line = strip_comment(&logical_line(&lines, &mut i));
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            // Conditionals are processed even in inactive regions.
            let (kw, rest) = match t.find([' ', '\t', '(']) {
                Some(p) => (&t[..p], t[p..].trim_start()),
                None => (t, ""),
            };
            let not_assign = !rest.starts_with('=') && !rest.starts_with(":=") && !rest.starts_with("+=") && !rest.starts_with("?=");
            match kw {
                "ifeq" | "ifneq" | "ifdef" | "ifndef" if not_assign => {
                    let outer = active;
                    let val = if outer { self.eval_cond(kw, rest)? } else { false };
                    conds.push(Cond { active: outer && val, taken: val, outer });
                    continue;
                }
                "else" if not_assign => {
                    let Some(c) = conds.last_mut() else {
                        return Err(MakeError(format!("{}:{lineno}: *** extraneous 'else'.  Stop.", file)));
                    };
                    let outer = c.outer;
                    let taken = c.taken;
                    if rest.is_empty() {
                        let c = conds.last_mut().unwrap();
                        c.active = outer && !taken;
                        c.taken = true;
                    } else {
                        let (k2, r2) = match rest.find([' ', '\t', '(']) {
                            Some(p) => (&rest[..p], rest[p..].trim_start()),
                            None => (rest, ""),
                        };
                        let val = if outer && !taken { self.eval_cond(k2, r2)? } else { false };
                        let c = conds.last_mut().unwrap();
                        c.active = outer && !taken && val;
                        c.taken = taken || val;
                    }
                    continue;
                }
                "endif" if not_assign => {
                    if conds.pop().is_none() {
                        return Err(MakeError(format!("{}:{lineno}: *** extraneous 'endif'.  Stop.", file)));
                    }
                    continue;
                }
                _ => {}
            }
            if !active {
                // Skip define bodies in inactive regions too.
                if kw == "define" || (matches!(kw, "override" | "export") && rest.starts_with("define")) {
                    let mut depth = 1;
                    while i < lines.len() && depth > 0 {
                        let l = logical_line(&lines, &mut i);
                        let l = l.trim();
                        if l == "endef" || l.starts_with("endef ") {
                            depth -= 1;
                        } else if l.starts_with("define ") || l == "define" {
                            depth += 1;
                        }
                    }
                }
                continue;
            }
            ctx = Ctx::None;
            // define
            let (mods, after_mods) = take_modifiers(t);
            let (kw2, rest2) = match after_mods.find([' ', '\t']) {
                Some(p) => (&after_mods[..p], after_mods[p..].trim_start()),
                None => (after_mods, ""),
            };
            if kw2 == "define" && !rest2.starts_with('=') {
                let mut spec = rest2.trim().to_string();
                let mut op = "=";
                for o in [":::=", "::=", ":=", "+=", "?=", "!=", "="] {
                    if let Some(s) = spec.strip_suffix(o) {
                        op = o;
                        spec = s.trim().to_string();
                        break;
                    }
                }
                let name = self.expand(&spec);
                let mut body: Vec<String> = Vec::new();
                let mut depth = 1;
                let mut closed = false;
                while i < lines.len() {
                    let l = logical_line(&lines, &mut i);
                    let tl = l.trim();
                    if tl == "endef" || tl.starts_with("endef ") || tl.starts_with("endef\t") {
                        depth -= 1;
                        if depth == 0 {
                            closed = true;
                            break;
                        }
                    } else if tl.starts_with("define ") || tl == "define" {
                        depth += 1;
                    }
                    body.push(l);
                }
                if !closed {
                    return Err(MakeError(format!("{}:{lineno}: *** missing 'endef', unterminated 'define'.  Stop.", file)));
                }
                let origin = if mods.contains(&"override") { Origin::Override } else { Origin::File };
                let value = body.join("\n");
                if op == "=" {
                    if self.can_set(&name, origin) {
                        self.vars.insert(name.clone(), VarDef::new(value, true, origin));
                    }
                } else {
                    self.assign(&name, op, &value, origin);
                }
                if mods.contains(&"export") {
                    if let Some(v) = self.vars.get_mut(&name) {
                        v.export = Some(true);
                    }
                }
                continue;
            }
            match kw2 {
                "include" | "-include" | "sinclude" if find_assign(after_mods).is_none() => {
                    let names = self.expand(rest2);
                    let optional = kw2 != "include";
                    for w in words(&names).map(|s| s.to_string()).collect::<Vec<_>>() {
                        let list = if qcore::has_glob_meta(&w) { self.glob(&w) } else { vec![w.clone()] };
                        for n in list {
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
                "vpath" if find_assign(after_mods).is_none() => {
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
                "undefine" => {
                    let n = self.expand(rest2.trim());
                    let origin = if mods.contains(&"override") { Origin::Override } else { Origin::File };
                    if self.can_set(&n, origin) {
                        self.vars.remove(&n);
                    }
                    continue;
                }
                _ => {}
            }
            // export / unexport without assignment.
            if (mods == ["export"] || mods == ["unexport"]) && find_assign(after_mods).is_none() && find_colon(after_mods).is_none() {
                let exp = mods[0] == "export";
                if after_mods.is_empty() {
                    self.export_all = exp;
                } else {
                    let names = self.expand(after_mods);
                    for n in words(&names) {
                        let d = self.vars.entry(n.to_string()).or_insert_with(|| {
                            let mut d = VarDef::new(String::new(), true, Origin::File);
                            d.export = None;
                            d
                        });
                        d.export = Some(exp);
                    }
                }
                continue;
            }
            // Assignment? (The value keeps trailing blanks, as in GNU make.)
            let (_, after_mods_full) = take_modifiers(line.trim_start_matches([' ', '\t']));
            if let Some((name, op, value)) = find_assign(after_mods_full) {
                if !name.is_empty() && !name.contains(char::is_whitespace) || name.contains('$') {
                    let name = self.expand(name);
                    let name = name.trim().to_string();
                    let origin = if mods.contains(&"override") { Origin::Override } else { Origin::File };
                    self.assign(&name, op, value, origin);
                    if mods.contains(&"private") {
                        if let Some(v) = self.vars.get_mut(&name) {
                            v.private = true;
                        }
                    }
                    if mods.contains(&"export") {
                        if let Some(v) = self.vars.get_mut(&name) {
                            v.export = Some(true);
                        }
                    }
                    if mods.contains(&"unexport") {
                        if let Some(v) = self.vars.get_mut(&name) {
                            v.export = Some(false);
                        }
                    }
                    continue;
                }
            }
            // Rule.
            if find_colon(t).is_some() {
                ctx = self.parse_rule(t, &file, lineno)?;
                continue;
            }
            // Something else: GNU's "missing separator".
            let exp = self.expand(t);
            if exp.trim().is_empty() {
                continue;
            }
            let hint = if raw.starts_with("        ") { " (did you mean TAB instead of 8 spaces?)" } else { "" };
            return Err(MakeError(format!("{}:{lineno}: *** missing separator{hint}.  Stop.", file)));
        }
        if let Some(f) = self.fatal.take() {
            return Err(MakeError(f));
        }
        if !conds.is_empty() {
            return Err(MakeError(format!("{}:{}: *** missing 'endif'.  Stop.", file, line0 + lines.len())));
        }
        Ok(())
    }

    fn eval_cond(&mut self, kw: &str, rest: &str) -> MResult<bool> {
        match kw {
            "ifdef" | "ifndef" => {
                let name = self.expand(rest.trim());
                let v = self.lookup(name.trim()).map(|(v, _)| !v.is_empty()).unwrap_or(false);
                Ok(if kw == "ifdef" { v } else { !v })
            }
            "ifeq" | "ifneq" => {
                let (a, b) = self.cond_args(rest)?;
                let a = self.expand(&a);
                let b = self.expand(&b);
                Ok((a == b) == (kw == "ifeq"))
            }
            _ => Err(MakeError(format!("{}: *** invalid syntax in conditional.  Stop.", self.here()))),
        }
    }

    fn cond_args(&self, rest: &str) -> MResult<(String, String)> {
        let r = rest.trim();
        let bad = || MakeError(format!("{}: *** invalid syntax in conditional.  Stop.", self.here()));
        if let Some(inner) = r.strip_prefix('(') {
            let inner = inner.strip_suffix(')').ok_or_else(bad)?;
            let c = find_top(inner, b',').ok_or_else(bad)?;
            return Ok((inner[..c].trim().to_string(), inner[c + 1..].trim().to_string()));
        }
        // "a" "b" or 'a' 'b'
        let mut parts = Vec::new();
        let mut s = r;
        for _ in 0..2 {
            let q = s.chars().next().ok_or_else(bad)?;
            if q != '"' && q != '\'' {
                return Err(bad());
            }
            let end = s[1..].find(q).ok_or_else(bad)? + 1;
            parts.push(s[1..end].to_string());
            s = s[end + 1..].trim_start();
        }
        Ok((parts[0].clone(), parts[1].clone()))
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
                            if r.recipe.is_none() && *start > 0 && start + len <= r.deps.len() {
                                r.deps[..start + len].rotate_right(*len);
                            }
                            let stale = r.recipe.as_ref().is_some_and(|rc| *rc.file != **file || rc.line < *rule_line);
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

    fn parse_rule(&mut self, line: &str, file: &Arc<str>, lineno: usize) -> MResult<Ctx> {
        let colon = find_colon(line).unwrap();
        let targets_raw = &line[..colon];
        let mut rest = &line[colon + 1..];
        let mut double = false;
        if let Some(r) = rest.strip_prefix(':') {
            double = true;
            rest = r;
        }
        // `a b &: deps`: one run of the recipe makes all targets.
        let (targets_raw, grouped) = match targets_raw.strip_suffix('&') {
            Some(t) => (t, true),
            None => (targets_raw, false),
        };
        let targets_s = self.expand(targets_raw);
        let targets = self.split_words_glob(&targets_s);
        let group = if grouped && targets.len() > 1 { targets.clone() } else { Vec::new() };
        if targets.is_empty() {
            return Ok(Ctx::Ignore);
        }
        // Target-specific variable?
        if let Some((name, op, value)) = find_assign(rest) {
            let (mods, name_m) = take_modifiers(name.trim());
            let name = self.expand(name_m);
            let name = name.trim().to_string();
            if !name.is_empty() && !name.contains(char::is_whitespace) {
                let origin = if mods.contains(&"override") { Origin::Override } else { Origin::File };
                let value = value.trim_start();
                let mut d = match op {
                    ":=" | "::=" | ":::=" => VarDef::new(self.expand(value), false, origin),
                    "!=" => {
                        let c = self.expand(value);
                        VarDef::new(self.run_shell(&c).0, true, origin)
                    }
                    _ => VarDef::new(value.to_string(), true, origin),
                };
                d.append = op == "+=";
                d.cond = op == "?=";
                if mods.contains(&"export") {
                    d.export = Some(true);
                }
                d.private = mods.contains(&"private");
                self.any_private |= d.private;
                self.any_extra |= name == ".EXTRA_PREREQS";
                for t in &targets {
                    let pattern = find_percent(t).is_some();
                    let k = if pattern { t.clone() } else { Make::key(t) };
                    let at = self.pattern_vars.iter().position(|(p, _)| pattern && *p == k);
                    let tbl = if pattern { at.map(|i| &self.pattern_vars[i].1) } else { self.target_vars.get(&k) };
                    let old = tbl.and_then(|t| t.get(&name)).cloned();
                    let Some(d) = self.merge_local(&name, old, d.clone()) else { continue };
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
        }
        // Recipe after ';'.
        let (deps_raw, inline_recipe) = match find_top(rest, b';') {
            Some(p) => (&rest[..p], Some(rest[p + 1..].to_string())),
            None => (rest, None),
        };
        // Static pattern rule: targets: tpat: deps
        let (static_pat, deps_raw) = match find_colon(deps_raw) {
            Some(c2) => (Some(self.expand(&deps_raw[..c2]).trim().to_string()), &deps_raw[c2 + 1..]),
            None => (None, deps_raw),
        };
        let deps_s = self.expand(deps_raw);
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
        let recipe = inline_recipe.map(|r| Recipe { lines: vec![r.trim_start().to_string()], file: file.clone(), line: lineno });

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
                        (deps.clone(), None)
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

/// Leading `override`, `export`, `unexport`, `private` keywords.
fn take_modifiers(s: &str) -> (Vec<&'static str>, &str) {
    let mut mods = Vec::new();
    let mut rest = s;
    loop {
        let mut matched = false;
        for m in ["override", "export", "unexport", "private"] {
            if let Some(r) = rest.strip_prefix(m) {
                if r.is_empty() || r.starts_with([' ', '\t']) {
                    // `export = x` is an assignment to a variable named export.
                    let rt = r.trim_start();
                    if rt.starts_with('=') || rt.starts_with(":=") || rt.starts_with("+=") || rt.starts_with("?=") {
                        break;
                    }
                    mods.push(m);
                    rest = rt;
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            break;
        }
    }
    (mods, rest)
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
        assert_eq!(find_colon("C:/x/y.o: foo"), Some(8));
        assert_eq!(find_colon("$(A:.c=.o): foo"), Some(10));
        assert_eq!(find_colon(" C:/x/y.h D:/z.h"), None);
        assert_eq!(name_words("a  b\tC:/Program\\ Files/x\\ y.h \\ z\\\n"), ["a", "b", "C:/Program Files/x y.h", " z\\"]);
        assert_eq!(name_words(" \t"), Vec::<String>::new());
        assert_eq!(name_words("č\\ ž 日本"), ["č ž", "日本"]);
    }

    #[test]
    fn comments() {
        assert_eq!(strip_comment("a # b"), "a ");
        assert_eq!(strip_comment("a \\# b"), "a # b");
    }
}
