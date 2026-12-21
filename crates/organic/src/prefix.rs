//! Finding the library prefixes a project uses: vcpkg (manifest or
//! classic), conda / pixi environments, and explicit ORGANIC_PREFIX dirs.
//!
//! A prefix is a directory with the usual `include/`, `lib/`, `bin/`,
//! `lib/pkgconfig/` layout (for conda on Windows that is `<env>/Library`).


/// is_dir/is_file without opening the path: detection runs on every `cd`.
trait FastStat {
    fn fast_dir(&self) -> bool;
    fn fast_file(&self) -> bool;
}

impl FastStat for Path {
    fn fast_dir(&self) -> bool {
        qcore::is_dir(self)
    }
    fn fast_file(&self) -> bool {
        qcore::is_file(self)
    }
}
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// vcpkg manifest mode (`vcpkg.json` + `vcpkg_installed/<triplet>`).
    VcpkgManifest,
    /// vcpkg classic mode (`$VCPKG_ROOT/installed/<triplet>`).
    VcpkgClassic,
    /// An activated conda environment (`$CONDA_PREFIX`).
    Conda,
    /// A pixi project environment (`.pixi/envs/<name>`).
    Pixi,
    /// Listed in `ORGANIC_PREFIX`.
    Explicit,
    /// An organic project (`organic.toml` + `.organic/env`).
    Organic,
    /// organic's global environment (`organic add -g`).
    Global,
}

impl Kind {
    pub fn name(&self) -> &'static str {
        match self {
            Kind::VcpkgManifest => "vcpkg",
            Kind::VcpkgClassic => "vcpkg (classic)",
            Kind::Conda => "conda",
            Kind::Pixi => "pixi",
            Kind::Explicit => "ORGANIC_PREFIX",
            Kind::Organic => "organic",
            Kind::Global => "organic (global)",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefix {
    pub kind: Kind,
    /// The install root: has include/, lib/, bin/.
    pub root: PathBuf,
    /// vcpkg triplet or conda/pixi environment name.
    pub detail: String,
    /// Where it was found (project dir, env var).
    pub source: String,
}

impl Prefix {
    fn existing(&self, rel: &[&str]) -> Vec<PathBuf> {
        rel.iter().map(|r| self.root.join(r)).filter(|p| p.fast_dir()).collect()
    }
    /// Directories for PATH. A conda environment (root `<env>/Library`)
    /// gets what `conda activate` adds, in its order: programs that are not
    /// C libraries (perl, Python tools) live in `<env>/bin` and
    /// `<env>/Scripts`, and the runtime DLLs in `<env>`.
    pub fn bin_dirs(&self) -> Vec<PathBuf> {
        let conda_like = matches!(self.kind, Kind::Conda | Kind::Pixi | Kind::Organic | Kind::Global);
        match self.root.parent() {
            Some(env) if conda_like && self.root.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Library")) => {
                let lib = &self.root;
                [env.to_path_buf(), lib.join("mingw-w64/bin"), lib.join("usr/bin"), lib.join("bin"), env.join("Scripts"), env.join("bin")].into_iter().filter(|p| p.fast_dir()).collect()
            }
            _ => self.existing(&["bin"]),
        }
    }
    pub fn include_dirs(&self) -> Vec<PathBuf> {
        self.existing(&["include"])
    }
    pub fn lib_dirs(&self) -> Vec<PathBuf> {
        self.existing(&["lib"])
    }
    pub fn pkgconfig_dirs(&self) -> Vec<PathBuf> {
        self.existing(&["lib/pkgconfig", "share/pkgconfig"])
    }
    pub fn label(&self) -> String {
        if self.detail.is_empty() { self.kind.name().to_string() } else { format!("{} {}", self.kind.name(), self.detail) }
    }
}

fn getenv<'a>(env: &'a [(String, String)], k: &str) -> Option<&'a str> {
    env.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str()).filter(|v| !v.is_empty())
}

/// Triplets in order of preference for this machine.
pub(crate) fn preferred_triplets(env: &[(String, String)]) -> Vec<String> {
    let mut v = Vec::new();
    for k in ["VCPKG_TARGET_TRIPLET", "VCPKG_DEFAULT_TRIPLET"] {
        if let Some(t) = getenv(env, k) {
            v.push(t.to_string());
        }
    }
    let arm = getenv(env, "PROCESSOR_ARCHITECTURE").is_some_and(|a| a.eq_ignore_ascii_case("ARM64"));
    let base: &[&str] = if arm {
        &["arm64-windows", "arm64-windows-static-md", "arm64-windows-static", "x64-windows", "x64-windows-static-md", "x64-windows-static"]
    } else {
        &["x64-windows", "x64-windows-static-md", "x64-windows-static", "x64-windows-release", "x86-windows", "x86-windows-static"]
    };
    v.extend(base.iter().map(|s| s.to_string()));
    v
}

