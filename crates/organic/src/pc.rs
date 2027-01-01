//! pkg-config, compatible with pkgconf 2.x and freedesktop pkg-config.
//!
//! Windows specifics: `;`-separated search paths (`:` accepted too), the
//! `prefix` variable is redefined from the .pc file's location by default
//! (as pkgconf does on Windows), backslashes in paths are kept rather than
//! treated as escapes, and the default search path is the project's
//! organic prefixes (vcpkg, conda, pixi) plus qpsh's own `lib/pkgconfig`.

use crate::prefix;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const PKGCONF_VERSION: &str = "2.3.0";

// ------------------------------------------------------------ versions

/// rpmvercmp, with `~` sorting before everything (as pkgconf does).
pub fn vercmp(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    loop {
        while i < a.len() && !a[i].is_ascii_alphanumeric() && a[i] != b'~' {
            i += 1;
        }
        while j < b.len() && !b[j].is_ascii_alphanumeric() && b[j] != b'~' {
            j += 1;
        }
        let (ta, tb) = (i < a.len() && a[i] == b'~', j < b.len() && b[j] == b'~');
        if ta || tb {
            if !ta {
                return Ordering::Greater;
            }
            if !tb {
                return Ordering::Less;
            }
            i += 1;
            j += 1;
            continue;
        }
        if i >= a.len() || j >= b.len() {
            break;
        }
        let num = a[i].is_ascii_digit();
        let take = |s: &[u8], mut k: usize| {
            let st = k;
            while k < s.len() && (if num { s[k].is_ascii_digit() } else { s[k].is_ascii_alphabetic() }) {
                k += 1;
            }
            (st, k)
        };
        let (sa, ea) = take(a, i);
        let (sb, eb) = take(b, j);
        i = ea;
        j = eb;
        if sb == eb {
            // Numeric segments are newer than alphabetic ones.
            return if num { Ordering::Greater } else { Ordering::Less };
        }
        let (mut x, mut y) = (&a[sa..ea], &b[sb..eb]);
        if num {
            while x.len() > 1 && x[0] == b'0' {
                x = &x[1..];
            }
            while y.len() > 1 && y[0] == b'0' {
                y = &y[1..];
            }
            match x.len().cmp(&y.len()) {
                Ordering::Equal => {}
                o => return o,
            }
        }
        match x.cmp(y) {
            Ordering::Equal => {}
            o => return o,
        }
    }
    match (i >= a.len(), j >= b.len()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Less,
        _ => Ordering::Greater,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Any,
    Lt,
    Le,
    Eq,
    Ne,
    Ge,
    Gt,
}

impl Op {
    fn parse(s: &str) -> Option<Op> {
        Some(match s {
            "<" => Op::Lt,
            "<=" => Op::Le,
            "=" | "==" => Op::Eq,
            "!=" => Op::Ne,
            ">=" => Op::Ge,
            ">" => Op::Gt,
            _ => return None,
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Op::Any => "",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Eq => "=",
            Op::Ne => "!=",
            Op::Ge => ">=",
            Op::Gt => ">",
        }
    }
    pub fn ok(self, have: &str, want: &str) -> bool {
        let c = vercmp(have, want);
        match self {
            Op::Any => true,
            Op::Lt => c == Ordering::Less,
            Op::Le => c != Ordering::Greater,
            Op::Eq => c == Ordering::Equal,
            Op::Ne => c != Ordering::Equal,
            Op::Ge => c != Ordering::Less,
            Op::Gt => c == Ordering::Greater,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dep {
    pub name: String,
    pub op: Op,
    pub version: String,
}

impl std::fmt::Display for Dep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.op == Op::Any { write!(f, "{}", self.name) } else { write!(f, "{} {} {}", self.name, self.op.as_str(), self.version) }
    }
}

/// `foo >= 1.0, bar baz < 2` (commas or blanks between entries).
pub fn parse_deps(s: &str) -> Vec<Dep> {
    let mut toks: Vec<String> = Vec::new();
    let mut cur = String::new();
    let flush = |cur: &mut String, toks: &mut Vec<String>| {
        if !cur.is_empty() {
            toks.push(std::mem::take(cur));
        }
    };
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == ',' || c.is_whitespace() {
            flush(&mut cur, &mut toks);
        } else if "<>=!".contains(c) {
            flush(&mut cur, &mut toks);
            let mut op = c.to_string();
            if i + 1 < b.len() && b[i + 1] == '=' {
                op.push('=');
                i += 1;
            }
            toks.push(op);
        } else {
            cur.push(c);
        }
        i += 1;
    }
    flush(&mut cur, &mut toks);
    let mut out = Vec::new();
    let mut k = 0;
    while k < toks.len() {
        let name = toks[k].clone();
        k += 1;
        if Op::parse(&name).is_some() {
            continue;
        }
        let mut d = Dep { name, op: Op::Any, version: String::new() };
        if k + 1 < toks.len() + 1 && k < toks.len() {
            if let Some(op) = Op::parse(&toks[k]) {
                d.op = op;
                d.version = toks.get(k + 1).cloned().unwrap_or_default();
                k += 2;
            }
        }
        out.push(d);
    }
    out
}

// ------------------------------------------------------------ .pc files

#[derive(Clone, Debug, Default)]
pub struct Pc {
    /// Module name (file stem).
    pub module: String,
    pub path: PathBuf,
    /// Variables, expanded, in definition order.
    pub vars: Vec<(String, String)>,
    /// Fields by lowercased keyword, expanded.
    pub fields: HashMap<String, String>,
}

impl Pc {
    /// Whether this is a static library and nothing else: one of vcpkg's
    /// static triplets. What it needs has to be linked too, `--static` or not.
    fn static_only(&self) -> bool {
        let p = qcore::display_path(&self.path).to_ascii_lowercase();
        p.split_once("/vcpkg_installed/").and_then(|(_, r)| r.split('/').next()).is_some_and(|t| t.contains("-static"))
    }
    /// Whether it is in a conda environment (organic's, or conda's own):
    /// `<env>/Library/lib/pkgconfig/x.pc`.
    fn from_conda(&self) -> bool {
        self.path.ancestors().skip(3).take(2).any(|d| d.join("conda-meta").is_dir())
    }
    pub fn field(&self, k: &str) -> &str {
        self.fields.get(&k.to_ascii_lowercase()).map(|s| s.as_str()).unwrap_or("")
    }
    pub fn var(&self, k: &str) -> Option<&str> {
        self.vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }
    pub fn version(&self) -> &str {
        self.field("version")
    }
    pub fn display_name(&self) -> &str {
        let n = self.field("name");
        if n.is_empty() { &self.module } else { n }
    }
}

pub struct ParseOpts<'a> {
    pub define_prefix: bool,
    pub prefix_var: &'a str,
    /// --define-variable values (win over the file).
    pub globals: &'a [(String, String)],
    pub sysroot: &'a str,
}

/// Logical lines: comments stripped (`\#` kept), backslash-newline joined.
fn logical_lines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let mut line = String::with_capacity(raw.len());
        let mut chars = raw.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\\' && chars.peek() == Some(&'#') {
                line.push('#');
                chars.next();
            } else if c == '#' {
                break;
            } else {
                line.push(c);
            }
        }
        if line.ends_with('\\') && !line.ends_with("\\\\") {
            line.pop();
            cur.push_str(&line);
            continue;
        }
        cur.push_str(&line);
        out.push(std::mem::take(&mut cur));
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn expand(s: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'$' && i + 1 < b.len() {
            if b[i + 1] == b'$' {
                out.push('$');
                i += 2;
                continue;
            }
            if b[i + 1] == b'{' {
                if let Some(end) = s[i + 2..].find('}') {
                    let name = &s[i + 2..i + 2 + end];
                    out.push_str(&lookup(name).unwrap_or_default());
                    i += end + 3;
                    continue;
                }
            }
        }
        let c = s[i..].chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Parse a .pc file. Errors are (line, message) for --validate.
pub fn parse(path: &Path, module: &str, o: &ParseOpts) -> Result<(Pc, Vec<String>), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_text(path, module, &String::from_utf8_lossy(&bytes), o)
}

