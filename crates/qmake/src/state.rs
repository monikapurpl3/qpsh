//! Make's database: variables, rules, options.

use crate::{ar, MakeHost};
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
    /// Only for the target itself, not for what it needs; a global one only for the
    /// makefile, not for recipes.
    pub private: bool,
    /// Where a makefile defined it (GNU names it in errors).
    pub at: Option<(Arc<str>, usize)>,
}

impl VarDef {
    pub fn new(value: String, recursive: bool, origin: Origin) -> VarDef {
        VarDef { value, recursive, origin, export: None, append: false, cond: false, private: false, at: None }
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
    /// All targets of an `a b &: c` rule, which one run of the recipe makes.
    pub group: Vec<String>,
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
    /// One of qpsh's own, for when no other rule applies.
    pub extra: bool,
    /// The prerequisites are expanded again for each target (`.SECONDEXPANSION`).
    pub again: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Opts {
    pub jobs: usize,
    pub keep_going: bool,
    /// `-S`: stop at the first error, also where make would go on by itself.
    pub stop: bool,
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
    /// Where to look for makefiles that are included (`-I`).
    pub include_dirs: Vec<String>,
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
    /// `(from, to, recipe)`.
    pub builtin_suffixes: Vec<(String, String, Recipe)>,
    pub extra_suffixes: Vec<(String, String, Recipe)>,
    pub suffix_rules: Vec<(String, String, Option<Recipe>)>,
    pub vpaths: Vec<(String, Vec<String>)>,
    pub vpath_all: Vec<String>,
    pub default_goal: Option<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub host: Arc<dyn MakeHost>,
    pub opts: Opts,
    pub level: u32,
    pub progname: String,
    /// Colours on stdout, which is a terminal.
    pub colors: bool,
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
    /// `.NOTINTERMEDIATE`: files that are kept, patterns among them.
    pub kept: std::collections::HashSet<String>,
    pub all_kept: bool,
    /// Some variable is `private`, or `.EXTRA_PREREQS` is set.
    pub any_private: bool,
    pub any_extra: bool,
    /// How many `$(N)` the calls around this one have, $(0) among them.
    pub call_args: usize,
    pub not_parallel: bool,
    /// Without `-k`: after an error go on with the files that can still be made.
    pub carry_on: bool,
    pub oneshell: bool,
    pub export_all: bool,
    pub delete_on_error: bool,
    pub second_expansion: bool,
    pub(crate) jobserver: Option<Arc<crate::jobserver::JobServer>>,
    /// Prerequisites of all explicit rules (their keys).
    pub(crate) prereqs: HashSet<String>,
    /// With it: the rules found for files that only other rules need.
    pub(crate) found: HashMap<String, crate::build::Implicit>,
    pub posix: bool,
    // Expansion state.
    pub auto: Option<Arc<Auto>>,
    pub scope: Vec<Arc<VarTable>>,
    pub locals: Vec<(String, String)>,
    pub expanding: Vec<String>,
    /// The environment of a `$(shell)` is being made.
    pub for_shell: u32,
    pub depth: u32,
    pub fatal: Option<String>,
    /// Current makefile position for messages.
    pub pos: (Arc<str>, usize),
    pub mtimes: std::sync::Mutex<MtimeCache>,
    pub restarts: u32,
    pub clock_skew: std::sync::atomic::AtomicBool,
    /// Files looked after while remaking the makefiles: they aren't made or
    /// checked again for the goals.
    pub considered: HashSet<String>,
    /// Where each included makefile is asked for; line 0 for `-include`.
    pub include_at: HashMap<String, (Arc<str>, usize)>,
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
        let line = format!("{}: {s}", self.prefix());
        self.host.write_out(format!("{}\n", if self.colors { crate::paint::dim(&line) } else { line }).as_bytes());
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
    /// A target or prerequisite as `$@` and `$^` give it: without leading
    /// `./`, as in GNU make.
    pub fn plain_name(name: &str) -> &str {
        let mut s = name;
        while let Some(r) = s.strip_prefix("./") {
            s = r.trim_start_matches('/');
        }
        if s.is_empty() && !name.is_empty() { "./" } else { s }
    }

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
        if let Some((archive, member)) = ar::split(name) {
            return self.member_time(name, archive, member);
        }
        let k = Make::file_key(name);
        let mut cache = self.mtimes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = cache.files.get(&k) {
            return *v;
        }
        let p = self.resolve_path(name);
        let mut t = cache.stat(&p);
        if t.is_none() && !name.ends_with('/') && p.extension().is_none() {
            let mut q = p.clone().into_os_string();
            q.push(".exe");
            t = cache.stat(std::path::Path::new(&q));
        }
        drop(cache);
        if self.opts.check_symlinks {
            t = with_links(p, t);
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
        let t = self.pretended(name, t);
        self.mtimes.lock().unwrap_or_else(|e| e.into_inner()).files.insert(k, t);
        t
    }

    /// The time that `-o` and `-W` say a file has.
    fn pretended(&self, name: &str, t: Option<i128>) -> Option<i128> {
        let has = |list: &[String]| list.iter().any(|f| Make::key(f) == Make::key(name));
        if has(&self.opts.new_files) {
            Some(i128::MAX - 1)
        } else if has(&self.opts.old_files) {
            t.map(|_| i128::MIN + 1)
        } else {
            t
        }
    }

    /// The date an archive has for one of its members.
    fn member_time(&self, name: &str, archive: &str, member: &str) -> Option<i128> {
        let there = self.mtime(archive).is_some();
        let p = self.resolve_path(archive);
        let mut c = self.mtimes.lock().unwrap_or_else(|e| e.into_inner());
        let date = if there { ar::date_in(c.archives.entry(path_key(&p)).or_insert_with(|| ar::dates(&p)), member) } else { None };
        drop(c);
        self.pretended(name, date.map(|d| d as i128 * 1_000_000_000))
    }

    /// The time of a target, to compare its prerequisites with.
    pub fn target_time(&self, name: &str) -> Option<i128> {
        let t = self.mtime(name);
        if ar::split(name).is_some() { t.map(|t| t.saturating_add(ar::DATE_SLACK)) } else { t }
    }

    pub fn forget_mtime(&self, name: &str) {
        let name = ar::split(name).map_or(name, |(archive, _)| archive);
        let p = self.resolve_path(name);
        let mut c = self.mtimes.lock().unwrap_or_else(|e| e.into_inner());
        c.files.remove(&Make::file_key(name));
        let pk = path_key(&p);
        c.archives.remove(&pk);
        c.stale.insert(format!("{pk}.exe"));
        c.stale.insert(pk);
    }

    /// Look at every file anew: recipes may have made files that no rule
    /// mentions.
    pub fn forget_all_mtimes(&self) {
        *self.mtimes.lock().unwrap_or_else(|e| e.into_inner()) = Default::default();
    }

    pub fn exists(&self, name: &str) -> bool {
        self.mtime(name).is_some()
    }

    /// Whether the existing file `name` is really called something else but
    /// for case: `x.c` finding `x.C`.
    pub fn other_case(&self, name: &str) -> bool {
        let p = self.resolve_path(name);
        self.mtimes.lock().unwrap_or_else(|e| e.into_inner()).other_case(&p)
    }

    /// The folders of the variable VPATH: as it is once the makefiles are
    /// read, like GNU make, which doesn't look at it again.
    pub fn set_vpath(&mut self) {
        let dirs = if self.vars.contains_key("VPATH") { self.expand("$(VPATH)") } else { String::new() };
        self.vpath_all = split_path_list(&dirs);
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
        for d in &self.vpath_all {
            let cand = format!("{}/{}", d.trim_end_matches(['/', '\\']), name);
            if self.exists(&cand) {
                return Some(cand);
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

/// `-L`: a file is as new as the newest of the links to it, and a link to nothing has its
/// own time.
fn with_links(mut p: std::path::PathBuf, mut t: Option<i128>) -> Option<i128> {
    for _ in 0..40 {
        let Ok(m) = std::fs::symlink_metadata(&p) else { break };
        if !m.is_symlink() {
            break;
        }
        t = t.max(mtime_of(&m));
        let Ok(to) = std::fs::read_link(&p) else { break };
        p = p.parent().map_or(to.clone(), |d| d.join(&to));
    }
    t
}

/// File times, filled a directory at a time: one FindFirstFileExW pass
/// replaces thousands of handle-opening stat calls.
#[derive(Default)]
pub struct MtimeCache {
    pub files: HashMap<String, Option<i128>>,
    /// Lowercased directory -> lowercased entry name -> mtime (REPARSE:
    /// stat individually).
    dirs: HashMap<String, HashMap<String, i128>>,
    /// The entries of `dirs` that aren't lowercase, by their lowercased path.
    names: HashMap<String, String>,
    /// Lookups per directory not yet enumerated.
    misses: HashMap<String, u32>,
    /// Files changed since their directory was read.
    stale: HashSet<String>,
    /// The dates of an archive's members.
    archives: HashMap<String, HashMap<String, i64>>,
}

const REPARSE: i128 = i128::MIN;

fn path_key(p: &std::path::Path) -> String {
    p.to_string_lossy().replace('\\', "/").to_lowercase()
}

impl MtimeCache {
    pub fn stat(&mut self, p: &std::path::Path) -> Option<i128> {
        let key = path_key(p);
        if self.stale.contains(&key) {
            return file_mtime(p);
        }
        let Some(slash) = key.rfind('/') else { return file_mtime(p) };
        let (dk, base) = (&key[..slash], &key[slash + 1..]);
        if base.is_empty() || dk.is_empty() || dk.ends_with(':') && slash + 1 == key.len() {
            return file_mtime(p);
        }
        if !self.dirs.contains_key(dk) {
            // Small lookups don't pay for reading a big directory.
            let n = self.misses.entry(dk.to_string()).or_insert(0);
            *n += 1;
            if *n < 3 {
                return file_mtime(p);
            }
            let dir = p.parent().map(|d| d.to_path_buf()).unwrap_or_default();
            let entries = read_dir_times(&dir, |name, lower| {
                self.names.insert(format!("{dk}/{lower}"), name.to_string());
            });
            self.dirs.insert(dk.to_string(), entries);
        }
        match self.dirs.get(dk).and_then(|m| m.get(base)) {
            Some(&REPARSE) => file_mtime(p),
            Some(&t) => Some(t),
            None => None,
        }
    }

    fn other_case(&self, p: &std::path::Path) -> bool {
        let Some(asked) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else { return false };
        let key = path_key(p);
        let lower = asked.to_lowercase();
        if asked == lower && asked.bytes().all(|b| !b.is_ascii_alphabetic()) {
            return false;
        }
        if let Some(d) = key.rfind('/').and_then(|i| self.dirs.get(&key[..i])) {
            if !self.stale.contains(&key) && d.contains_key(&lower) {
                return *self.names.get(&key).unwrap_or(&lower) != asked;
            }
        }
        real_name(p).is_some_and(|n| n != asked && n.to_lowercase() == lower)
    }
}

/// The name of an existing file as its directory has it.
fn real_name(p: &std::path::Path) -> Option<String> {
    let w = wide(p);
    let mut d: FindData = unsafe { std::mem::zeroed() };
    // SAFETY: NUL-terminated name, valid out structure; the handle is closed.
    let h = unsafe { FindFirstFileExW(w.as_ptr(), 1, &mut d, 0, std::ptr::null_mut(), 0) };
    if h == -1 {
        return None;
    }
    unsafe { FindClose(h) };
    let len = d.name.iter().position(|&c| c == 0).unwrap_or(d.name.len());
    Some(String::from_utf16_lossy(&d.name[..len]))
}

#[repr(C)]
struct FindData {
    attrs: u32,
    created: [u32; 2],
    accessed: [u32; 2],
    written: [u32; 2],
    size_high: u32,
    size_low: u32,
    reserved0: u32,
    reserved1: u32,
    name: [u16; 260],
    alt_name: [u16; 14],
}

#[repr(C)]
struct AttrData {
    attrs: u32,
    created: [u32; 2],
    accessed: [u32; 2],
    written: [u32; 2],
    size_high: u32,
    size_low: u32,
}

unsafe extern "system" {
    fn FindFirstFileExW(name: *const u16, level: i32, data: *mut FindData, op: i32, filter: *mut core::ffi::c_void, flags: u32) -> isize;
    fn FindNextFileW(h: isize, data: *mut FindData) -> i32;
    fn FindClose(h: isize) -> i32;
    fn GetFileAttributesExW(name: *const u16, level: i32, data: *mut AttrData) -> i32;
}

const ATTR_REPARSE: u32 = 0x400;

fn filetime_ns(ft: [u32; 2]) -> i128 {
    let t = ((ft[1] as i128) << 32) | ft[0] as i128;
    (t - 116_444_736_000_000_000) * 100
}

fn wide(p: &std::path::Path) -> Vec<u16> {
    qcore::wide_path(p)
}

/// The entries of a directory by their lowercased names; `odd` gets those
/// whose name isn't lowercase, with the lowercased one.
fn read_dir_times(dir: &std::path::Path, mut odd: impl FnMut(&str, &str)) -> HashMap<String, i128> {
    let mut out = HashMap::new();
    let pat = wide(&dir.join("*"));
    let mut d: FindData = unsafe { std::mem::zeroed() };
    // FindExInfoBasic, FindExSearchNameMatch, FIND_FIRST_EX_LARGE_FETCH
    let h = unsafe { FindFirstFileExW(pat.as_ptr(), 1, &mut d, 0, std::ptr::null_mut(), 2) };
    if h == -1 {
        return out;
    }
    loop {
        let len = d.name.iter().position(|&c| c == 0).unwrap_or(d.name.len());
        let name = String::from_utf16_lossy(&d.name[..len]);
        if name != "." && name != ".." {
            let t = if d.attrs & ATTR_REPARSE != 0 { REPARSE } else { filetime_ns(d.written) };
            let lower = name.to_lowercase();
            if lower != name {
                odd(&name, &lower);
            }
            out.insert(lower, t);
        }
        if unsafe { FindNextFileW(h, &mut d) } == 0 {
            break;
        }
    }
    unsafe { FindClose(h) };
    out
}

pub fn file_mtime(p: &std::path::Path) -> Option<i128> {
    let w = wide(p);
    let mut a: AttrData = unsafe { std::mem::zeroed() };
    if unsafe { GetFileAttributesExW(w.as_ptr(), 0, &mut a) } != 0 && a.attrs & ATTR_REPARSE == 0 {
        return Some(filetime_ns(a.written));
    }
    mtime_of(&std::fs::metadata(p).ok()?)
}

fn mtime_of(m: &std::fs::Metadata) -> Option<i128> {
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