/// `<installed>/<triplet>`, choosing the triplet that is there.
fn pick_triplet(installed: &Path, env: &[(String, String)]) -> Option<(PathBuf, String)> {
    for t in preferred_triplets(env) {
        let p = installed.join(&t);
        if p.join("include").fast_dir() || p.join("lib").fast_dir() {
            return Some((p, t));
        }
    }
    // Any other triplet directory (vcpkg/ holds metadata).
    let mut others: Vec<String> = std::fs::read_dir(installed)
        .ok()?
        .flatten()
        .filter(|e| e.path().fast_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "vcpkg" && !n.starts_with('.'))
        .collect();
    others.sort();
    others.into_iter().find_map(|t| {
        let p = installed.join(&t);
        (p.join("include").fast_dir() || p.join("lib").fast_dir()).then_some((p, t))
    })
}

fn mtime(p: &Path) -> std::time::SystemTime {
    std::fs::metadata(p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH)
}

/// `vcpkg_installed` directories of a manifest project: next to vcpkg.json,
/// or in a build directory (`build/`, `out/build/<preset>/`, ...).
fn manifest_installed_dirs(project: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    let direct = project.join("vcpkg_installed");
    if direct.fast_dir() {
        v.push(direct);
    }
    let skip = |n: &str| n.starts_with('.') || matches!(n, "node_modules" | "target" | "vcpkg_installed" | "src" | "include");
    if let Ok(rd) = std::fs::read_dir(project) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if skip(&n) || !e.path().fast_dir() {
                continue;
            }
            let sub = e.path();
            let c = sub.join("vcpkg_installed");
            if c.fast_dir() {
                v.push(c);
            }
            // out/build/<preset>/vcpkg_installed (Visual Studio CMake presets)
            if let Ok(rd2) = std::fs::read_dir(sub.join("build")) {
                for e2 in rd2.flatten() {
                    let c = e2.path().join("vcpkg_installed");
                    if c.fast_dir() {
                        v.push(c);
                    }
                }
            }
        }
    }
    // Most recently used first.
    v.sort_by_key(|p| std::cmp::Reverse(mtime(p)));
    v
}

/// The nearest project directory at or above `cwd` that has a marker.
fn walk_up(cwd: &Path) -> impl Iterator<Item = PathBuf> {
    let mut cur = Some(cwd.to_path_buf());
    std::iter::from_fn(move || {
        let c = cur.take()?;
        cur = c.parent().map(|p| p.to_path_buf());
        Some(c)
    })
}

/// All prefixes that apply in `cwd`, most specific first.
pub fn detect(cwd: &Path, env: &[(String, String)]) -> Vec<Prefix> {
    detect_with(cwd, env, false)
}