/// [`parse`] for text that is, or would be, in the file `path`.
fn parse_text(path: &Path, module: &str, text: &str, o: &ParseOpts) -> Result<(Pc, Vec<String>), String> {
    let pcfiledir = qcore::display_path(path.parent().unwrap_or(Path::new(".")));
    let mut pc = Pc { module: module.to_string(), path: path.to_path_buf(), ..Default::default() };
    pc.vars.push(("pcfiledir".into(), pcfiledir.clone()));
    pc.vars.push(("pc_sysrootdir".into(), o.sysroot.to_string()));
    pc.vars.push(("pc_top_builddir".into(), "$(top_builddir)".into()));
    let mut warnings = Vec::new();
    // define-prefix: <prefix>/lib/pkgconfig or <prefix>/share/pkgconfig
    let relocated: Option<String> = if o.define_prefix {
        let lower = pcfiledir.to_lowercase();
        if lower.ends_with("/lib/pkgconfig") || lower.ends_with("/share/pkgconfig") {
            let p = Path::new(&pcfiledir);
            p.parent().and_then(|x| x.parent()).map(qcore::display_path)
        } else {
            None
        }
    } else {
        None
    };
    let mut orig_prefix: Option<String> = None;
    for (n, line) in logical_lines(text).iter().enumerate() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let key_end = t.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')).unwrap_or(t.len());
        let key = &t[..key_end];
        let rest = t[key_end..].trim_start();
        if key.is_empty() || rest.is_empty() {
            warnings.push(format!("line {}: not a variable or field: {t}", n + 1));
            continue;
        }
        let sep = rest.as_bytes()[0];
        let raw_val = rest[1..].trim();
        let lookup = |name: &str| -> Option<String> {
            if let Some((_, v)) = o.globals.iter().find(|(k, _)| k == name) {
                return Some(v.clone());
            }
            pc.vars.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.clone())
        };
        match sep {
            b'=' => {
                if o.globals.iter().any(|(k, _)| k == key) {
                    continue;
                }
                let mut val = expand(raw_val, &lookup);
                if let Some(r) = &relocated {
                    if key == o.prefix_var {
                        orig_prefix = Some(val.clone());
                        val = r.clone();
                    } else if let Some(op) = &orig_prefix {
                        if !op.is_empty() && val.starts_with(op.as_str()) && op != r {
                            val = format!("{r}{}", &val[op.len()..]);
                        }
                    }
                }
                pc.vars.push((key.to_string(), val));
            }
            b':' => {
                let val = expand(raw_val, &lookup);
                pc.fields.insert(key.to_ascii_lowercase(), val);
            }
            _ => warnings.push(format!("line {}: expected '=' or ':' after '{key}'", n + 1)),
        }
    }
    Ok((pc, warnings))
}

// ------------------------------------------------------------ fragments

