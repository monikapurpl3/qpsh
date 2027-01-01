//! Finding the library prefixes a project uses: vcpkg (manifest or
//! classic), conda / pixi environments, and explicit ORGANIC_PREFIX dirs.
//!
//! A prefix is a directory with the usual `include/`, `lib/`, `bin/`,
//! `lib/pkgconfig/` layout (for conda on Windows that is `<env>/Library`).

use crate::toolchain::{self, Family};
use std::path::{Path, PathBuf};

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
    /// What organic built itself (`[source]` in organic.toml).
    Source,
    /// Installed on this PC by somebody else ([`crate::onpc`]): where its
    /// headers and libraries are.
    Installed { include: String, lib: String },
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
            Kind::Source => "organic (source)",
            Kind::Installed { .. } => "installed",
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
                // (lib/qt6/bin: Qt's tools under their usual names.)
                [env.to_path_buf(), lib.join("mingw-w64/bin"), lib.join("usr/bin"), lib.join("bin"), lib.join("lib/qt6/bin"), env.join("Scripts"), env.join("bin")].into_iter().filter(|p| p.fast_dir()).collect()
            }
            _ => self.existing(&["bin"]),
        }
    }
    pub fn include_dirs(&self) -> Vec<PathBuf> {
        match &self.kind {
            Kind::Installed { include, .. } => vec![if include.is_empty() { self.root.clone() } else { self.root.join(include) }],
            _ => self.existing(&["include"]),
        }
    }
    pub fn lib_dirs(&self) -> Vec<PathBuf> {
        match &self.kind {
            Kind::Installed { lib, .. } => self.existing(&[lib]),
            _ => self.existing(&["lib"]),
        }
    }
    pub fn pkgconfig_dirs(&self) -> Vec<PathBuf> {
        match &self.kind {
            Kind::Installed { lib, .. } => self.existing(&[&format!("{lib}/pkgconfig"), "share/pkgconfig"]),
            _ => self.existing(&["lib/pkgconfig", "share/pkgconfig"]),
        }
    }
    /// Folders for CMAKE_PREFIX_PATH. CMake looks into lib/cmake by itself, not
    /// into lib64-msvc-14.3/cmake.
    fn cmake_dirs(&self) -> Vec<PathBuf> {
        let mut v = vec![self.root.clone()];
        if let Kind::Installed { lib, .. } = &self.kind {
            if lib != "lib" {
                v.extend(self.existing(&[&format!("{lib}/cmake")]));
            }
        }
        v
    }
    pub fn label(&self) -> String {
        if self.detail.is_empty() { self.kind.name().to_string() } else { format!("{} {}", self.kind.name(), self.detail) }
    }
}

fn getenv<'a>(env: &'a [(String, String)], k: &str) -> Option<&'a str> {
    env.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str()).filter(|v| !v.is_empty())
}

/// Triplets in order of preference for this machine.
pub(crate) fn preferred_triplets(env: &[(String, String)], family: Family) -> Vec<String> {
    let mut v = Vec::new();
    for k in ["VCPKG_TARGET_TRIPLET", "VCPKG_DEFAULT_TRIPLET"] {
        if let Some(t) = getenv(env, k) {
            v.push(t.to_string());
        }
    }
    let arm = getenv(env, "PROCESSOR_ARCHITECTURE").is_some_and(|a| a.eq_ignore_ascii_case("ARM64"));
    let base: &[&str] = if family == Family::Zig {
        // Static, as is usual with zig, whose linker also doesn't export a
        // DLL's functions by itself as GNU ld does.
        if arm { &["arm64-mingw-static-release", "arm64-mingw-static"] } else { &["x64-mingw-static-release", "x64-mingw-static"] }
    } else if family.mingw() && arm {
        &["arm64-mingw-dynamic", "arm64-mingw-static"]
    } else if family.mingw() {
        &["x64-mingw-dynamic-release", "x64-mingw-dynamic", "x64-mingw-static-release", "x64-mingw-static", "x86-mingw-dynamic", "x86-mingw-static"]
    } else if arm {
        &["arm64-windows", "arm64-windows-static-md", "arm64-windows-static", "x64-windows", "x64-windows-static-md", "x64-windows-static"]
    } else {
        &["x64-windows", "x64-windows-static-md", "x64-windows-static", "x64-windows-release", "x86-windows", "x86-windows-static"]
    };
    v.extend(base.iter().map(|s| s.to_string()));
    v
}