fn detect_with(cwd: &Path, env: &[(String, String)], cached: bool) -> Vec<Prefix> {
    crate::conda::set_home_from_env(env);
    let mut out: Vec<Prefix> = Vec::new();
    let mut push = |p: Prefix| {
        if !out.iter().any(|q| same_path(&q.root, &p.root)) {
            out.push(p);
        }
    };
    if let Some(list) = getenv(env, "ORGANIC_PREFIX") {
        for d in split_list(list) {
            let p = qcore::resolve(cwd, &d);
            if p.fast_dir() {
                push(Prefix { kind: Kind::Explicit, root: p, detail: String::new(), source: "ORGANIC_PREFIX".into() });
            }
        }
    }
    // The nearest project wins; stop at the first directory with a marker.
    for dir in walk_up(cwd) {
        let m = if cached { marks_cached(&dir) } else { marks(&dir) };
        if m == 0 {
            continue;
        }
        let mut found = false;
        let pixi_envs = dir.join(".pixi").join("envs");
        if m & MARK_PIXI != 0 && pixi_envs.fast_dir() {
            let name = getenv(env, "PIXI_ENVIRONMENT_NAME").unwrap_or("default").to_string();
            let lib = pixi_envs.join(&name).join("Library");
            if lib.fast_dir() {
                push(Prefix { kind: Kind::Pixi, root: lib, detail: name, source: qcore::display_path(&dir) });
                found = true;
            }
        }
        if m & MARK_VCPKG != 0 {
            found = true;
            let mut dirs = Vec::new();
            if let Some(d) = getenv(env, "VCPKG_INSTALLED_DIR") {
                dirs.push(qcore::resolve(&dir, d));
            }
            dirs.extend(manifest_installed_dirs(&dir));
            if let Some((root, t)) = dirs.iter().find_map(|d| pick_triplet(d, env)) {
                push(Prefix { kind: Kind::VcpkgManifest, root, detail: t, source: qcore::display_path(&dir) });
            }
        }
        if m & MARK_ORGANIC != 0 {
            found = true;
            let lib = dir.join(".organic").join("env").join("Library");
            if lib.fast_dir() {
                push(Prefix { kind: Kind::Organic, root: lib, detail: String::new(), source: qcore::display_path(&dir) });
            }
            // Its [vcpkg] libraries.
            if let Some((root, t)) = pick_triplet(&dir.join(".organic").join("vcpkg").join("vcpkg_installed"), env) {
                push(Prefix { kind: Kind::VcpkgManifest, root, detail: t, source: qcore::display_path(&dir) });
            }
        }
        if found {
            break;
        }
    }
    let globals = if cached { globals_cached(env) } else { globals(env) };
    for p in globals {
        push(p);
    }
    out
}

/// The prefixes that don't depend on the directory: the active conda
/// environment, VCPKG_ROOT, organic's global environment.
fn globals(env: &[(String, String)]) -> Vec<Prefix> {
    let mut out = Vec::new();
    let mut push = |p: Prefix| out.push(p);
    if let Some(c) = getenv(env, "CONDA_PREFIX") {
        let lib = Path::new(c).join("Library");
        if lib.fast_dir() {
            let name = getenv(env, "CONDA_DEFAULT_ENV").unwrap_or("").to_string();
            push(Prefix { kind: Kind::Conda, root: lib, detail: name, source: "CONDA_PREFIX".into() });
        }
    }
    if let Some(r) = getenv(env, "VCPKG_ROOT") {
        if let Some((root, t)) = pick_triplet(&Path::new(r).join("installed"), env) {
            push(Prefix { kind: Kind::VcpkgClassic, root, detail: t, source: "VCPKG_ROOT".into() });
        }
    }
    let global = crate::conda::cache_root().join("global").join("env").join("Library");
    if global.fast_dir() {
        push(Prefix { kind: Kind::Global, root: global, detail: String::new(), source: "organic add -g".into() });
    }
    if let Some((root, t)) = pick_triplet(&crate::conda::cache_root().join("global").join("vcpkg").join("vcpkg_installed"), env) {
        push(Prefix { kind: Kind::VcpkgManifest, root, detail: t, source: "organic add -g".into() });
    }
    out
}

// ------------------------------------------------- caches for every `cd`
//
// The shell looks for prefixes on every `cd`, and each path lookup costs
// tens of microseconds (file system filters): without caches a `cd` was
// slower than MSYS2's.

const MARK_PIXI: u8 = 1;
const MARK_VCPKG: u8 = 2;
const MARK_ORGANIC: u8 = 4;

/// The variables detection reads: the cache key.
pub const DETECT_VARS: &[&str] = &[
    "ORGANIC_PREFIX",
    "ORGANIC_HOME",
    "ORGANIC_AUTO",
    "PIXI_ENVIRONMENT_NAME",
    "VCPKG_INSTALLED_DIR",
    "VCPKG_ROOT",
    "VCPKG_TARGET_TRIPLET",
    "VCPKG_DEFAULT_TRIPLET",
    "CONDA_PREFIX",
    "CONDA_DEFAULT_ENV",
    "PROCESSOR_ARCHITECTURE",
    "LOCALAPPDATA",
];

/// How long cached global prefixes and results are trusted; organic's
/// own commands clear the caches at once ([`invalidate`]).
const TTL: std::time::Duration = std::time::Duration::from_secs(1);