/// Split a Cflags/Libs value into words: blanks separate, quotes group,
/// and a backslash escapes only a blank, quote, `#`, `$` or backslash
/// (so `C:\dir` stays a path).
pub fn split_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut have = false;
    let mut q: Option<char> = None;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match (q, c) {
            (Some(qc), c) if c == qc => q = None,
            (Some('"'), '\\') if matches!(it.peek(), Some('"' | '\\' | '$')) => cur.push(it.next().unwrap()),
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => {
                q = Some(c);
                have = true;
            }
            (None, '\\') if matches!(it.peek(), Some(' ' | '\t' | '"' | '\'' | '\\' | '#' | '$')) => {
                cur.push(it.next().unwrap());
                have = true;
            }
            (None, c) if c.is_whitespace() => {
                if have || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                have = false;
            }
            (None, c) => {
                cur.push(c);
                have = true;
            }
        }
    }
    if have || !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frag {
    /// 'I', 'L', 'l', 'D' or 0 for anything else.
    pub kind: u8,
    /// Value after the flag (for kind 0: the whole word).
    pub data: String,
}

impl Frag {
    pub fn render(&self, msvc: bool) -> String {
        match self.kind {
            b'L' if msvc => format!("/libpath:{}", self.data),
            b'l' if msvc => {
                if self.data.ends_with(".lib") { self.data.clone() } else { format!("{}.lib", self.data) }
            }
            0 => self.data.clone(),
            k => format!("-{}{}", k as char, self.data),
        }
    }
}

/// A library by its path (`C:\x\z.lib`) with `/`: CMake takes what follows a `\` for an escape.
fn slashes(w: &str) -> String {
    match w.as_bytes() {
        [d, b':', b'\\', ..] if d.is_ascii_alphabetic() => w.replace('\\', "/"),
        _ => w.to_string(),
    }
}

pub fn fragments(s: &str) -> Vec<Frag> {
    let words = split_words(s);
    let mut out = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let w = &words[i];
        let kind = match w.as_bytes() {
            [b'-', k @ (b'I' | b'L' | b'l' | b'D'), ..] => *k,
            _ => 0,
        };
        if kind != 0 {
            let mut data = w[2..].to_string();
            if data.is_empty() && i + 1 < words.len() {
                i += 1;
                data = words[i].clone();
            }
            if kind == b'I' || kind == b'L' {
                data = data.replace('\\', "/");
            }
            out.push(Frag { kind, data });
        } else if matches!(w.as_str(), "-isystem" | "-idirafter" | "-include" | "-framework" | "-Xlinker") && i + 1 < words.len() {
            // Flag with a separate argument: keep the pair together.
            out.push(Frag { kind: 0, data: format!("{w} {}", quote(&slashes(&words[i + 1]))) });
            i += 1;
        } else {
            out.push(Frag { kind: 0, data: slashes(w) });
        }
        i += 1;
    }
    out
}

/// Escape a word for the shell the way pkgconf does.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, ' ' | '\t' | '"' | '\'' | '\\' | '$' | '`' | '(' | ')' | '&' | ';' | '|' | '<' | '>' | '*' | '?') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

// ------------------------------------------------------------ the tool

#[derive(Default)]
struct Opts {
    cflags: bool,
    cflags_i: bool,
    cflags_other: bool,
    libs: bool,
    libs_l_big: bool,
    libs_l: bool,
    libs_other: bool,
    static_: bool,
    modversion: bool,
    exists: bool,
    variable: Vec<String>,
    print_variables: bool,
    atleast: Option<String>,
    exact: Option<String>,
    max: Option<String>,
    list_all: bool,
    list_names: bool,
    print_requires: bool,
    print_requires_private: bool,
    print_provides: bool,
    path: bool,
    validate: bool,
    print_errors: bool,
    silence_errors: bool,
    short_errors: bool,
    errors_to_stdout: bool,
    msvc: bool,
    keep_sys_cflags: bool,
    keep_sys_libs: bool,
    define_prefix: Option<bool>,
    prefix_var: String,
    defines: Vec<(String, String)>,
    with_path: Vec<String>,
    env_only: bool,
    debug: bool,
}

fn getenv<'a>(env: &'a [(String, String)], k: &str) -> Option<&'a str> {
    env.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
}

/// The search path: --with-path, PKG_CONFIG_PATH, then PKG_CONFIG_LIBDIR
/// or the default (organic prefixes of the cwd, qpsh's own lib/pkgconfig).
pub fn search_path(cwd: &Path, env: &[(String, String)], with_path: &[String], env_only: bool) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut add = |p: PathBuf| {
        if !dirs.iter().any(|d| prefix::same_path(d, &p)) {
            dirs.push(p);
        }
    };
    for d in with_path {
        add(qcore::resolve(cwd, d));
    }
    if let Some(p) = getenv(env, "PKG_CONFIG_PATH") {
        for d in prefix::split_list(p) {
            add(qcore::resolve(cwd, &d));
        }
    }
    match getenv(env, "PKG_CONFIG_LIBDIR") {
        Some(p) => {
            for d in prefix::split_list(p) {
                add(qcore::resolve(cwd, &d));
            }
        }
        None if !env_only => {
            for d in default_path(cwd, env) {
                add(d);
            }
        }
        None => {}
    }
    dirs
}

pub fn default_path(cwd: &Path, env: &[(String, String)]) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = prefix::detect(cwd, env).iter().flat_map(|p| p.pkgconfig_dirs()).collect();
    if let Some(root) = std::env::current_exe().ok().and_then(|e| e.parent().and_then(|b| b.parent()).map(|p| p.to_path_buf())) {
        for rel in ["lib/pkgconfig", "share/pkgconfig"] {
            let d = root.join(rel);
            if d.is_dir() {
                v.push(d);
            }
        }
    }
    v
}

