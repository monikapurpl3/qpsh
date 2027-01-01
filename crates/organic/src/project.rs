//! Projects: which backend owns a directory (organic.toml for conda-forge,
//! vcpkg.json for vcpkg, pixi.toml for pixi), the manifest and lock file,
//! and the add / remove / sync / update flows.

use crate::conda::{cache_root, Channel, MatchSpec, Solver};
use crate::install::{human, Env, Pin};
use crate::toolchain::Family;
use crate::plan::{Ask, Plan};
use crate::value::{parse_json, to_json, Value};
use qcore::RunOpts;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const MANIFEST: &str = "organic.toml";
pub const LOCK: &str = "organic.lock";
pub const DEFAULT_CHANNEL: &str = "conda-forge";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Conda,
    Vcpkg,
    Pixi,
}

pub struct Project {
    pub root: PathBuf,
    pub backend: Backend,
    pub global: bool,
}

pub fn global_root() -> PathBuf {
    cache_root().join("global")
}

/// The project for `cwd`: the nearest directory with a manifest, else
/// the git root (or `cwd`) as a new organic project.
pub fn find(cwd: &Path, global: bool, force: Option<Backend>) -> Project {
    if global {
        return Project { root: global_root(), backend: Backend::Conda, global: true };
    }
    let mut cur = Some(cwd.to_path_buf());
    let mut git_root: Option<PathBuf> = None;
    while let Some(d) = cur {
        let found = if d.join(MANIFEST).is_file() {
            Some(Backend::Conda)
        } else if d.join("vcpkg.json").is_file() {
            Some(Backend::Vcpkg)
        } else if d.join("pixi.toml").is_file() {
            Some(Backend::Pixi)
        } else {
            None
        };
        if let Some(b) = found {
            return Project { root: d, backend: force.unwrap_or(b), global: false };
        }
        if git_root.is_none() && d.join(".git").exists() {
            git_root = Some(d.clone());
        }
        cur = d.parent().map(|p| p.to_path_buf());
    }
    Project { root: git_root.unwrap_or_else(|| cwd.to_path_buf()), backend: force.unwrap_or(Backend::Conda), global: false }
}

impl Project {
    pub fn env_dir(&self) -> PathBuf {
        if self.global { self.root.join("env") } else { self.root.join(".organic").join("env") }
    }
    /// Where vcpkg builds this project's libraries for a family of
    /// compilers: a generated vcpkg manifest project whose
    /// vcpkg_installed/<triplet> is one of the prefixes. One for each
    /// family, since vcpkg removes what was built for another triplet.
    pub fn vcpkg_dir(&self, family: Family) -> PathBuf {
        let d = if self.global { self.root.clone() } else { self.root.join(".organic") };
        d.join(family.vcpkg_dir())
    }
    /// Where the `[source]` libraries go for a family of compilers.
    pub fn source_dir(&self, family: Family) -> PathBuf {
        let d = if self.global { self.root.clone() } else { self.root.join(".organic") };
        d.join(family.source_dir())
    }
    pub fn lock(&self) -> PathBuf {
        self.root.join(LOCK)
    }
}

// ------------------------------------------------------------ organic.toml

/// `[dependencies]` (conda-forge), `[vcpkg]` and `[source]` entries and the
/// channel, in file order.
#[derive(Clone)]
pub struct Manifest {
    pub deps: Vec<(String, String)>,
    pub vcpkg: Vec<(String, String)>,
    /// Where each comes from ([`crate::source::Spec`]).
    pub source: Vec<(String, String)>,
    pub channel: String,
    /// `toolchain = "gnu"` or `"msvc"`: whose C++ libraries to use.
    pub toolchain: Option<String>,
    /// Entries whose names can't be those of a library.
    pub wrong: Vec<String>,
    /// Those that this project takes from what is installed on this PC
    /// ([`Manifest::hide`]).
    pub here: Vec<String>,
    text: String,
}

/// Can this be a library's name? They become parts of paths, of vcpkg's
/// settings and of scripts.
pub fn is_name(n: &str) -> bool {
    n.len() <= 128 && n.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') && n.bytes().all(|c| c.is_ascii_alphanumeric() || b"+-_.".contains(&c)) && !n.contains("..") && !n.ends_with('.')
}

/// `name[one,two]`, vcpkg's way to ask for optional parts of a library: the
/// name and the parts (`[one,two]`, which is also their text in organic.toml).
pub fn with_features(n: &str) -> Option<(&str, &str)> {
    let (name, rest) = n.split_at(n.find('[')?);
    let parts = rest.strip_prefix('[')?.strip_suffix(']')?;
    let ok = |f: &str| !f.is_empty() && f.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
    (is_name(name) && parts.split(',').all(ok)).then_some((name, rest))
}

/// A port in vcpkg.json; `v` is what organic.toml says for it.
fn port_json(name: &str, v: &str) -> String {
    match with_features(&format!("{name}{v}")) {
        Some((_, f)) => format!("{{ \"name\": \"{name}\", \"features\": [\"{}\"] }}", f.trim_matches(['[', ']']).replace(',', "\", \"")),
        None => format!("\"{name}\""),
    }
}

pub const DEPS: &str = "dependencies";
pub const VCPKG: &str = "vcpkg";
pub const SOURCE: &str = "source";

const LISTS: [&str; 3] = [DEPS, VCPKG, SOURCE];

fn unquote(v: &str) -> String {
    let v = v.trim();
    let v = v.split(" #").next().unwrap_or(v).trim();
    v.trim_matches('"').trim_matches('\'').to_string()
}

impl Manifest {
    pub fn read(path: &Path) -> Manifest {
        let text = std::fs::read_to_string(path).unwrap_or_default().replace("\r\n", "\n");
        let mut m = Manifest { deps: Vec::new(), vcpkg: Vec::new(), source: Vec::new(), channel: DEFAULT_CHANNEL.into(), toolchain: None, wrong: Vec::new(), here: Vec::new(), text: text.clone() };
        let mut section = String::new();
        for line in text.lines() {
            let t = line.trim();
            if t.starts_with('#') || t.is_empty() {
                continue;
            }
            if t.starts_with('[') {
                section = t.trim_matches(['[', ']']).trim().to_string();
                continue;
            }
            let Some((k, v)) = t.split_once('=') else { continue };
            let (k, v) = (unquote(k), unquote(v));
            if LISTS.contains(&section.as_str()) && !is_name(&k) {
                m.wrong.push(crate::value::plain_text(&k));
                continue;
            }
            match section.as_str() {
                DEPS => m.deps.push((k, v)),
                VCPKG => m.vcpkg.push((k, v)),
                SOURCE => m.source.push((k, v)),
                "organic" if k == "channel" => m.channel = v,
                "organic" if k == "toolchain" => m.toolchain = Some(v),
                _ => {}
            }
        }
        m
    }

