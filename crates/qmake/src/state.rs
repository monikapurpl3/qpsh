//! Make's database: variables, rules, options.

use crate::MakeHost;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
    Default,
    Environment,
    File,
    EnvOverride,
    CommandLine,
    Override,
    Automatic,
}

impl Origin {
    pub fn name(self) -> &'static str {
        match self {
            Origin::Default => "default",
            Origin::Environment => "environment",
            Origin::File => "file",
            Origin::EnvOverride => "environment override",
            Origin::CommandLine => "command line",
            Origin::Override => "override",
            Origin::Automatic => "automatic",
        }
    }
}

#[derive(Clone, Debug)]
pub struct VarDef {
    pub value: String,
    pub recursive: bool,
    pub origin: Origin,
    /// Some(true) = export, Some(false) = unexport, None = default rule.
    pub export: Option<bool>,
    /// Target-specific `+=`: append to the inherited value.
    pub append: bool,
    /// Target-specific `?=`: only if not set further up.
    pub cond: bool,
}

impl VarDef {
    pub fn new(value: String, recursive: bool, origin: Origin) -> VarDef {
        VarDef { value, recursive, origin, export: None, append: false, cond: false }
    }
}

pub type VarTable = HashMap<String, VarDef>;

#[derive(Clone, Debug)]
pub struct Recipe {
    pub lines: Vec<String>,
    pub file: Arc<str>,
    pub line: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Rule {
    pub deps: Vec<String>,
    pub order_only: Vec<String>,
    pub recipe: Option<Recipe>,
    /// Stem from a static pattern rule.
    pub stem: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Target {
    pub rules: Vec<Rule>,
    pub double_colon: bool,
}

#[derive(Clone, Debug)]
pub struct PatternRule {
    pub targets: Vec<String>,
    pub deps: Vec<String>,
    pub order_only: Vec<String>,
    pub recipe: Option<Recipe>,
    pub terminal: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Opts {
    pub jobs: usize,
    pub keep_going: bool,
    pub dry_run: bool,
    pub silent: bool,
    pub ignore_errors: bool,
    pub always_make: bool,
    pub question: bool,
    pub touch: bool,
    pub env_override: bool,
    pub no_builtin_rules: bool,
    pub no_builtin_vars: bool,
    pub print_dir: Option<bool>,
    pub output_sync: bool,
    pub trace: bool,
    pub debug: bool,
    pub old_files: Vec<String>,
    pub new_files: Vec<String>,
    pub print_db: bool,
    pub check_symlinks: bool,
    pub warn_undefined: bool,
}

/// Automatic variables of the recipe being expanded.
#[derive(Clone, Debug, Default)]
pub struct Auto {
    pub target: String,
    pub deps: Vec<String>,
    pub newer: Vec<String>,
    pub order_only: Vec<String>,
    pub stem: String,
}

pub struct Make {
    pub vars: VarTable,
    pub target_vars: HashMap<String, Arc<VarTable>>,
    pub pattern_vars: Vec<(String, Arc<VarTable>)>,
    pub targets: HashMap<String, Target>,
    /// Target names in definition order.
    pub target_order: Vec<String>,
    pub pattern_rules: Vec<PatternRule>,
    pub builtin_rules: Vec<PatternRule>,
    pub suffix_rules: Vec<(String, String, Option<Recipe>)>,
    pub vpaths: Vec<(String, Vec<String>)>,
    pub default_goal: Option<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub host: Arc<dyn MakeHost>,
    pub opts: Opts,
    pub level: u32,
    pub progname: String,
    pub makefiles: Vec<String>,
    pub missing_includes: Vec<(String, Arc<str>, usize)>,
    pub phony: HashSet<String>,
    pub precious: HashSet<String>,
    pub intermediate: HashSet<String>,
    pub secondary: HashSet<String>,
    pub silent_targets: HashSet<String>,
    pub ignore_targets: HashSet<String>,
    pub all_silent: bool,
    pub all_ignore: bool,
    pub all_secondary: bool,
    pub not_parallel: bool,
    pub oneshell: bool,
    pub export_all: bool,
    pub delete_on_error: bool,
    pub second_expansion: bool,
    pub posix: bool,
    // Expansion state.
    pub auto: Option<Arc<Auto>>,
    pub scope: Vec<Arc<VarTable>>,
    pub locals: Vec<(String, String)>,
    pub expanding: Vec<String>,
    pub depth: u32,
    pub fatal: Option<String>,
    /// Current makefile position for messages.
    pub pos: (Arc<str>, usize),
    pub mtimes: std::sync::Mutex<HashMap<String, Option<i128>>>,
    pub restarts: u32,
    pub clock_skew: std::sync::atomic::AtomicBool,
}

/// Error that stops make: message already formatted (without "make: ").
#[derive(Debug, Clone)]
pub struct MakeError(pub String);

pub type MResult<T> = Result<T, MakeError>;

impl Make {
    pub fn prefix(&self) -> String {
        if self.level > 0 { format!("{}[{}]", self.progname, self.level) } else { self.progname.clone() }
    }

    pub fn msg(&self, s: &str) {
        let line = format!("{}: {s}\n", self.prefix());
        self.host.write_out(line.as_bytes());
    }

    pub fn err(&self, s: &str) {
        // Messages with a file location ("Makefile:3: ...") carry no prefix.
        let line = if has_location(s) { format!("{s}\n") } else { format!("{}: {s}\n", self.prefix()) };
        self.host.write_err(line.as_bytes());
    }

    pub fn here(&self) -> String {
        format!("{}:{}", self.pos.0, self.pos.1)
    }

    /// Normalised key for the node / mtime tables.
    pub fn key(name: &str) -> String {
        let mut s = name.replace('\\', "/");
        while let Some(r) = s.strip_prefix("./") {
            s = r.to_string();
        }
        s
    }

    pub fn file_key(path: &str) -> String {
        Make::key(path).to_ascii_lowercase()
    }

    pub fn resolve_path(&self, p: &str) -> PathBuf {
        qcore::resolve(&self.cwd, p)
    }

    /// Modification time in ns since the epoch, or None if missing. On
    /// Windows a target `foo` is also satisfied by `foo.exe`.
    pub fn mtime(&self, name: &str) -> Option<i128> {
        let k = Make::file_key(name);
        if let Some(v) = self.mtimes.lock().unwrap().get(&k) {
            return *v;
        }
        let p = self.resolve_path(name);
        let mut t = file_mtime(&p);
        if t.is_none() && !name.ends_with('/') && p.extension().is_none() {
            let mut q = p.clone().into_os_string();
            q.push(".exe");
            t = file_mtime(std::path::Path::new(&q));
        }
        if let Some(tm) = t {
            let now = file_now();
            if tm > now + 1_000_000_000 {
                let secs = (tm - now) as f64 / 1e9;
                let s = if secs >= 99.0 && secs <= u64::MAX as f64 { format!("{}", secs as u64) } else { fmt_g2(secs) };
                self.clock_skew.store(true, std::sync::atomic::Ordering::Relaxed);
                self.err(&format!("Warning: File '{name}' has modification time {s} s in the future"));
            }
        }
        if self.opts.old_files.iter().any(|f| Make::key(f) == Make::key(name)) {
            t = t.map(|_| i128::MIN + 1);
        }
        if self.opts.new_files.iter().any(|f| Make::key(f) == Make::key(name)) {
            t = Some(i128::MAX - 1);
        }
        self.mtimes.lock().unwrap().insert(k, t);
        t
    }

    pub fn forget_mtime(&self, name: &str) {
        self.mtimes.lock().unwrap().remove(&Make::file_key(name));
    }

    pub fn exists(&self, name: &str) -> bool {
        self.mtime(name).is_some()
    }

    /// Search VPATH / vpath for a prerequisite that does not exist as named.
    pub fn vpath_find(&self, name: &str) -> Option<String> {
        if qcore::is_absolute(name) {
            return None;
        }
        for (pat, dirs) in &self.vpaths {
            if pattern_match(pat, name).is_some() {
                for d in dirs {
                    let cand = format!("{}/{}", d.trim_end_matches(['/', '\\']), name);
                    if self.exists(&cand) {
                        return Some(cand);
                    }
                }
            }
        }
        if let Some(v) = self.vars.get("VPATH").map(|v| v.value.clone()) {
            let v = if self.vars.get("VPATH").is_some_and(|d| d.recursive) { v } else { v };
            for d in split_path_list(&v) {
                let cand = format!("{}/{}", d.trim_end_matches(['/', '\\']), name);
                if self.exists(&cand) {
                    return Some(cand);
                }
            }
        }
        None
    }
}

/// `file:line: ...` (also `C:/dir/file:12: ...`).
pub fn has_location(s: &str) -> bool {
    if s.starts_with("***") {
        return false;
    }
    let Some(end) = s.find(": ") else { return false };
    let head = &s[..end];
    match head.rfind(':') {
        Some(c) => c > 0 && head[c + 1..].bytes().all(|b| b.is_ascii_digit()) && c + 1 < head.len(),
        None => false,
    }
}

pub fn file_now() -> i128 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(_) => 0,
    }
}

/// printf("%.2g") for the small positive numbers make prints.
fn fmt_g2(x: f64) -> String {
    let s = if x >= 10.0 { format!("{x:.0}") } else if x >= 1.0 { format!("{x:.1}") } else { format!("{x:.2}") };
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
}

pub fn file_mtime(p: &std::path::Path) -> Option<i128> {
    let m = std::fs::metadata(p).ok()?;
    let t = m.modified().ok()?;
    Some(match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    })
}