static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Forget cached detection (after installing, adding or removing).
pub fn invalidate() {
    GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

fn generation() -> u64 {
    GENERATION.load(std::sync::atomic::Ordering::SeqCst)
}

/// Which project markers a directory has.
fn marks(dir: &Path) -> u8 {
    let mut m = 0;
    if dir.join(".pixi").fast_dir() {
        m |= MARK_PIXI;
    }
    if dir.join("vcpkg.json").fast_file() {
        m |= MARK_VCPKG;
    }
    if dir.join("organic.toml").fast_file() {
        m |= MARK_ORGANIC;
    }
    m
}

/// `marks`, remembered with the directory's last-write time, which
/// changes when an entry in it is created, deleted or renamed: one lookup
/// instead of three, and exact. The clock that stamps it ticks every few
/// milliseconds, so two changes within one tick can leave the same time:
/// a directory changed within that margin of being looked at is looked at
/// again (git's "racy" entries).
fn marks_cached(dir: &Path) -> u8 {
    // FILETIME units (100 ns): 20 ms, above the 15.6 ms default tick.
    const RACY: u64 = 200_000;
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, (u64, u8)>>> = std::sync::OnceLock::new();
    let Some((_, stamp)) = qcore::file_attrs(dir) else { return 0 };
    let cache = CACHE.get_or_init(Default::default);
    if let Some(&(t, m)) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(dir) {
        if t == stamp {
            return m;
        }
    }
    let m = marks(dir);
    if now_filetime().saturating_sub(stamp) > RACY {
        let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
        if c.len() > 4096 {
            c.clear();
        }
        c.insert(dir.to_path_buf(), (stamp, m));
    }
    m
}

fn now_filetime() -> u64 {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    d.as_nanos() as u64 / 100 + 116_444_736_000_000_000
}

fn env_key(env: &[(String, String)]) -> String {
    let mut k = String::new();
    for v in DETECT_VARS {
        k.push_str(getenv(env, v).unwrap_or(""));
        k.push('\u{1}');
    }
    k
}

struct Timed<T> {
    key: String,
    at: std::time::Instant,
    generation: u64,
    value: T,
}

impl<T> Timed<T> {
    fn alive(&self) -> bool {
        self.generation == generation() && self.at.elapsed() < TTL
    }
    fn fresh(&self, key: &str) -> bool {
        self.key == key && self.alive()
    }
}

fn globals_cached(env: &[(String, String)]) -> Vec<Prefix> {
    static CACHE: std::sync::Mutex<Option<Timed<Vec<Prefix>>>> = std::sync::Mutex::new(None);
    let key = env_key(env);
    if let Some(t) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if t.fresh(&key) {
            return t.value.clone();
        }
    }
    let generation = generation();
    let v = globals(env);
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Timed { key, at: std::time::Instant::now(), generation, value: v.clone() });
    v
}