    /// Nothing is to be got for these: they are installed on this PC
    /// ([`crate::onpc`]). The file still lists them, for other PCs.
    pub fn hide(&mut self, names: &[String]) {
        for l in [&mut self.deps, &mut self.vcpkg, &mut self.source] {
            l.retain(|(n, _)| !names.contains(n));
        }
        self.here.extend(names.iter().cloned());
        if self.text.trim().is_empty() {
            self.text = Manifest::new_text();
        }
    }

    fn new_text() -> String {
        "# Libraries for this project, installed by `organic` from conda-forge\n\
         # into .organic/env (prebuilt). Versions use conda syntax: \"*\",\n\
         # \">=3\", \"1.3.*\".\n\n[dependencies]\n"
            .to_string()
    }

    /// Set (or add) a conda-forge dependency, keeping the rest of the file
    /// as it is.
    pub fn set(&mut self, name: &str, spec: &str) {
        self.set_in(DEPS, name, spec);
    }

    /// Set (or add) an entry of a section. A library lives in one of
    /// `[dependencies]`, `[vcpkg]` and `[source]` only.
    pub fn set_in(&mut self, which: &str, name: &str, spec: &str) {
        if self.text.trim().is_empty() {
            self.text = Manifest::new_text();
        }
        if LISTS.contains(&which) {
            for other in LISTS.iter().filter(|o| **o != which) {
                if self.list(other).iter().any(|(k, _)| k == name) {
                    self.remove_from(other, name);
                }
            }
        }
        let line = format!("{name} = \"{spec}\"");
        let mut lines: Vec<String> = self.text.lines().map(|l| l.to_string()).collect();
        let mut section = String::new();
        let (mut header, mut last_entry) = (None, None);
        let mut done = false;
        for (i, l) in lines.iter_mut().enumerate() {
            let t = l.trim().to_string();
            if t.starts_with('[') {
                section = t.trim_matches(['[', ']']).trim().to_string();
                if section == which {
                    header = Some(i);
                }
                continue;
            }
            if section == which && !t.is_empty() && !t.starts_with('#') {
                last_entry = Some(i);
                if t.split_once('=').is_some_and(|(k, _)| unquote(k) == name) {
                    *l = line.clone();
                    done = true;
                }
            }
        }
        if !done {
            match last_entry.or(header) {
                Some(i) => lines.insert(i + 1, line),
                None => {
                    if !lines.last().is_some_and(|l| l.is_empty()) {
                        lines.push(String::new());
                    }
                    if which == VCPKG {
                        lines.push("# Libraries conda-forge doesn't have, built from source by vcpkg".into());
                        lines.push("# into .organic/vcpkg. Versions come from vcpkg's baseline (organic.lock).".into());
                    }
                    if which == SOURCE {
                        lines.push("# Libraries neither of them has: where each comes from. Built into".into());
                        lines.push("# .organic/source, with ConanCenter's recipe (conan:) or its own build files.".into());
                    }
                    lines.push(format!("[{which}]"));
                    lines.push(line);
                }
            }
        }
        self.text = lines.join("\n") + "\n";
        if !LISTS.contains(&which) {
            return;
        }
        let list = self.list_mut(which);
        match list.iter_mut().find(|(k, _)| k == name) {
            Some(d) => d.1 = spec.to_string(),
            None => list.push((name.to_string(), spec.to_string())),
        }
    }

    fn list(&self, which: &str) -> &[(String, String)] {
        match which {
            DEPS => &self.deps,
            VCPKG => &self.vcpkg,
            _ => &self.source,
        }
    }

    fn list_mut(&mut self, which: &str) -> &mut Vec<(String, String)> {
        match which {
            DEPS => &mut self.deps,
            VCPKG => &mut self.vcpkg,
            _ => &mut self.source,
        }
    }

    /// Whether a section has this library.
    pub fn has(&self, name: &str) -> bool {
        LISTS.iter().any(|l| self.list(l).iter().any(|(k, _)| k == name))
    }

    /// Remove a library from whichever section has it.
    pub fn remove(&mut self, name: &str) -> bool {
        LISTS.iter().fold(false, |was, l| self.remove_from(l, name) | was)
    }

    fn remove_from(&mut self, which: &str, name: &str) -> bool {
        let list = self.list_mut(which);
        let before = list.len();
        list.retain(|(k, _)| k != name);
        let removed = before != list.len();
        let mut section = String::new();
        let kept: Vec<&str> = self
            .text
            .lines()
            .filter(|l| {
                let t = l.trim();
                if t.starts_with('[') {
                    section = t.trim_matches(['[', ']']).trim().to_string();
                    return true;
                }
                !(section == which && t.split_once('=').is_some_and(|(k, _)| unquote(k) == name))
            })
            .collect();
        self.text = kept.join("\n") + "\n";
        removed
    }

    pub fn write(&self, path: &Path) -> Result<(), String> {
        std::fs::write(path, &self.text).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn specs(&self) -> Vec<MatchSpec> {
        self.deps.iter().map(|(n, v)| MatchSpec::parse(&if v.trim().is_empty() || v == "*" { n.clone() } else { format!("{n} {v}") })).collect()
    }

    /// Identifies the inputs of a solve (for an up-to-date lock).
    pub fn hash(&self) -> String {
        let mut d: Vec<String> = self.deps.iter().map(|(k, v)| format!("{k}={v}")).collect();
        d.sort();
        d.push(format!("channel={}", self.channel));
        crate::net::hex(&crate::net::sha256(d.join("\n").as_bytes())[..8])
    }
}

// ------------------------------------------------------------ organic.lock

pub fn read_lock(path: &Path) -> Option<(String, Vec<Pin>)> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut hash = String::new();
    let mut pins = Vec::new();
    for l in text.lines() {
        if let Some(h) = l.strip_prefix("# inputs: ") {
            hash = h.trim().to_string();
            continue;
        }
        if l.starts_with('#') || l.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() >= 5 {
            pins.push(Pin { name: f[0].into(), version: f[1].into(), build: f[2].into(), sha256: f[3].into(), url: f[4].into(), size: f.get(5).and_then(|s| s.parse().ok()).unwrap_or(0) });
        }
    }
    Some((hash, pins))
}

const BASELINE: &str = "# vcpkg baseline: ";

/// The vcpkg registry commit the `[vcpkg]` libraries were built from.
pub fn lock_baseline(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines().find_map(|l| l.strip_prefix(BASELINE)).map(|s| s.trim().to_string()).filter(|s| s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit()))
}

/// Record (or drop) the vcpkg baseline in organic.lock, keeping the rest.
pub fn set_lock_baseline(path: &Path, baseline: Option<&str>) -> Result<(), String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    if text.is_empty() && baseline.is_none() {
        return Ok(());
    }
    let mut lines: Vec<String> = text.lines().filter(|l| !l.starts_with(BASELINE)).map(|l| l.to_string()).collect();
    if lines.is_empty() {
        lines.push("# organic.lock: exact packages for organic.toml. Commit it; `organic sync`".into());
        lines.push("# installs exactly these. Regenerate with `organic update`.".into());
    }
    if let Some(b) = baseline {
        let at = lines.iter().position(|l| !l.starts_with('#')).unwrap_or(lines.len());
        lines.insert(at, format!("{BASELINE}{b}"));
    }
    std::fs::write(path, lines.join("\n") + "\n").map_err(|e| format!("{}: {e}", path.display()))
}