/// The library to link for a package with these files, if it has headers
/// and a library but no .pc file: the one with its name, or its only one.
fn lib_without_pc(name: &str, files: &[&str]) -> Option<String> {
    let lower: Vec<String> = files.iter().map(|f| f.to_ascii_lowercase()).collect();
    if lower.iter().any(|f| f.ends_with(".pc")) || !lower.iter().any(|f| f.starts_with("library/include/")) {
        return None;
    }
    let mut libs: Vec<&str> = files.iter().zip(&lower).filter(|(_, l)| l.starts_with("library/lib/") && l.ends_with(".lib") && l.matches('/').count() == 2 && !l.contains("static")).map(|(f, _)| &f["library/lib/".len()..f.len() - ".lib".len()]).collect();
    // libfoo.lib next to foo.lib is the same one, for -lfoo (install.rs).
    let all = libs.clone();
    libs.retain(|l| !l.strip_prefix("lib").is_some_and(|short| all.contains(&short)));
    let named = libs.iter().find(|l| l.eq_ignore_ascii_case(name.strip_prefix("lib").unwrap_or(name)));
    named.or(if libs.len() == 1 { libs.first() } else { None }).map(|l| l.to_string())
}

struct Db<'a> {
    dirs: Vec<PathBuf>,
    cwd: &'a Path,
    cache: HashMap<String, Option<Pc>>,
    popts: ParseOpts<'a>,
    /// name -> .pc path, filled on demand for Provides and --list-all.
    all: Option<Vec<(String, PathBuf)>>,
}

impl<'a> Db<'a> {
    fn find_file(&self, name: &str) -> Option<PathBuf> {
        if name.ends_with(".pc") {
            let p = qcore::resolve(self.cwd, name);
            if p.is_file() {
                return Some(p);
            }
        }
        let file = format!("{name}.pc");
        self.dirs.iter().map(|d| d.join(&file)).find(|p| p.is_file())
    }

    fn virtual_pc(&self, name: &str) -> Option<Pc> {
        if name != "pkg-config" && name != "pkgconf" {
            return None;
        }
        let mut pc = Pc { module: name.into(), ..Default::default() };
        pc.fields.insert("name".into(), name.into());
        pc.fields.insert("description".into(), "virtual package defining pkgconf API version supported".into());
        pc.fields.insert("version".into(), PKGCONF_VERSION.into());
        let path = self.dirs.iter().map(|d| qcore::display_path(d)).collect::<Vec<_>>().join(";");
        pc.vars.push(("pc_path".into(), path));
        Some(pc)
    }

    /// A library that conda-forge packages without its .pc file (zimg,
    /// snappy): what the file would say, from the package's record.
    fn conda_pc(&self, name: &str) -> Option<Pc> {
        for dir in self.dirs.iter().filter(|d| d.ends_with("Library/lib/pkgconfig")) {
            let Some(env) = dir.ancestors().nth(3) else { continue };
            let Ok(records) = std::fs::read_dir(env.join("conda-meta")) else { continue };
            for r in records.flatten() {
                let file = r.file_name().to_string_lossy().into_owned();
                // <name>-<version>-<build>.json
                let Some(package) = file.strip_suffix(".json").and_then(|f| f.rsplitn(3, '-').nth(2)) else { continue };
                if !package.eq_ignore_ascii_case(name) && !package.strip_prefix("lib").is_some_and(|p| p.eq_ignore_ascii_case(name)) {
                    continue;
                }
                let Some(rec) = std::fs::read_to_string(r.path()).ok().and_then(|t| crate::value::parse_json(&t).ok()) else { continue };
                let files: Vec<&str> = rec.get("files").map(|f| f.arr()).unwrap_or(&[]).iter().filter_map(|f| f.str()).collect();
                let Some(lib) = lib_without_pc(name, &files) else { continue };
                let version = rec.get("version").and_then(|v| v.str()).unwrap_or("0");
                let text = format!(
                    "prefix={}\nlibdir=${{prefix}}/lib\nincludedir=${{prefix}}/include\n\nName: {name}\nDescription: {package} from conda, which has no .pc file\nVersion: {version}\nLibs: -L${{libdir}} -l{lib}\nCflags: -I${{includedir}}\n",
                    qcore::display_path(&env.join("Library"))
                );
                return parse_text(&dir.join(format!("{name}.pc")), name, &text, &self.popts).ok().map(|(pc, _)| pc);
            }
        }
        None
    }

    fn load(&mut self, name: &str) -> Option<Pc> {
        if let Some(c) = self.cache.get(name) {
            return c.clone();
        }
        let found = match self.find_file(name) {
            Some(path) => {
                let module = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                parse(&path, &module, &self.popts).ok().map(|(pc, _)| pc)
            }
            None => self.virtual_pc(name).or_else(|| self.by_provides(name)).or_else(|| self.conda_pc(name)),
        };
        self.cache.insert(name.to_string(), found.clone());
        found
    }

    fn list(&mut self) -> Vec<(String, PathBuf)> {
        if let Some(a) = &self.all {
            return a.clone();
        }
        let mut v: Vec<(String, PathBuf)> = Vec::new();
        for d in &self.dirs {
            let Ok(rd) = std::fs::read_dir(d) else { continue };
            let mut here: Vec<(String, PathBuf)> = rd
                .flatten()
                .filter_map(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    n.strip_suffix(".pc").map(|m| (m.to_string(), e.path()))
                })
                .collect();
            here.sort();
            for (m, p) in here {
                if !v.iter().any(|(x, _)| x.eq_ignore_ascii_case(&m)) {
                    v.push((m, p));
                }
            }
        }
        self.all = Some(v.clone());
        v
    }

    fn by_provides(&mut self, name: &str) -> Option<Pc> {
        for (m, p) in self.list() {
            let Ok((pc, _)) = parse(&p, &m, &self.popts) else { continue };
            if parse_deps(pc.field("provides")).iter().any(|d| d.name == name) {
                return Some(pc);
            }
        }
        None
    }
}