/// What the shell activates in `cwd`: the prefixes and the directories
/// each variable gets ([`entries`]). Cached per directory for a second;
/// project markers are always checked.
pub type Activation = std::sync::Arc<(Vec<Prefix>, Vec<(&'static str, Vec<String>)>)>;

pub fn activation(cwd: &Path, env: &[(String, String)]) -> Activation {
    static CACHE: std::sync::Mutex<Vec<Timed<(Vec<u8>, Activation)>>> = std::sync::Mutex::new(Vec::new());
    let key = format!("{}\u{2}{}", cwd.display(), env_key(env));
    // The project markers up the tree, as they are now.
    let ups: Vec<u8> = walk_up(cwd).map(|d| marks_cached(&d)).collect();
    {
        let c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = c.iter().find(|t| t.fresh(&key) && t.value.0 == ups) {
            return t.value.1.clone();
        }
    }
    let generation = generation();
    let prefixes = detect_with(cwd, env, true);
    let wanted = entries(&prefixes);
    let a: Activation = std::sync::Arc::new((prefixes, wanted));
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    c.retain(|t| t.alive() && t.key != key);
    if c.len() > 64 {
        c.remove(0);
    }
    c.push(Timed { key, at: std::time::Instant::now(), generation, value: (ups, a.clone()) });
    a
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    let n = |p: &Path| qcore::display_path(p).trim_end_matches('/').to_lowercase();
    n(a) == n(b)
}

/// Split a `;`-separated list (or `:`-separated, keeping drive letters).
pub fn split_list(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    for piece in s.split(';') {
        if piece.contains(':') && !piece.contains(";") {
            let b = piece.as_bytes();
            let (mut start, mut i) = (0, 0);
            while i < b.len() {
                if b[i] == b':' {
                    let drive = i == start + 1 && b[start].is_ascii_alphabetic() && (i + 1 == b.len() || b[i + 1] == b'/' || b[i + 1] == b'\\');
                    if !drive {
                        if i > start {
                            out.push(piece[start..i].to_string());
                        }
                        start = i + 1;
                    }
                }
                i += 1;
            }
            if start < b.len() {
                out.push(piece[start..].to_string());
            }
        } else if !piece.is_empty() {
            out.push(piece.to_string());
        }
    }
    out
}

/// How a variable is extended: separator and path style.
pub struct VarSpec {
    pub name: &'static str,
    pub backslashes: bool,
}

pub const VARS: &[VarSpec] = &[
    VarSpec { name: "PATH", backslashes: true },
    VarSpec { name: "INCLUDE", backslashes: true },
    VarSpec { name: "LIB", backslashes: true },
    VarSpec { name: "PKG_CONFIG_PATH", backslashes: false },
    VarSpec { name: "CMAKE_PREFIX_PATH", backslashes: false },
];

/// Entries each variable gets from these prefixes (to prepend, in order).
pub fn entries(prefixes: &[Prefix]) -> Vec<(&'static str, Vec<String>)> {
    let fmt = |p: &Path, back: bool| {
        let s = qcore::display_path(p);
        if back { s.replace('/', "\\") } else { s }
    };
    VARS.iter()
        .map(|v| {
            let mut list = Vec::new();
            for p in prefixes {
                let dirs = match v.name {
                    "PATH" => p.bin_dirs(),
                    "INCLUDE" => p.include_dirs(),
                    "LIB" => p.lib_dirs(),
                    "PKG_CONFIG_PATH" => p.pkgconfig_dirs(),
                    _ => vec![p.root.clone()],
                };
                list.extend(dirs.iter().map(|d| fmt(d, v.backslashes)));
            }
            (v.name, list)
        })
        .collect()
}

fn norm_entry(s: &str) -> String {
    s.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

/// Prepend `add` to a `;` list, skipping entries already present.
/// Returns the new value and the entries actually added.
pub fn prepend(current: Option<&str>, add: &[String]) -> (String, Vec<String>) {
    let cur: Vec<String> = current.map(split_list).unwrap_or_default();
    let mut added = Vec::new();
    for a in add {
        let n = norm_entry(a);
        if !cur.iter().any(|c| norm_entry(c) == n) && !added.iter().any(|c: &String| norm_entry(c) == n) {
            added.push(a.clone());
        }
    }
    let mut all = added.clone();
    all.extend(cur);
    (all.join(";"), added)
}

/// Remove `entries` (as added earlier) from a `;` list.
pub fn remove(current: &str, entries: &[String]) -> String {
    let drop: Vec<String> = entries.iter().map(|e| norm_entry(e)).collect();
    split_list(current).into_iter().filter(|c| !drop.contains(&norm_entry(c))).collect::<Vec<_>>().join(";")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists() {
        assert_eq!(split_list("C:/a;D:\\b"), vec!["C:/a", "D:\\b"]);
        assert_eq!(split_list("/usr/lib:/opt/x"), vec!["/usr/lib", "/opt/x"]);
        assert_eq!(split_list("C:/a"), vec!["C:/a"]);
        let (v, added) = prepend(Some("C:\\x;C:\\y"), &["C:/y".into(), "D:\\z".into()]);
        assert_eq!(v, "D:\\z;C:\\x;C:\\y");
        assert_eq!(added, vec!["D:\\z"]);
        assert_eq!(remove(&v, &added), "C:\\x;C:\\y");
    }

    #[test]
    fn detects_manifest_and_triplet() {
        let base = std::env::temp_dir().join(format!("organic-test-{}", std::process::id()));
        let proj = base.join("proj");
        std::fs::create_dir_all(proj.join("build/vcpkg_installed/x64-windows/lib/pkgconfig")).unwrap();
        std::fs::create_dir_all(proj.join("build/vcpkg_installed/x64-windows/include")).unwrap();
        std::fs::create_dir_all(proj.join("src/deep")).unwrap();
        std::fs::write(proj.join("vcpkg.json"), "{}").unwrap();
        let env = vec![];
        // The machine's global environment may exist; it isn't part of this.
        let p: Vec<Prefix> = detect(&proj.join("src/deep"), &env).into_iter().filter(|p| p.kind != Kind::Global).collect();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].kind, Kind::VcpkgManifest);
        assert_eq!(p[0].detail, "x64-windows");
        assert_eq!(p[0].pkgconfig_dirs().len(), 1);
        let _ = std::fs::remove_dir_all(&base);
    }
}