pub fn write_lock(path: &Path, hash: &str, pins: &[Pin]) -> Result<(), String> {
    let baseline = lock_baseline(path);
    let mut s = String::from("# organic.lock: exact packages for organic.toml. Commit it; `organic sync`\n# installs exactly these. Regenerate with `organic update`.\n");
    s.push_str(&format!("# inputs: {hash}\n"));
    if let Some(b) = baseline {
        s.push_str(&format!("{BASELINE}{b}\n"));
    }
    let mut p = pins.to_vec();
    p.sort_by(|a, b| a.name.cmp(&b.name));
    for x in p {
        s.push_str(&format!("{} {} {} {} {} {}\n", x.name, x.version, x.build, x.sha256, x.url, x.size));
    }
    std::fs::write(path, s).map_err(|e| format!("{}: {e}", path.display()))
}

// ------------------------------------------------------------ conda flows

pub struct Ui<'a> {
    pub err: std::sync::Mutex<&'a mut dyn Write>,
}

impl Ui<'_> {
    pub fn say(&self, s: &str) {
        let mut err = self.err.lock().unwrap();
        for w in crate::conda::take_warnings() {
            let _ = writeln!(err, "organic: warning: {w}");
        }
        let _ = writeln!(err, "organic: {s}");
    }
}

fn display(p: &Path, cwd: &Path) -> String {
    let s = qcore::display_path(p);
    let c = qcore::display_path(cwd);
    s.strip_prefix(&format!("{}/", c.trim_end_matches('/'))).map(|r| r.to_string()).unwrap_or(s)
}

pub struct CondaOpts {
    pub refresh: bool,
    /// Re-resolve these names freely (empty: keep what is installed).
    pub update: Option<Vec<String>>,
    pub command: String,
}

/// Solve the manifest, install into the environment, write the lock.
pub fn conda_sync(p: &Project, m: &Manifest, env_vars: &[(String, String)], cwd: &Path, o: &CondaOpts, ui: &Ui) -> Result<(), String> {
    let t0 = std::time::Instant::now();
    let env = Env::new(p.env_dir());
    let lock_path = p.lock();
    let hash = m.hash();
    let lock = read_lock(&lock_path);
    // A lock file for all of them, where this PC has some already: it stays as
    // it is, and those aren't installed.
    let whole = (!m.here.is_empty() && o.update.is_none()).then(|| Manifest::read(&p.root.join(MANIFEST)).hash()).filter(|h| lock.as_ref().is_some_and(|(l, pins)| l == h && !pins.is_empty()));
    let pins: Vec<Pin> = match (&lock, &o.update) {
        (Some((_, pins)), _) if whole.is_some() => pins.iter().filter(|x| !m.here.contains(&x.name)).cloned().collect(),
        // An up-to-date lock is installed as it is.
        (Some((h, pins)), None) if *h == hash && !pins.is_empty() => pins.clone(),
        _ if m.deps.is_empty() => Vec::new(),
        _ => {
            let chan = Channel::new(&m.channel, o.refresh);
            let mut solver = Solver::new(&chan, env_vars);
            let mut keep: HashMap<String, String> = HashMap::new();
            if let Some((_, pins)) = &lock {
                for x in pins {
                    keep.insert(x.name.clone(), x.filename().to_string());
                }
            }
            for i in env.installed() {
                keep.entry(i.name.clone()).or_insert(i.filename.clone());
            }
            match &o.update {
                Some(names) if names.is_empty() => keep.clear(),
                Some(names) => keep.retain(|k, _| !names.contains(k)),
                None => {}
            }
            solver.prefer(keep);
            ui.say(&format!("resolving {} from {}", m.deps.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", "), m.channel));
            let sol = solver.solve(&m.specs())?;
            if let Some(py) = sol.iter().find(|r| r.noarch == "python") {
                return Err(format!("{} is a Python package; install Python packages with pip/uv (or use pixi)", py.name));
            }
            sol.iter().map(Pin::from_record).collect()
        }
    };
    // Show the plan.
    let installed = env.installed();
    let mut plan: Vec<String> = Vec::new();
    for x in &pins {
        match installed.iter().find(|i| i.name == x.name) {
            None => plan.push(format!("  + {} {}", x.name, x.version)),
            Some(i) if i.filename != x.filename() => plan.push(format!("  ~ {} {} -> {}", x.name, i.version, x.version)),
            _ => {}
        }
    }
    for i in &installed {
        if !pins.iter().any(|x| x.name == i.name) {
            plan.push(format!("  - {} {}", i.name, i.version));
        }
    }
    for l in &plan {
        let _ = writeln!(ui.err.lock().unwrap(), "{l}");
    }
    let log = |s: &str| ui.say(s);
    let (added, removed) = env.apply(&pins, &o.command, &log)?;
    if !p.global {
        let dot = p.root.join(".organic");
        let _ = std::fs::write(dot.join(".gitignore"), "# organic's environment: rebuilt from organic.lock by `organic sync`\n*\n");
    }
    if whole.is_none() {
        write_lock(&lock_path, &hash, &pins)?;
    }
    let total: u64 = pins.iter().map(|x| x.size).sum();
    let secs = t0.elapsed().as_secs_f64();
    let where_ = display(&p.env_dir(), cwd);
    if added.is_empty() && removed.is_empty() {
        ui.say(&format!("{} packages up to date in {where_}", pins.len()));
    } else {
        ui.say(&format!("{} packages ({}) in {where_}: {} added, {} removed, {secs:.1}s", pins.len(), human(total), added.len(), removed.len()));
    }
    Ok(())
}

/// The packages that [`conda_sync`] would add from another place than
/// conda-forge, by place. The project's author chooses it: `channel` in
/// organic.toml, or any address in organic.lock.
pub fn from_elsewhere(p: &Project, m: &Manifest) -> Vec<(String, Vec<String>)> {
    let home = crate::conda::base_of(DEFAULT_CHANNEL);
    let there = Env::new(p.env_dir()).installed();
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    let mut put = |place: &str, name: &str| match out.iter_mut().find(|(p, _)| p == place) {
        Some((_, names)) => names.push(name.to_string()),
        None => out.push((place.to_string(), vec![name.to_string()])),
    };
    match read_lock(&p.lock()) {
        Some((hash, pins)) if hash == m.hash() && !pins.is_empty() => {
            for x in pins.iter().filter(|x| !x.url.starts_with(&format!("{home}/")) && !there.iter().any(|i| i.filename == x.filename() && i.sha256 == x.sha256)) {
                put(x.url.rsplitn(3, '/').nth(2).unwrap_or(&x.url), &x.name);
            }
        }
        _ => {
            let base = crate::conda::base_of(&m.channel);
            if base != home {
                m.deps.iter().filter(|(n, _)| !there.iter().any(|i| i.name == *n)).for_each(|(n, _)| put(&base, n));
            }
        }
    }
    out
}