struct Errors<'a> {
    out: &'a mut dyn Write,
    show: bool,
    short: bool,
}

impl Errors<'_> {
    fn say(&mut self, s: &str) {
        if self.show {
            let _ = writeln!(self.out, "{s}");
        }
    }
    fn not_found(&mut self, name: &str, by: Option<&str>) {
        if !self.show {
            return;
        }
        match by {
            Some(p) => self.say(&format!("Package '{name}', required by '{p}', not found")),
            None if self.short => self.say(&format!("Package '{name}' not found")),
            None => {
                self.say(&format!(
                    "Package {name} was not found in the pkg-config search path.\nPerhaps you should add the directory containing `{name}.pc'\nto the PKG_CONFIG_PATH environment variable\nPackage '{name}' not found"
                ));
            }
        }
    }
}

fn help() -> &'static str {
    "Usage: pkg-config [OPTION...] PACKAGE...\n\
  --cflags, --cflags-only-I, --cflags-only-other\n\
  --libs, --libs-only-l, --libs-only-L, --libs-only-other, --static\n\
  --modversion, --variable=NAME, --print-variables, --path\n\
  --exists, --atleast-version=V, --exact-version=V, --max-version=V\n\
  --atleast-pkgconfig-version=V, --version\n\
  --list-all, --list-package-names, --print-requires, --print-requires-private, --print-provides\n\
  --define-variable=NAME=VALUE, --define-prefix, --dont-define-prefix, --prefix-variable=NAME\n\
  --msvc-syntax, --keep-system-cflags, --keep-system-libs, --with-path=DIR, --env-only\n\
  --print-errors, --short-errors, --silence-errors, --errors-to-stdout, --validate\n\
\n\
Search path: --with-path, PKG_CONFIG_PATH, then PKG_CONFIG_LIBDIR or the\n\
default: the current project's organic prefixes (vcpkg, conda, pixi,\n\
ORGANIC_PREFIX) and qpsh's own lib/pkgconfig. `organic` shows them.\n"
}