/// `<installed>/<triplet>`, choosing the triplet that is there.
fn pick_triplet(installed: &Path, env: &[(String, String)], family: Family) -> Option<(PathBuf, String)> {
    for t in preferred_triplets(env, family) {
        let p = installed.join(&t);
        if p.join("include").fast_dir() || p.join("lib").fast_dir() {
            return Some((p, t));
        }
    }
    // Any other triplet directory (vcpkg/ holds metadata). MSVC and MinGW
    // builds don't mix, but a C library of either works for both.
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
pub(crate) fn manifest_installed_dirs(project: &Path) -> Vec<PathBuf> {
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

/// The project `cwd` is in, for detection.
pub fn project_root(cwd: &Path) -> Option<PathBuf> {
    walk_up(cwd).find(|d| marks(d) != 0)
}

/// All prefixes that apply in `cwd`, most specific first.
pub fn detect(cwd: &Path, env: &[(String, String)]) -> Vec<Prefix> {
    detect_with(cwd, env, false).0
}

/// Those of a project that are not used because it isn't trusted.
pub fn untrusted(cwd: &Path, env: &[(String, String)]) -> Vec<Prefix> {
    detect_with(cwd, env, false).1
}

fn detect_with(cwd: &Path, env: &[(String, String)], cached: bool) -> (Vec<Prefix>, Vec<Prefix>) {
    crate::conda::set_home_from_env(env);
    let family = toolchain::find_family(cwd, env, &|d| (if cached { marks_cached(d) } else { marks(d) }) & MARK_ORGANIC != 0).0;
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
    let mut blocked = Vec::new();
    // The nearest project wins; stop at the first directory with a marker.
    for dir in walk_up(cwd) {
        let m = if cached { marks_cached(&dir) } else { marks(&dir) };
        if m == 0 {
            continue;
        }
        let mut found = false;
        let mut project = Vec::new();
        let pixi_envs = dir.join(".pixi").join("envs");
        if m & MARK_PIXI != 0 && pixi_envs.fast_dir() {
            let name = getenv(env, "PIXI_ENVIRONMENT_NAME").unwrap_or("default").to_string();
            let lib = pixi_envs.join(&name).join("Library");
            if lib.fast_dir() {
                project.push(Prefix { kind: Kind::Pixi, root: lib, detail: name, source: qcore::display_path(&dir) });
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
            if let Some((root, t)) = dirs.iter().find_map(|d| pick_triplet(d, env, family)) {
                project.push(Prefix { kind: Kind::VcpkgManifest, root, detail: t, source: qcore::display_path(&dir) });
            }
        }
        if m & MARK_ORGANIC != 0 {
            found = true;
            project.extend(own_prefixes(&dir.join(".organic"), Kind::Organic, &qcore::display_path(&dir), env, family));
        }
        for p in project {
            // (VCPKG_INSTALLED_DIR may name a folder of the user's. A list of
            // what is installed is only good if organic wrote it here.)
            let listed = matches!(p.kind, Kind::Installed { .. });
            let of = if listed { dir.join(".organic") } else { p.root.clone() };
            if !listed && !p.root.starts_with(&dir) || crate::trust::trusted(&crate::trust::deciding(&of, &dir)) {
                push(p);
            } else {
                blocked.push(p);
            }
        }
        if found {
            break;
        }
    }
    let globals = if cached { globals_cached(env, family) } else { globals(env, family) };
    for p in globals {
        push(p);
    }
    (out, blocked)
}

/// What organic installed in `dir` (a project's .organic, or the global
/// environment): conda-forge's libraries and those vcpkg built. For a MinGW
/// compiler its own builds come first, since they replace C++ libraries of
/// the same name that it can't use.
fn own_prefixes(dir: &Path, kind: Kind, source: &str, env: &[(String, String)], family: Family) -> Vec<Prefix> {
    let built = |f: Family| {
        let (root, t) = pick_triplet(&dir.join(f.vcpkg_dir()).join("vcpkg_installed"), env, f)?;
        Some(Prefix { kind: Kind::VcpkgManifest, root, detail: t, source: source.to_string() })
    };
    let own = if family.mingw() { built(family) } else { None };
    // Without a build of its own, C libraries built with MSVC still do.
    let msvc = if own.is_none() { built(Family::Msvc) } else { None };
    let lib = dir.join("env").join("Library");
    let conda = lib.fast_dir().then(|| Prefix { kind, root: lib, detail: String::new(), source: source.to_string() });
    // Last: Conan brings libraries that the others may have too.
    let root = dir.join(family.source_dir());
    let sources = root.fast_dir().then(|| Prefix { kind: Kind::Source, root, detail: String::new(), source: source.to_string() });
    let installed = crate::onpc::used(dir).into_iter().map(|(name, k)| Prefix { kind: Kind::Installed { include: k.include, lib: k.lib }, root: k.root, detail: name, source: source.to_string() });
    own.into_iter().chain(conda).chain(msvc).chain(sources).chain(installed).collect()
}

/// The prefixes that don't depend on the directory: the active conda
/// environment, VCPKG_ROOT, organic's global environment.
fn globals(env: &[(String, String)], family: Family) -> Vec<Prefix> {
    let mut out = Vec::new();
    if let Some(c) = getenv(env, "CONDA_PREFIX") {
        let lib = Path::new(c).join("Library");
        if lib.fast_dir() {
            let name = getenv(env, "CONDA_DEFAULT_ENV").unwrap_or("").to_string();
            out.push(Prefix { kind: Kind::Conda, root: lib, detail: name, source: "CONDA_PREFIX".into() });
        }
    }
    if let Some(r) = getenv(env, "VCPKG_ROOT") {
        if let Some((root, t)) = pick_triplet(&Path::new(r).join("installed"), env, family) {
            out.push(Prefix { kind: Kind::VcpkgClassic, root, detail: t, source: "VCPKG_ROOT".into() });
        }
    }
    let global = crate::conda::cache_root().join("global");
    if global.fast_dir() {
        out.extend(own_prefixes(&global, Kind::Global, "organic add -g", env, family));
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
    "CC",
    "CXX",
    "FC",
    toolchain::VAR,
    "PATH",
];

/// How long cached global prefixes and results are trusted; organic's
/// own commands clear the caches at once ([`invalidate`]).
const TTL: std::time::Duration = std::time::Duration::from_secs(1);

static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Forget cached detection (after installing, adding or removing).
pub fn invalidate() {
    GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// Changes with [`invalidate`].
pub fn generation() -> u64 {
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
    // PATH only matters for telling a compiler's kind.
    let path = toolchain::reads_path(env);
    for v in DETECT_VARS.iter().filter(|v| path || **v != "PATH") {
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

fn globals_cached(env: &[(String, String)], family: Family) -> Vec<Prefix> {
    static CACHE: std::sync::Mutex<Option<Timed<Vec<Prefix>>>> = std::sync::Mutex::new(None);
    // The project can choose the family too.
    let key = format!("{}{}", env_key(env), family.name());
    if let Some(t) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if t.fresh(&key) {
            return t.value.clone();
        }
    }
    let generation = generation();
    let v = globals(env, family);
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Timed { key, at: std::time::Instant::now(), generation, value: v.clone() });
    v
}

/// What the shell activates in `cwd`: the prefixes, the directories each
/// variable gets ([`entries`]), and the prefixes that aren't trusted.
/// Cached per directory for a second; project markers are always checked.
pub type Activation = std::sync::Arc<(Vec<Prefix>, Vec<(&'static str, Vec<String>)>, Vec<Prefix>)>;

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
    let (prefixes, blocked) = detect_with(cwd, env, true);
    let wanted = entries(&prefixes);
    let a: Activation = std::sync::Arc::new((prefixes, wanted, blocked));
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
    // gcc's (and clang's) INCLUDE and LIB. Not CPATH: its directories come
    // before those a build gives with -isystem, and could hold another
    // version of a library than the one it found.
    VarSpec { name: "C_INCLUDE_PATH", backslashes: false },
    VarSpec { name: "CPLUS_INCLUDE_PATH", backslashes: false },
    VarSpec { name: "LIBRARY_PATH", backslashes: false },
    // autoconf's macros, for autoreconf.
    VarSpec { name: "ACLOCAL_PATH", backslashes: false },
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
                    "INCLUDE" | "C_INCLUDE_PATH" | "CPLUS_INCLUDE_PATH" => p.include_dirs(),
                    "LIB" | "LIBRARY_PATH" => p.lib_dirs(),
                    "PKG_CONFIG_PATH" => p.pkgconfig_dirs(),
                    "ACLOCAL_PATH" => p.existing(&["share/aclocal"]),
                    _ => p.cmake_dirs(),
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
    let mut cur: Vec<String> = current.map(split_list).unwrap_or_default();
    // An outer shell may have added the same project's libraries for
    // another compiler: those would be found first.
    let home = |n: &str| ["/.organic/", "/organic/global/"].iter().find_map(|m| n.find(m).map(|i| n[..i + m.len()].to_string()));
    let homes: Vec<String> = add.iter().filter_map(|a| home(&norm_entry(a))).collect();
    let before = cur.len();
    let keep: Vec<String> = add.iter().map(|a| norm_entry(a)).collect();
    if !homes.is_empty() {
        cur.retain(|c| {
            let n = norm_entry(c);
            keep.contains(&n) || !home(&n).is_some_and(|h| homes.contains(&h))
        });
    }
    let mut added = Vec::new();
    for a in add {
        let n = norm_entry(a);
        if !cur.iter().any(|c| norm_entry(c) == n) && !added.iter().any(|c: &String| norm_entry(c) == n) {
            added.push(a.clone());
        }
    }
    let mut all = added.clone();
    if cur.len() < before {
        // Changed compilers: this one's order.
        all = add.to_vec();
        cur.retain(|c| !keep.contains(&norm_entry(c)));
    }
    // DLLs for conda-forge's MinGW programs come last: a gcc of the user's has some
    // of the same names, and its parts would load these if another program than
    // qpsh starts them.
    let only_dlls = |d: &String| norm_entry(d).ends_with("/library/mingw-w64/bin") && !Path::new(d).join("gcc.exe").is_file();
    let (last, mut all): (Vec<String>, Vec<String>) = all.into_iter().partition(only_dlls);
    all.extend(cur);
    all.extend(last);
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
        let (w, more) = prepend(Some("C:/gcc/bin"), &["C:/p/.organic/env".into(), "C:/p/.organic/env/Library/mingw-w64/bin".into(), "C:/p/.organic/env/Library/bin".into()]);
        assert_eq!(w, "C:/p/.organic/env;C:/p/.organic/env/Library/bin;C:/gcc/bin;C:/p/.organic/env/Library/mingw-w64/bin");
        assert_eq!((more.len(), remove(&w, &more)), (3, "C:/gcc/bin".to_string()));
        assert_eq!(remove(&v, &added), "C:\\x;C:\\y");
        // Another compiler's libraries of the same project go.
        let (gnu, env, msvc) = ("C:/p/.organic/vcpkg-gnu/i", "C:/p/.organic/env/i", "C:/p/.organic/vcpkg/i");
        let (v, added) = prepend(Some(&format!("{gnu};{env};C:/x;C:/q/.organic/env/i")), &[env.into(), msvc.into()]);
        assert_eq!(v, format!("{env};{msvc};C:/x;C:/q/.organic/env/i"));
        assert_eq!(added, vec![msvc]);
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
        // Found, but not used: nobody allowed it. (The machine's global
        // environment may exist; it isn't part of this.)
        assert!(detect(&proj.join("src/deep"), &env).iter().all(|p| p.kind == Kind::Global));
        let p = untrusted(&proj.join("src/deep"), &env);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].kind, Kind::VcpkgManifest);
        assert_eq!(p[0].detail, "x64-windows");
        assert_eq!(p[0].pkgconfig_dirs().len(), 1);
        let _ = std::fs::remove_dir_all(&base);
    }
}