/// For packages that installed nothing to build against, the development
/// package that conda-forge splits off (`dav1d` -> `dav1d-devel`); for gcc
/// the one with `ar`, `windres` and `strip` under these names.
pub fn dev_companions(p: &Project, m: &Manifest, added: &[String]) -> Vec<(String, String)> {
    let env = Env::new(p.env_dir());
    let installed = env.installed();
    let dev_file = |f: &str| {
        let l = f.to_ascii_lowercase();
        l.starts_with("library/include/") || (l.starts_with("library/lib/") && l.ends_with(".lib")) || l.ends_with(".pc")
    };
    let chan = Channel::new(&m.channel, false);
    let names = chan.all_names().unwrap_or_default();
    let mut out = Vec::new();
    for a in added {
        let Some(inst) = installed.iter().find(|i| &i.name == a) else { continue };
        if crate::toolchain::is_gcc_package(a) {
            // gcc alone has only x86_64-w64-mingw32-windres and so on.
            let tools = "binutils".to_string();
            let known = m.deps.iter().any(|(n, _)| *n == tools) || out.iter().any(|(_, n)| *n == tools);
            if !known && names.binary_search(&tools).is_ok() {
                out.push((a.clone(), tools));
            }
            continue;
        }
        if inst.files.iter().any(|f| dev_file(f)) {
            continue;
        }
        let base = a.strip_prefix("lib").unwrap_or(a);
        let cands = [format!("{a}-devel"), format!("{base}-devel"), format!("lib{base}-devel"), format!("{a}-dev"), format!("{base}-dev"), format!("lib{base}-dev")];
        if let Some(dev) = cands.iter().find(|c| names.binary_search(c).is_ok()) {
            if !m.deps.iter().any(|(n, _)| n == dev) {
                out.push((a.clone(), dev.clone()));
            }
        }
    }
    out
}

// ------------------------------------------------------------ vcpkg

/// Where organic keeps a vcpkg of its own ([`get_vcpkg`]).
fn own_vcpkg() -> PathBuf {
    crate::conda::cache_root().join("vcpkg").join("vcpkg.exe")
}

/// vcpkg.exe, fetched from Microsoft's releases when there is none here
/// (no Visual Studio: a machine with only gcc).
fn get_vcpkg(ctx: &mut qcore::Ctx) -> Result<PathBuf, String> {
    if let Some(p) = find_vcpkg(ctx.env) {
        return Ok(p);
    }
    let exe = own_vcpkg();
    let dir = exe.parent().unwrap_or(Path::new(".")).to_path_buf();
    let _ = writeln!(ctx.stderr, "organic: vcpkg isn't installed; getting it from github.com/microsoft/vcpkg-tool into {}", qcore::display_path(&dir));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", qcore::display_path(&dir)))?;
    let body = crate::net::fetch("https://github.com/microsoft/vcpkg-tool/releases/latest/download/vcpkg.exe")?;
    let part = dir.join("vcpkg.exe.part");
    std::fs::write(&part, body).and_then(|_| std::fs::rename(&part, &exe)).map_err(|e| format!("{}: {e}", qcore::display_path(&exe)))?;
    // Its scripts and triplets (vcpkg knows their hash).
    let env = vcpkg_env(ctx, &exe);
    if run_env(ctx, &[exe.to_string_lossy().into_owned(), "bootstrap-standalone".into()], &dir, Some(env)) != 0 {
        let _ = std::fs::remove_file(&exe);
        return Err("vcpkg bootstrap-standalone failed".into());
    }
    Ok(exe)
}

/// vcpkg.exe: VCPKG_ROOT, PATH, the copy bundled with Visual Studio, then
/// organic's own.
pub fn find_vcpkg(env: &[(String, String)]) -> Option<PathBuf> {
    let get = |k: &str| env.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone());
    if let Some(r) = get("VCPKG_ROOT") {
        let p = Path::new(&r).join("vcpkg.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(path) = get("PATH") {
        for d in crate::prefix::split_list(&path) {
            let p = Path::new(&d).join("vcpkg.exe");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    for pf in ["ProgramFiles", "ProgramFiles(x86)"] {
        let Some(base) = get(pf) else { continue };
        let vs = Path::new(&base).join("Microsoft Visual Studio");
        let Ok(years) = std::fs::read_dir(&vs) else { continue };
        let mut found: Vec<PathBuf> = Vec::new();
        for y in years.flatten() {
            if let Ok(eds) = std::fs::read_dir(y.path()) {
                for e in eds.flatten() {
                    let p = e.path().join("VC").join("vcpkg").join("vcpkg.exe");
                    if p.is_file() {
                        found.push(p);
                    }
                }
            }
        }
        found.sort();
        if let Some(p) = found.pop() {
            return Some(p);
        }
    }
    Some(own_vcpkg()).filter(|p| p.is_file())
}

fn run(ctx: &mut qcore::Ctx, argv: &[String], cwd: &Path) -> i32 {
    run_env(ctx, argv, cwd, None)
}

fn run_env(ctx: &mut qcore::Ctx, argv: &[String], cwd: &Path, env: Option<Vec<(String, String)>>) -> i32 {
    let _ = ctx.stdout.flush();
    ctx.host.run(argv, &RunOpts { cwd: Some(cwd.to_path_buf()), env, ..Default::default() })
}

/// The environment for vcpkg.exe, with VCPKG_ROOT matching that copy
/// (a Visual Studio prompt may point it at another installation).
fn vcpkg_env(ctx: &qcore::Ctx, exe: &Path) -> Vec<(String, String)> {
    let root = exe.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let mut env: Vec<(String, String)> = ctx.env.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("VCPKG_ROOT")).cloned().collect();
    env.push(("VCPKG_ROOT".into(), root));
    env
}

fn path_of(env: &[(String, String)]) -> String {
    env.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case("PATH")).map(|(_, v)| v.clone()).unwrap_or_default()
}

fn with_path(mut env: Vec<(String, String)>, path: String) -> Vec<(String, String)> {
    env.retain(|(k, _)| !k.eq_ignore_ascii_case("PATH"));
    env.push(("PATH".into(), path));
    env
}

/// `env` with the project's own programs on PATH: a gcc that was installed
/// a moment ago isn't on this shell's yet.
pub(crate) fn with_env_bin(p: &Project, env: Vec<(String, String)>) -> Vec<(String, String)> {
    let bin = p.env_dir().join("Library").join("bin");
    if !bin.is_dir() {
        return env;
    }
    let path = format!("{};{}", qcore::display_path(&bin), crate::prefix::split_list(&path_of(&env)).join(";"));
    with_path(env, path)
}