/// The `pkg-config` / `pkgconf` applet.
pub fn main(args: &[String], ctx: &mut qcore::Ctx) -> i32 {
    let mut o = Opts { prefix_var: "prefix".into(), ..Default::default() };
    let mut pkgs: Vec<String> = Vec::new();
    let mut i = 1;
    let takes = |name: &str| {
        matches!(
            name,
            "variable" | "atleast-version" | "exact-version" | "max-version" | "atleast-pkgconfig-version" | "define-variable" | "prefix-variable" | "with-path" | "maximum-traverse-depth" | "relocate" | "personality"
        )
    };
    let env = ctx.env;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        let Some(long) = a.strip_prefix("--") else {
            if a == "-?" || a == "-h" {
                let _ = ctx.stdout.write_all(help().as_bytes());
                return 0;
            }
            pkgs.push(a.clone());
            continue;
        };
        if long.is_empty() {
            pkgs.extend(args[i..].iter().cloned());
            break;
        }
        let (name, mut val) = match long.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (long, None),
        };
        if takes(name) && val.is_none() {
            val = args.get(i).cloned();
            i += 1;
        }
        let v = val.clone().unwrap_or_default();
        match name {
            "version" => {
                let _ = writeln!(ctx.stdout, "{PKGCONF_VERSION}");
                return 0;
            }
            "about" | "help" | "usage" => {
                let _ = ctx.stdout.write_all(help().as_bytes());
                return 0;
            }
            "atleast-pkgconfig-version" => return if vercmp(PKGCONF_VERSION, &v) != Ordering::Less { 0 } else { 1 },
            "cflags" => o.cflags = true,
            "cflags-only-I" => o.cflags_i = true,
            "cflags-only-other" => o.cflags_other = true,
            "libs" => o.libs = true,
            "libs-only-L" => o.libs_l_big = true,
            "libs-only-l" => o.libs_l = true,
            "libs-only-other" => o.libs_other = true,
            "static" => o.static_ = true,
            "shared" | "pure" | "uninstalled" | "no-uninstalled" | "no-provides" | "no-cache" | "fragment-tree" | "solution" | "simulate" | "dump-personality" | "internal-cflags" => {}
            "modversion" => o.modversion = true,
            "exists" => o.exists = true,
            "variable" => o.variable.push(v),
            "print-variables" => o.print_variables = true,
            "atleast-version" => o.atleast = Some(v),
            "exact-version" => o.exact = Some(v),
            "max-version" => o.max = Some(v),
            "list-all" => o.list_all = true,
            "list-package-names" => o.list_names = true,
            "print-requires" => o.print_requires = true,
            "print-requires-private" => o.print_requires_private = true,
            "print-provides" => o.print_provides = true,
            "path" => o.path = true,
            "validate" => o.validate = true,
            "print-errors" => o.print_errors = true,
            "silence-errors" => o.silence_errors = true,
            "short-errors" => o.short_errors = true,
            "errors-to-stdout" => o.errors_to_stdout = true,
            "msvc-syntax" => o.msvc = true,
            "keep-system-cflags" => o.keep_sys_cflags = true,
            "keep-system-libs" => o.keep_sys_libs = true,
            "define-prefix" => o.define_prefix = Some(true),
            "dont-define-prefix" => o.define_prefix = Some(false),
            "prefix-variable" => o.prefix_var = v,
            "define-variable" => match v.split_once('=') {
                Some((k, x)) => o.defines.push((k.to_string(), x.to_string())),
                None => {
                    let _ = writeln!(ctx.stderr, "pkg-config: --define-variable argument does not have a value for the variable");
                    return 1;
                }
            },
            "with-path" => o.with_path.push(v),
            "env-only" => o.env_only = true,
            "debug" => o.debug = true,
            "maximum-traverse-depth" | "relocate" | "personality" => {}
            _ => {
                let _ = writeln!(ctx.stderr, "pkg-config: unknown option --{name}");
                return 1;
            }
        }
    }
    if getenv(env, "PKG_CONFIG_DONT_DEFINE_PREFIX").is_some() && o.define_prefix.is_none() {
        o.define_prefix = Some(false);
    }
    if getenv(env, "PKG_CONFIG_ALLOW_SYSTEM_CFLAGS").is_some() {
        o.keep_sys_cflags = true;
    }
    if getenv(env, "PKG_CONFIG_ALLOW_SYSTEM_LIBS").is_some() {
        o.keep_sys_libs = true;
    }
    if getenv(env, "PKG_CONFIG_DEBUG_SPEW").is_some() {
        o.debug = true;
    }
    let sysroot = getenv(env, "PKG_CONFIG_SYSROOT_DIR").unwrap_or("").replace('\\', "/");
    let dirs = search_path(ctx.cwd, env, &o.with_path, o.env_only);
    if o.debug {
        for d in &dirs {
            let _ = writeln!(ctx.stderr, "pkg-config: search path: {}", qcore::display_path(d));
        }
    }
    let defines = o.defines.clone();
    let prefix_var = o.prefix_var.clone();
    let mut db = Db {
        dirs,
        cwd: ctx.cwd,
        cache: HashMap::new(),
        popts: ParseOpts { define_prefix: o.define_prefix.unwrap_or(true), prefix_var: &prefix_var, globals: &defines, sysroot: &sysroot },
        all: None,
    };

    if o.list_all || o.list_names {
        let mut out = std::io::BufWriter::new(&mut *ctx.stdout);
        let mut entries: Vec<Pc> = ["pkg-config", "pkgconf"].iter().filter_map(|n| db.virtual_pc(n)).collect();
        for (m, p) in db.list() {
            if let Ok((pc, _)) = parse(&p, &m, &db.popts) {
                entries.push(pc);
            }
        }
        for pc in &entries {
            if o.list_names {
                let _ = writeln!(out, "{}", pc.module);
                continue;
            }
            let _ = writeln!(out, "{:<30} {} - {}", pc.module, pc.display_name(), pc.field("description"));
            for d in parse_deps(pc.field("provides")) {
                if d.name != pc.module {
                    let _ = writeln!(out, "{:<30} {} - {} (provided by {})", d.name, pc.display_name(), pc.field("description"), pc.module);
                }
            }
        }
        let _ = out.flush();
        return 0;
    }

    let deps = parse_deps(&pkgs.join(" "));
    if deps.is_empty() {
        let _ = writeln!(ctx.stderr, "Please specify at least one package name on the command line.");
        return 1;
    }
    // Quiet queries print errors only with --print-errors.
    let quiet = o.exists || o.atleast.is_some() || o.exact.is_some() || o.max.is_some();
    let show_errors = !o.silence_errors && (o.print_errors || !quiet);
    let mut errbuf: Vec<u8> = Vec::new();
    let mut errs = Errors { out: &mut errbuf, show: show_errors, short: o.short_errors };

    // Resolve the requested packages.
    let mut roots: Vec<Pc> = Vec::new();
    let mut ok = true;
    for d in &deps {
        let Some(pc) = db.load(&d.name) else {
            errs.not_found(&d.name, None);
            ok = false;
            continue;
        };
        let mut want: Vec<(Op, String)> = Vec::new();
        if d.op != Op::Any {
            want.push((d.op, d.version.clone()));
        }
        if let Some(v) = &o.atleast {
            want.push((Op::Ge, v.clone()));
        }
        if let Some(v) = &o.exact {
            want.push((Op::Eq, v.clone()));
        }
        if let Some(v) = &o.max {
            want.push((Op::Le, v.clone()));
        }
        for (op, v) in want {
            if !op.ok(pc.version(), &v) {
                errs.say(&format!(
                    "Package dependency requirement '{} {} {}' could not be satisfied.\nPackage '{}' has version '{}', required version is '{} {}'",
                    d.name,
                    op.as_str(),
                    v,
                    d.name,
                    pc.version(),
                    op.as_str(),
                    v
                ));
                ok = false;
            }
        }
        roots.push(pc);
    }

    let want_cflags = o.cflags || o.cflags_i || o.cflags_other;
    let want_libs = o.libs || o.libs_l || o.libs_l_big || o.libs_other;
    // Walk the dependency graph (pre-order, each package once).
    let mut order: Vec<Pc> = Vec::new();
    // Modules reachable through Requires alone (their Libs count without --static).
    let mut public: Vec<String> = Vec::new();
    if ok && (want_cflags || want_libs || o.exists || quiet) {
        let mut seen: Vec<String> = Vec::new();
        let mut stack: Vec<(Pc, bool)> = roots.iter().rev().map(|p| (p.clone(), false)).collect();
        // (pc, reached only through Requires.private)
        while let Some((pc, private)) = stack.pop() {
            if seen.contains(&pc.module) {
                continue;
            }
            seen.push(pc.module.clone());
            let mut kids: Vec<(Dep, bool)> = parse_deps(pc.field("requires")).into_iter().map(|d| (d, private)).collect();
            let hide = private || !pc.static_only();
            kids.extend(parse_deps(pc.field("requires.private")).into_iter().map(|d| (d, hide)));
            let mut push_kids = Vec::new();
            for (d, priv_) in kids {
                match db.load(&d.name) {
                    Some(k) => {
                        if d.op != Op::Any && !d.op.ok(k.version(), &d.version) {
                            errs.say(&format!("Package dependency requirement '{d}' could not be satisfied.\nPackage '{}' has version '{}', required version is '{} {}'", d.name, k.version(), d.op.as_str(), d.version));
                            ok = false;
                        }
                        push_kids.push((k, priv_));
                    }
                    // conda-forge splits packages without following their
                    // .pc files: harfbuzz.pc asks for glib-2.0, which is in
                    // a package of its own (with Python). Only harfbuzz's
                    // glib headers need it.
                    None if priv_ && !o.static_ && pc.from_conda() => {}
                    None => {
                        errs.not_found(&d.name, Some(&pc.module));
                        ok = false;
                    }
                }
            }
            for k in push_kids.into_iter().rev() {
                stack.push(k);
            }
            order.push(pc.clone());
            let _ = private;
        }
        // A package goes before the ones it needs, however they were listed.
        let mut sorted: Vec<String> = Vec::new();
        let mut entered: Vec<String> = Vec::new();
        // (module, its dependencies are done)
        let mut stack: Vec<(String, bool)> = roots.iter().map(|p| (p.module.clone(), false)).collect();
        while let Some((m, done)) = stack.pop() {
            if done {
                sorted.push(m);
            } else if !entered.contains(&m) {
                entered.push(m.clone());
                stack.push((m.clone(), true));
                if let Some(pc) = order.iter().find(|p| p.module == m) {
                    let kids = ["requires", "requires.private"].map(|f| parse_deps(pc.field(f)));
                    stack.extend(kids.into_iter().flatten().filter_map(|d| db.load(&d.name)).map(|p| (p.module, false)));
                }
            }
        }
        order.sort_by_key(|pc| std::cmp::Reverse(sorted.iter().position(|m| *m == pc.module)));
        let mut stack: Vec<String> = roots.iter().map(|p| p.module.clone()).collect();
        while let Some(m) = stack.pop() {
            if public.contains(&m) {
                continue;
            }
            if let Some(pc) = db.load(&m) {
                public.push(m);
                stack.extend(parse_deps(pc.field("requires")).into_iter().filter_map(|d| db.load(&d.name)).map(|p| p.module));
            }
        }
    }
    let flush_errs = |ctx: &mut qcore::Ctx, buf: &[u8], to_stdout: bool| {
        if !buf.is_empty() {
            let w: &mut dyn Write = if to_stdout { &mut *ctx.stdout } else { &mut *ctx.stderr };
            let _ = w.write_all(buf);
        }
    };
    if !ok {
        flush_errs(ctx, &errbuf, o.errors_to_stdout);
        return 1;
    }
    flush_errs(ctx, &errbuf, o.errors_to_stdout);

    let mut out = std::io::BufWriter::new(&mut *ctx.stdout);
    if o.validate {
        return 0;
    }
    if o.modversion {
        for pc in &roots {
            let _ = writeln!(out, "{}", pc.version());
        }
    }
    if o.path {
        for pc in &roots {
            let _ = writeln!(out, "{}", qcore::display_path(&pc.path));
        }
    }
    for var in &o.variable {
        let vals: Vec<String> = roots.iter().map(|pc| pc.var(var).unwrap_or("").to_string()).collect();
        let _ = writeln!(out, "{}", vals.join(" ").trim());
    }
    if o.print_variables {
        for pc in &roots {
            for (k, _) in &pc.vars {
                if k == "pc_sysrootdir" || k == "pc_top_builddir" {
                    continue;
                }
                let _ = writeln!(out, "{k}");
            }
        }
    }
    if o.print_provides {
        for pc in &roots {
            for d in parse_deps(pc.field("provides")) {
                let _ = writeln!(out, "{d}");
            }
            let _ = writeln!(out, "{} = {}", pc.module, pc.version());
        }
    }
    if o.print_requires || o.print_requires_private {
        for pc in &roots {
            let f = if o.print_requires { "requires" } else { "requires.private" };
            for d in parse_deps(pc.field(f)) {
                let _ = writeln!(out, "{d}");
            }
        }
    }
    if want_cflags || want_libs {
        let sys_inc: Vec<String> = getenv(env, "PKG_CONFIG_SYSTEM_INCLUDE_PATH").map(prefix::split_list).unwrap_or_default().iter().map(|s| s.replace('\\', "/").to_lowercase()).collect();
        let sys_lib: Vec<String> = getenv(env, "PKG_CONFIG_SYSTEM_LIBRARY_PATH").map(prefix::split_list).unwrap_or_default().iter().map(|s| s.replace('\\', "/").to_lowercase()).collect();
        let sysroot_fix = |f: &mut Frag| {
            if !sysroot.is_empty() && (f.kind == b'I' || f.kind == b'L') && f.data.starts_with('/') && !f.data.starts_with(&sysroot) {
                f.data = format!("{}{}", sysroot.trim_end_matches('/'), f.data);
            }
        };
        let mut words: Vec<String> = Vec::new();
        if want_cflags {
            let mut fr: Vec<Frag> = Vec::new();
            for pc in &order {
                fr.extend(fragments(pc.field("cflags")));
            }
            for pc in order.iter().filter(|pc| o.static_ || pc.static_only()) {
                fr.extend(fragments(pc.field("cflags.private")));
            }
            let mut kept: Vec<Frag> = Vec::new();
            for mut f in fr {
                sysroot_fix(&mut f);
                if f.kind == b'I' && !o.keep_sys_cflags && sys_inc.contains(&f.data.to_lowercase()) {
                    continue;
                }
                let sel = match f.kind {
                    b'I' => o.cflags || o.cflags_i,
                    _ => o.cflags || o.cflags_other,
                };
                if sel && !kept.contains(&f) {
                    kept.push(f);
                }
            }
            words.extend(kept.iter().map(|f| quote_frag(&f.render(o.msvc), f)));
        }
        if want_libs {
            let mut fr: Vec<Frag> = Vec::new();
            for pc in &order {
                if !o.static_ && !public.contains(&pc.module) {
                    continue;
                }
                fr.extend(fragments(pc.field("libs")));
                if o.static_ || pc.static_only() {
                    fr.extend(fragments(pc.field("libs.private")));
                }
            }
            let mut kept: Vec<Frag> = Vec::new();
            for mut f in fr {
                sysroot_fix(&mut f);
                if f.kind == b'L' && !o.keep_sys_libs && sys_lib.contains(&f.data.to_lowercase()) {
                    continue;
                }
                let sel = match f.kind {
                    b'L' => o.libs || o.libs_l_big,
                    b'l' => o.libs || o.libs_l,
                    _ => o.libs || o.libs_other,
                };
                if !sel {
                    continue;
                }
                if f.kind == b'l' {
                    // A library goes after everything that needs it: keep the last.
                    kept.retain(|k| k != &f);
                    kept.push(f);
                } else if !kept.contains(&f) {
                    kept.push(f);
                }
            }
            words.extend(kept.iter().map(|f| quote_frag(&f.render(o.msvc), f)));
        }
        let _ = writeln!(out, "{}", words.join(" "));
    }
    let _ = out.flush();
    0
}