/// VPATH-style list: separated by `;`, whitespace, or `:` (not after a drive letter).
pub fn split_path_list(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let b: Vec<char> = s.chars().collect();
    for i in 0..b.len() {
        let c = b[i];
        let drive = c == ':' && cur.len() == 1 && cur.chars().all(|x| x.is_ascii_alphabetic()) && b.get(i + 1).is_some_and(|&n| n == '/' || n == '\\');
        if (c == ';' || c.is_whitespace() || c == ':') && !drive {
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

/// Match `pat` (one `%`, or none = exact) against `s`; returns the stem.
pub fn pattern_match<'a>(pat: &str, s: &'a str) -> Option<&'a str> {
    match find_percent(pat) {
        None => (pat == s).then_some(""),
        Some(i) => {
            let (pre, suf) = (&pat[..i], &pat[i + 1..]);
            if s.len() >= pre.len() + suf.len() && s.starts_with(pre) && s.ends_with(suf) {
                Some(&s[pre.len()..s.len() - suf.len()])
            } else {
                None
            }
        }
    }
}

/// Index of the first unescaped `%`.
pub fn find_percent(p: &str) -> Option<usize> {
    let b = p.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() && b[i + 1] == b'%' {
            i += 2;
            continue;
        }
        if b[i] == b'%' {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Replace the `%` in `pat` with `stem`.
pub fn subst_percent(pat: &str, stem: &str) -> String {
    match find_percent(pat) {
        Some(i) => format!("{}{}{}", &pat[..i], stem, &pat[i + 1..]),
        None => pat.to_string(),
    }
}

pub fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split_ascii_whitespace()
}