/// `env` for building with a MinGW compiler: that one, Windows, Git and
/// PowerShell on PATH, nothing else. vcpkg's MinGW triplets make PATH part of
/// what a build is known by, and would build everything again after any
/// change to it.
fn for_builder(env: Vec<(String, String)>, compiler: &Path) -> Vec<(String, String)> {
    let dir = compiler.parent().map(qcore::display_path).unwrap_or_default();
    let windows = env.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case("SystemRoot")).map(|(_, v)| v.replace('\\', "/")).unwrap_or_else(|| "C:/Windows".into());
    let mut path = format!("{dir};{windows}/System32;{windows};{windows}/System32/Wbem;{windows}/System32/WindowsPowerShell/v1.0");
    for d in vcpkg_tools(&crate::prefix::split_list(&path_of(&env))) {
        path.push(';');
        path.push_str(&d);
    }
    with_path(env, path.replace('/', "\\"))
}

/// The folders of `path` with the Git and the PowerShell vcpkg wants. Without
/// them it downloads its own, and builds the libraries for MSVC again too:
/// its PowerShell is part of what those are known by. (Git only from its own
/// folder, which has nothing else in it; the Store's PowerShell is among
/// other programs, so that one only when there is no other.)
fn vcpkg_tools(path: &[String]) -> Vec<String> {
    let dirs: Vec<String> = path.iter().map(|d| d.replace('\\', "/").trim_end_matches('/').to_string()).collect();
    let has = |d: &&String, exe: &str| std::fs::symlink_metadata(Path::new(d.as_str()).join(exe)).is_ok();
    let ends = |d: &str, with: &str| d.to_ascii_lowercase().ends_with(with);
    let git = dirs.iter().filter(|d| ends(d, "/git/cmd")).find(|d| has(d, "git.exe"));
    let shells: Vec<&String> = dirs.iter().filter(|d| has(d, "pwsh.exe")).collect();
    let shell = shells.iter().find(|d| !ends(d, "/windowsapps")).or(shells.first()).copied();
    git.into_iter().chain(shell).cloned().collect()
}

/// What a run of vcpkg would build, from its dry run: (asked for, needed by
/// those). `cmd` starts vcpkg in the right folder with the right variables.
fn dry_run(ctx: &mut qcore::Ctx, cmd: &str) -> Result<(Vec<String>, Vec<String>), String> {
    let _ = ctx.stdout.flush();
    let (out, st) = match ctx.host.popen_read(cmd) {
        Ok(mut r) => {
            let mut b = Vec::new();
            let _ = std::io::Read::read_to_end(&mut r, &mut b);
            (String::from_utf8_lossy(&b).into_owned(), r.wait())
        }
        Err(e) => return Err(format!("vcpkg: {e}")),
    };
    if let Some(i) = out.find("does not contain an entry for port ") {
        let port = out[i + 35..].split_whitespace().next().unwrap_or("").to_string();
        return Err(format!("{port}: {NO_PORT} (try `organic search {port}`)"));
    }
    if st != 0 {
        let tail: Vec<&str> = out.lines().rev().take(15).collect();
        return Err(format!("vcpkg could not plan the build:\n{}", tail.into_iter().rev().collect::<Vec<_>>().join("\n")));
    }
    Ok(planned(&out))
}

const NO_PORT: &str = "vcpkg has no package of that name";

/// Show what vcpkg would build, and ask.
fn may_build(ctx: &mut qcore::Ctx, ask: Ask, (asked, needed): (Vec<String>, Vec<String>)) -> Result<(), String> {
    let plan = Plan { vcpkg: asked, vcpkg_needs: Some(needed), ..Default::default() };
    if plan.confirm(ctx, ask) { Ok(()) } else { Err(STOPPED.into()) }
}

/// The error when the user doesn't want something built.
pub const STOPPED: &str = "stopped before building";

pub fn vcpkg_cmd(ctx: &mut qcore::Ctx, p: &Project, action: &str, names: &[String], ask: Ask) -> Result<(), String> {
    let exe = get_vcpkg(ctx)?;
    let exe_s = exe.to_string_lossy().into_owned();
    let manifest = p.root.join("vcpkg.json");
    if !manifest.is_file() {
        let _ = writeln!(ctx.stderr, "organic: creating vcpkg.json in {}", qcore::display_path(&p.root));
        let env = vcpkg_env(ctx, &exe);
        if run_env(ctx, &[exe_s.clone(), "new".into(), "--application".into()], &p.root, Some(env)) != 0 {
            return Err("vcpkg new failed".into());
        }
    }
    let original = std::fs::read(&manifest).ok();
    match action {
        "add" => {
            for n in names {
                let (port, ver) = match n.find(['<', '>', '=', ' ']) {
                    Some(i) => (n[..i].to_string(), Some(n[i..].to_string())),
                    None => (n.clone(), None),
                };
                if let Some(v) = ver {
                    let _ = writeln!(ctx.stderr, "organic: note: vcpkg pins versions with a baseline; ignoring '{}' for {port}", v.trim());
                }
                let env = vcpkg_env(ctx, &exe);
                if run_env(ctx, &[exe_s.clone(), "add".into(), "port".into(), port.clone()], &p.root, Some(env)) != 0 {
                    return Err(format!("vcpkg add port {port} failed"));
                }
            }
        }
        "remove" => {
            let text = std::fs::read_to_string(&manifest).map_err(|e| e.to_string())?;
            let mut v = parse_json(&text)?;
            let deps: Vec<Value> = v.get("dependencies").map(|d| d.arr().to_vec()).unwrap_or_default();
            let before = deps.len();
            let kept: Vec<Value> = deps
                .into_iter()
                .filter(|d| {
                    let name = d.str().map(|s| s.to_string()).unwrap_or_else(|| d.s("name").to_string());
                    !names.contains(&name)
                })
                .collect();
            if kept.len() == before {
                return Err(format!("{} not in vcpkg.json", names.join(", ")));
            }
            v.set("dependencies", Value::Arr(kept));
            std::fs::write(&manifest, to_json(&v)).map_err(|e| e.to_string())?;
        }
        _ => {}
    }
    let env = vcpkg_env(ctx, &exe);
    if ask != Ask::Never {
        let path = env.iter().rev().find(|(k, _)| k == "PATH").map(|(_, v)| format!("PATH={} ", sq(v))).unwrap_or_default();
        let cmd = format!("cd {} && {path}{} install --dry-run --x-wait-for-lock 2>&1", sq(&qcore::display_path(&p.root)), sq(&exe_s));
        if let Err(e) = dry_run(ctx, &cmd).and_then(|b| may_build(ctx, ask, b)) {
            if let Some(t) = original.filter(|_| action == "add") {
                let _ = std::fs::write(&manifest, t);
            }
            return Err(e);
        }
    }
    let _ = writeln!(ctx.stderr, "organic: vcpkg install (builds from source the first time)");
    if run_env(ctx, &[exe_s, "install".into()], &p.root, Some(env)) != 0 {
        return Err("vcpkg install failed".into());
    }
    Ok(())
}