/// Quote a rendered fragment; the pair-style "flag arg" fragments are
/// already quoted. A path with spaces is given by its short name if it has
/// one: `cc $(pkg-config --libs x)` splits at them, quoted or not, and
/// libraries in `C:/Program Files (x86)` are common.
fn quote_frag(s: &str, f: &Frag) -> String {
    if matches!(f.kind, 0 | b'I' | b'L') {
        if let Some(short) = qcore::spaceless_path(&f.data) {
            return quote(&s.replacen(&f.data, &short, 1));
        }
    }
    if f.kind == 0 && s.contains(' ') && s.starts_with('-') && s.split_once(' ').is_some_and(|(a, _)| matches!(a, "-isystem" | "-idirafter" | "-include" | "-framework" | "-Xlinker")) {
        return s.to_string();
    }
    quote(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packages_without_a_pc_file() {
        let h = "Library/include/x.h";
        let lib = |name: &str, files: &[&str]| lib_without_pc(name, files);
        assert_eq!(lib("zimg", &[h, "Library/lib/zimg.lib", "Library/bin/zimg.dll"]).as_deref(), Some("zimg"));
        assert_eq!(lib("iconv", &[h, "Library/lib/charset.lib", "Library/lib/iconv.lib"]).as_deref(), Some("iconv"));
        assert_eq!(lib("lame", &[h, "Library/lib/libmp3lame.lib", "Library/lib/mp3lame.lib"]).as_deref(), Some("mp3lame"));
        assert_eq!(lib("two", &[h, "Library/lib/a.lib", "Library/lib/b.lib"]), None);
        assert_eq!(lib("tool", &["Library/lib/tool.lib"]), None);
        assert_eq!(lib("has", &[h, "Library/lib/has.lib", "Library/lib/pkgconfig/has2.pc"]), None);
    }

    #[test]
    fn versions() {
        use Ordering::*;
        for (a, b, r) in [
            ("1.0", "1.0", Equal),
            ("1.0", "1.1", Less),
            ("1.10", "1.9", Greater),
            ("1.0a", "1.0", Greater),
            ("1.0", "1.0.0", Less),
            ("1.0~rc1", "1.0", Less),
            ("2.0", "10", Less),
            ("1.2.11", "1.2.3", Greater),
            ("1.0.010", "1.0.9", Greater),
            ("a", "1", Less),
        ] {
            assert_eq!(vercmp(a, b), r, "{a} vs {b}");
        }
    }

    #[test]
    fn deps() {
        let d = parse_deps("foo >= 1.2, bar baz<3 qux = 2");
        assert_eq!(d.len(), 4);
        assert_eq!(d[0], Dep { name: "foo".into(), op: Op::Ge, version: "1.2".into() });
        assert_eq!(d[1].name, "bar");
        assert_eq!(d[2], Dep { name: "baz".into(), op: Op::Lt, version: "3".into() });
        assert_eq!(d[3], Dep { name: "qux".into(), op: Op::Eq, version: "2".into() });
    }

    #[test]
    fn words_and_frags() {
        assert_eq!(split_words(r#"-I"C:/Program Files/x" -DA=1 -IC:\x\y"#), vec!["-IC:/Program Files/x", "-DA=1", "-IC:\\x\\y"]);
        let f = fragments("-L C:\\lib -lfoo -pthread");
        assert_eq!(f[0], Frag { kind: b'L', data: "C:/lib".into() });
        assert_eq!(f[1].render(true), "foo.lib");
        let by_path = fragments(r"C:\x\env/Library/lib/z.lib -isystem C:\y -DA=\\b");
        assert_eq!(by_path.iter().map(|f| f.data.as_str()).collect::<Vec<_>>(), ["C:/x/env/Library/lib/z.lib", "-isystem C:/y", "A=\\b"]);
        assert_eq!(f[0].render(true), "/libpath:C:/lib");
        assert_eq!(quote("-IC:/Program Files/x"), "-IC:/Program\\ Files/x");
    }
}