/// The triplet libraries are built for: VCPKG_TARGET_TRIPLET or
/// VCPKG_DEFAULT_TRIPLET, else x64-windows (arm64-windows on ARM64), which
/// like conda-forge gives DLLs and the dynamic CRT; for MinGW compilers
/// x64-mingw-dynamic, without its debug build where this vcpkg has that
/// triplet (it halves the time, and their release libraries do for
/// debugging, unlike MSVC's).
pub fn build_triplet(env: &[(String, String)], family: Family, vcpkg: &Path) -> String {
    let all = crate::prefix::preferred_triplets(env, family);
    let dir = vcpkg.parent().unwrap_or(Path::new(".")).join("triplets");
    let known = |t: &str| ["", "community"].iter().any(|d| dir.join(d).join(format!("{t}.cmake")).is_file());
    all.iter().find(|t| !t.ends_with("-release") || known(t)).cloned().unwrap_or_else(|| "x64-windows".into())
}

/// The conda-forge libraries of a project that a MinGW compiler can't link:
/// C++ ones, and static ones. (Its own name, vcpkg's name for it.)
pub fn for_vcpkg(p: &Project, m: &Manifest) -> Vec<(String, String)> {
    let env = Env::new(p.env_dir());
    let installed = env.installed();
    let of = |n: &str| installed.iter().find(|i| i.name == n);
    let mut out: Vec<(String, String)> = Vec::new();
    for (n, _) in &m.deps {
        if crate::toolchain::is_gcc_package(n) || m.vcpkg.iter().any(|(k, _)| k == n) {
            continue;
        }
        let Some(inst) = of(n) else { continue };
        // The libraries of libboost-devel are in libboost.
        let base = n.trim_end_matches("-devel").trim_end_matches("-dev");
        let mut files = inst.files.clone();
        if base != n && !files.iter().any(|f| f.to_ascii_lowercase().ends_with(".lib")) {
            files.extend(of(base).map(|i| i.files.clone()).unwrap_or_default());
        }
        if !crate::toolchain::works_with_mingw(&p.env_dir(), base, &files) {
            let port = crate::scan::vcpkg_name(n);
            if !out.iter().any(|(_, q)| *q == port) && !m.vcpkg.iter().any(|(k, _)| *k == port) {
                out.push((n.clone(), port));
            }
        }
    }
    out
}

/// The packages vcpkg's dry run says it will build: (asked for, needed by
/// those).
fn planned(out: &str) -> (Vec<String>, Vec<String>) {
    let (mut asked, mut needed) = (Vec::new(), Vec::new());
    let mut building = false;
    for l in out.lines() {
        if !l.starts_with(' ') {
            building = l.contains("will be built") || l.contains("will be rebuilt");
            continue;
        }
        let t = l.trim_start();
        let (list, t) = match t.strip_prefix("* ") {
            Some(t) => (&mut needed, t),
            None => (&mut asked, t),
        };
        let name = t.split([':', '[']).next().unwrap_or("").to_string();
        // Helpers that only hold CMake scripts.
        if building && !name.is_empty() && !name.starts_with("vcpkg-") {
            list.push(name);
        }
    }
    (asked, needed)
}

pub(crate) fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The registry baseline of a vcpkg manifest project.
fn read_baseline(dir: &Path) -> Option<String> {
    let cfg = std::fs::read_to_string(dir.join("vcpkg-configuration.json")).ok().and_then(|t| parse_json(&t).ok());
    if let Some(b) = cfg.as_ref().and_then(|c| c.get("default-registry")).map(|r| r.s("baseline").to_string()).filter(|b| !b.is_empty()) {
        return Some(b);
    }
    let man = std::fs::read_to_string(dir.join("vcpkg.json")).ok().and_then(|t| parse_json(&t).ok())?;
    Some(man.s("builtin-baseline").to_string()).filter(|b| !b.is_empty())
}

/// Build the `[vcpkg]` libraries of an organic project into
/// .organic/vcpkg/vcpkg_installed/<triplet> (or remove them when the
/// section is empty). The registry baseline is kept in organic.lock, so
/// `organic sync` elsewhere builds the same versions; `update` moves it to
/// the registry's newest commit.
/// Asks before it builds more than the user has `agreed` to.
pub fn vcpkg_sync(ctx: &mut qcore::Ctx, p: &Project, m: &Manifest, update: bool, ask: Ask, agreed: &[String]) -> Result<(), String> {
    vcpkg_steps(ctx, p, m, update, Some((ask, agreed))).map(|_| ())
}

/// What [`vcpkg_sync`] would build: (asked for, needed by those). None if
/// that can't be told yet (no vcpkg, or no compiler).
pub fn vcpkg_plan(ctx: &mut qcore::Ctx, p: &Project, m: &Manifest, update: bool) -> Result<Option<(Vec<String>, Vec<String>)>, String> {
    let family = crate::toolchain::family_from(&p.root, &with_env_bin(p, ctx.env.to_vec())).0;
    let (dir, made) = (p.vcpkg_dir(family), p.root.join(".organic"));
    let new = !dir.exists();
    let r = vcpkg_steps(ctx, p, m, update, None);
    if new {
        let _ = std::fs::remove_dir_all(&dir);
        for d in dir.ancestors().skip(1).take_while(|d| *d != made) {
            let _ = std::fs::remove_dir(d);
        }
    }
    match r {
        Err(e) if !e.contains(NO_PORT) => Ok(None),
        r => r,
    }
}

/// `ask`: None only plans, without a word and without changing anything that
/// is installed.
fn vcpkg_steps(ctx: &mut qcore::Ctx, p: &Project, m: &Manifest, update: bool, ask: Option<(Ask, &[String])>) -> Result<Option<(Vec<String>, Vec<String>)>, String> {
    let family = crate::toolchain::family_from(&p.root, &with_env_bin(p, ctx.env.to_vec())).0;
    let replaced = for_vcpkg(p, m);
    // The other families' builds stay until nothing is to be built at all.
    if m.vcpkg.is_empty() && replaced.is_empty() {
        if ask.is_none() {
            return Ok(Some(Default::default()));
        }
        let mut removed = false;
        for dir in Family::ALL.iter().map(|f| p.vcpkg_dir(*f)).filter(|d| d.exists()) {
            std::fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", qcore::display_path(&dir)))?;
            removed = true;
        }
        if removed {
            let _ = writeln!(ctx.stderr, "organic: removed the libraries built by vcpkg");
        }
        return set_lock_baseline(&p.lock(), None).map(|_| None);
    }
    let mut replaced = if family.mingw() { replaced } else { Vec::new() };
    if !replaced.is_empty() {
        let ports = crate::scan::vcpkg_ports(ctx.env);
        let has = |port: &String| ports.is_empty() || ports.binary_search(port).is_ok();
        for (n, _) in replaced.iter().filter(|(_, port)| ask.is_some() && !has(port)) {
            let _ = writeln!(ctx.stderr, "organic: {n} is C++ made with MSVC, which {} can't link, and vcpkg doesn't have it", family.compiler());
        }
        replaced.retain(|(_, port)| has(port));
    }
    if m.vcpkg.is_empty() && replaced.is_empty() {
        return Ok(Some(Default::default()));
    }
    if family.mingw() && crate::toolchain::builder(family, &with_env_bin(p, ctx.env.to_vec())).is_none() {
        let how = if family == Family::Gnu { ": `organic add gcc gxx` installs one" } else { "" };
        return Err(format!("{} isn't on PATH, and it has to build {}{how}", family.compiler(), m.vcpkg.iter().map(|(n, _)| n).chain(replaced.iter().map(|(n, _)| n)).cloned().collect::<Vec<_>>().join(", ")));
    }
    if !replaced.is_empty() && ask.is_some() {
        let names: Vec<&str> = replaced.iter().map(|(n, _)| n.as_str()).collect();
        let _ = writeln!(ctx.stderr, "organic: conda-forge's {} {} C++ made with MSVC, which {} can't link", names.join(", "), if names.len() == 1 { "is" } else { "are" }, family.compiler());
    }
    let dir = p.vcpkg_dir(family);
    let lock = p.lock();
    let exe = match ask {
        Some(_) => get_vcpkg(ctx)?,
        None => match find_vcpkg(ctx.env) {
            Some(exe) => exe,
            None => return Ok(None),
        },
    };
    let exe_s = exe.to_string_lossy().into_owned();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", qcore::display_path(&dir)))?;
    let cfg = dir.join("vcpkg-configuration.json");
    let man = dir.join("vcpkg.json");
    match (lock_baseline(&lock), update) {
        (Some(b), false) => {
            let c = format!("{{\n  \"default-registry\": {{\n    \"kind\": \"git\",\n    \"baseline\": \"{b}\",\n    \"repository\": \"https://github.com/microsoft/vcpkg\"\n  }}\n}}\n");
            std::fs::write(&cfg, c).map_err(|e| e.to_string())?;
        }
        _ if !cfg.is_file() => {
            // vcpkg's own defaults (for the copy in Visual Studio, the
            // baseline that release was made with).
            let _ = std::fs::remove_file(&man);
            let env = vcpkg_env(ctx, &exe);
            if run_env(ctx, &[exe_s.clone(), "new".into(), "--application".into()], &dir, Some(env)) != 0 {
                return Err("vcpkg new failed".into());
            }
        }
        _ => {}
    }
    let deps: Vec<String> = m.vcpkg.iter().map(|(n, v)| port_json(n, v)).chain(replaced.iter().map(|(_, port)| port_json(port, "*"))).map(|n| format!("    {n}")).collect();
    std::fs::write(&man, format!("{{\n  \"dependencies\": [\n{}\n  ]\n}}\n", deps.join(",\n"))).map_err(|e| e.to_string())?;
    if update {
        let env = vcpkg_env(ctx, &exe);
        if run_env(ctx, &[exe_s.clone(), "x-update-baseline".into()], &dir, Some(env)) != 0 {
            return Err("vcpkg x-update-baseline failed".into());
        }
    }
    let triplet = build_triplet(ctx.env, family, &exe);
    let mut opts = vec!["--triplet".to_string(), triplet.clone()];
    if family.mingw() {
        // vcpkg's helper programs too: there may be no MSVC.
        opts.extend(["--host-triplet".into(), triplet.clone()]);
    }
    // A dry run first: a name vcpkg doesn't know fails before anything is
    // built, with a message about the name rather than vcpkg's plan.
    let root = exe.parent().map(|r| r.to_string_lossy().into_owned()).unwrap_or_default();
    let mut env = with_env_bin(p, vcpkg_env(ctx, &exe));
    if let Some(mut compiler) = crate::toolchain::builder(family, &env) {
        if family == Family::Zig {
            compiler = crate::toolchain::zig_as_gcc(&compiler).map_err(|e| format!("could not set zig up for vcpkg: {e}"))?;
        }
        env = for_builder(env, &compiler);
    }
    let path = env.iter().rev().find(|(k, _)| k == "PATH").map(|(_, v)| format!("PATH={} ", sq(v))).unwrap_or_default();
    let cmd = format!("cd {} && {path}VCPKG_ROOT={} {} install --dry-run --x-wait-for-lock {} 2>&1", sq(&qcore::display_path(&dir)), sq(&root), sq(&exe_s), opts.iter().map(|o| sq(o)).collect::<Vec<_>>().join(" "));
    let (asked, needed) = match dry_run(ctx, &cmd) {
        // vcpkg's newest list has it: the copy in Visual Studio starts with an older one.
        Err(e) if !update && e.contains(NO_PORT) && e.split_once(':').is_some_and(|(port, _)| crate::scan::vcpkg_ports(ctx.env).iter().any(|n| n == port)) => {
            if ask.is_some() {
                let _ = writeln!(ctx.stderr, "organic: {} is newer than the vcpkg release this project uses: moving it to the newest", e.split(':').next().unwrap_or(""));
            }
            let env = vcpkg_env(ctx, &exe);
            if run_env(ctx, &[exe_s.clone(), "x-update-baseline".into()], &dir, Some(env)) != 0 {
                return Err(e);
            }
            dry_run(ctx, &cmd)?
        }
        r => r?,
    };
    let Some((ask, agreed)) = ask else { return Ok(Some((asked, needed))) };
    if asked.iter().chain(&needed).any(|n| !agreed.contains(n)) {
        may_build(ctx, ask, (asked.clone(), needed.clone()))?;
    }
    if !asked.is_empty() || !needed.is_empty() {
        let what = if asked.is_empty() { &needed } else { &asked };
        let _ = writeln!(ctx.stderr, "organic: building {} from source with {} (vcpkg, {triplet})", what.join(", "), family.compiler());
        if !asked.is_empty() && !needed.is_empty() {
            let more = if needed.len() > 8 { format!("{}, ...", needed[..8].join(", ")) } else { needed.join(", ") };
            let _ = writeln!(ctx.stderr, "organic: and {} more they need: {more}", needed.len());
        }
        let _ = writeln!(ctx.stderr, "organic: WARNING: this compiles the libraries on this PC. Small ones take seconds, big ones (Qt, OpenCV,\norganic:          Boost) an hour or more and gigabytes of disk space. vcpkg keeps what it built, so the next\norganic:          time is quick. Ctrl-C stops it.");
    }
    let mut argv = vec![exe_s, "install".into(), "--no-print-usage".into(), "--x-wait-for-lock".into()];
    argv.extend(opts);
    // Builds happen under a short path: compilers and CMake still stop at
    // 260 characters, and vcpkg's own directories in a project use up 150.
    let work = crate::conda::build_root().join(&qcore::hash::hex(&qcore::hash::sha256(qcore::display_path(&dir).to_lowercase().as_bytes()))[..8]);
    argv.push(format!("--x-buildtrees-root={}", qcore::display_path(&work)));
    argv.push("--clean-buildtrees-after-build".into());
    argv.push("--clean-packages-after-build".into());
    if run_env(ctx, &argv, &dir, Some(env)) != 0 {
        return Err(format!("vcpkg install failed; its logs are in {}", qcore::display_path(&work)));
    }
    let _ = std::fs::remove_dir_all(&work);
    // Only if no other project is building.
    let _ = std::fs::remove_dir(crate::conda::build_root());
    if !p.global {
        let _ = std::fs::write(p.root.join(".organic").join(".gitignore"), "# organic's environment: rebuilt from organic.lock by `organic sync`\n*\n");
    }
    set_lock_baseline(&lock, read_baseline(&dir).as_deref()).map(|_| None)
}

pub fn pixi_cmd(ctx: &mut qcore::Ctx, p: &Project, action: &str, names: &[String]) -> Result<(), String> {
    let mut argv = vec!["pixi".to_string()];
    match action {
        "add" => argv.push("add".into()),
        "remove" => argv.push("remove".into()),
        "update" => argv.push("update".into()),
        _ => argv.push("install".into()),
    }
    argv.extend(names.iter().cloned());
    match run(ctx, &argv, &p.root) {
        0 => Ok(()),
        127 => Err("this is a pixi project but pixi is not installed (see https://pixi.sh)".into()),
        st => Err(format!("pixi exited with status {st}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_for_vcpkg() {
        let t = std::env::temp_dir().join(format!("organic-tools-{}", std::process::id()));
        let dir = |d: &str, exe: &str| {
            let d = t.join(d);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(exe), "").unwrap();
            d.to_string_lossy().into_owned()
        };
        let (msys, git) = (dir("msys/bin", "git.exe"), dir("Git/cmd", "git.exe"));
        let (store, own) = (dir("WindowsApps", "pwsh.exe"), dir("PowerShell/7", "pwsh.exe"));
        let found = |p: &[&String]| vcpkg_tools(&p.iter().map(|d| format!("{d}\\")).collect::<Vec<_>>());
        let slash = |d: &String| d.replace('\\', "/");
        assert_eq!(found(&[&msys, &store, &git, &own]), [slash(&git), slash(&own)]);
        assert_eq!(found(&[&msys, &store]), [slash(&store)]);
        assert!(found(&[&msys]).is_empty());
        std::fs::remove_dir_all(&t).unwrap();
    }

    /// A lock file can name any server; only conda-forge's packages need no
    /// question.
    #[test]
    fn packages_from_elsewhere() {
        let root = std::env::temp_dir().join(format!("organic-elsewhere-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let p = Project { root: root.clone(), backend: Backend::Conda, global: false };
        std::fs::write(root.join(MANIFEST), "[dependencies]\nzlib = \"*\"\n").unwrap();
        let m = Manifest::read(&root.join(MANIFEST));
        assert!(from_elsewhere(&p, &m).is_empty());
        let pin = |name: &str, url: &str| Pin { name: name.into(), version: "1".into(), build: "0".into(), url: url.into(), sha256: "00".into(), size: 1 };
        let pins = [pin("zlib", "https://conda.anaconda.org/conda-forge/win-64/zlib-1-0.conda"), pin("git", "https://e.org/ch/win-64/git-1-0.conda"), pin("ls", "https://conda.anaconda.org/conda-forge.e.org/win-64/ls-1-0.conda")];
        write_lock(&p.lock(), &m.hash(), &pins).unwrap();
        let want = [("https://e.org/ch".to_string(), vec!["git".to_string()]), ("https://conda.anaconda.org/conda-forge.e.org".to_string(), vec!["ls".to_string()])];
        let mut got = from_elsewhere(&p, &m);
        got.sort_by_key(|(_, n)| n.clone());
        assert_eq!(got, want);
        // With another list of dependencies the lock doesn't count.
        write_lock(&p.lock(), "other", &pins).unwrap();
        assert!(from_elsewhere(&p, &m).is_empty());
        // Nor a baseline that is no commit.
        std::fs::write(p.lock(), "# vcpkg baseline: x\", \"repository\": \"https://e.org/r\n").unwrap();
        assert_eq!(lock_baseline(&p.lock()), None);
        assert!(is_name("libstdc++") && is_name("_openmp_mutex") && !is_name("..") && !is_name("a\\b") && !is_name("-x") && !is_name("a\"b") && !is_name(""));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn optional_parts_of_a_port() {
        assert_eq!(with_features("portaudio[asio]"), Some(("portaudio", "[asio]")));
        assert_eq!(with_features("ffmpeg[x264,opus]"), Some(("ffmpeg", "[x264,opus]")));
        for n in ["portaudio", "a[]", "a[b,]", "numpy[version='>=1']", "a[b\"]", "[a]", "a[b]c"] {
            assert_eq!(with_features(n), None, "{n}");
        }
        assert_eq!(port_json("ffmpeg", "[x264,opus]"), r#"{ "name": "ffmpeg", "features": ["x264", "opus"] }"#);
        assert_eq!((port_json("zlib", "*"), port_json("zlib", "[\"]")), ("\"zlib\"".to_string(), "\"zlib\"".to_string()));
    }

    #[test]
    fn vcpkg_section() {
        let mut m = Manifest::read(Path::new("does-not-exist"));
        m.set("zlib", "*");
        m.set_in(VCPKG, "fdk-aac", "*");
        assert!(m.text.contains("[dependencies]\nzlib = \"*\"") && m.text.contains("[vcpkg]\nfdk-aac = \"*\""), "{}", m.text);
        // Moving a library between sections.
        m.set("fdk-aac", ">=2");
        assert!(m.vcpkg.is_empty() && m.deps.iter().any(|(k, v)| k == "fdk-aac" && v == ">=2"));
        m.set_in(VCPKG, "fdk-aac", "*");
        assert!(m.deps.iter().all(|(k, _)| k != "fdk-aac") && m.vcpkg.len() == 1);
        // Read back what was written.
        let dir = std::env::temp_dir().join(format!("organic-manifest-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(MANIFEST);
        m.write(&path).unwrap();
        let r = Manifest::read(&path);
        assert_eq!((r.deps.len(), r.vcpkg.len()), (1, 1));
        let mut r = r;
        assert!(r.remove("fdk-aac") && !r.remove("fdk-aac") && r.vcpkg.is_empty());
        // The baseline line survives a rewrite of the lock.
        let lock = dir.join(LOCK);
        set_lock_baseline(&lock, Some("0123456789abcdef0123456789abcdef01234567")).unwrap();
        write_lock(&lock, "h", &[]).unwrap();
        assert_eq!(lock_baseline(&lock).as_deref(), Some("0123456789abcdef0123456789abcdef01234567"));
        set_lock_baseline(&lock, None).unwrap();
        assert_eq!(lock_baseline(&lock), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
