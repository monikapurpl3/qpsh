//! conda-forge support: version ordering and match specs (conda
//! semantics), package records from sharded repodata (CEP-16), and a
//! backtracking solver.

use crate::net;
use crate::value::{parse_msgpack, Value};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

// ------------------------------------------------------------ versions

#[derive(Clone, Debug, PartialEq, Eq)]
enum Comp {
    Str(String),
    Num(u64),
    /// `post`: newer than any number.
    Inf,
}

impl Comp {
    fn cmp(&self, o: &Comp) -> Ordering {
        use Comp::*;
        match (self, o) {
            (Num(a), Num(b)) => a.cmp(b),
            (Str(a), Str(b)) => a.cmp(b),
            (Inf, Inf) => Ordering::Equal,
            (Inf, _) => Ordering::Greater,
            (_, Inf) => Ordering::Less,
            (Str(_), Num(_)) => Ordering::Less,
            (Num(_), Str(_)) => Ordering::Greater,
        }
    }
}

/// conda's VersionOrder.
#[derive(Clone, Debug)]
pub struct Version {
    pub raw: String,
    parts: Vec<Vec<Comp>>, // parts[0] = [epoch]
    local: Vec<Vec<Comp>>,
}

fn split_components(s: &str) -> Vec<Vec<Comp>> {
    let mut trailing_us = false;
    let mut s = s.to_string();
    if s.ends_with('_') {
        trailing_us = true;
        s.pop();
    }
    let mut out: Vec<Vec<Comp>> = Vec::new();
    for c in s.split(['.', '_']) {
        let mut comp: Vec<Comp> = Vec::new();
        let b: Vec<char> = c.chars().collect();
        let mut i = 0;
        while i < b.len() {
            let st = i;
            if b[i].is_ascii_digit() {
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                let t: String = b[st..i].iter().collect();
                comp.push(Comp::Num(t.parse().unwrap_or(u64::MAX)));
            } else if b[i] == '*' {
                while i < b.len() && b[i] == '*' {
                    i += 1;
                }
                comp.push(Comp::Str("*".into()));
            } else {
                while i < b.len() && !b[i].is_ascii_digit() && b[i] != '*' {
                    i += 1;
                }
                let t: String = b[st..i].iter().collect();
                comp.push(match t.as_str() {
                    "post" => Comp::Inf,
                    "dev" => Comp::Str("DEV".into()),
                    _ => Comp::Str(t),
                });
            }
        }
        if comp.is_empty() {
            comp.push(Comp::Num(0));
        }
        if matches!(comp[0], Comp::Str(_) | Comp::Inf) {
            comp.insert(0, Comp::Num(0));
        }
        out.push(comp);
    }
    if trailing_us {
        if let Some(l) = out.last_mut() {
            l.push(Comp::Str("_".into()));
        }
    }
    out
}

impl Version {
    pub fn parse(raw: &str) -> Version {
        let s = raw.trim().to_lowercase().replace('-', "_");
        let (epoch, rest) = match s.split_once('!') {
            Some((e, r)) => (e.parse().unwrap_or(0), r.to_string()),
            None => (0u64, s.clone()),
        };
        let (main, local) = match rest.split_once('+') {
            Some((m, l)) => (m.to_string(), split_components(l)),
            None => (rest, Vec::new()),
        };
        let mut parts = vec![vec![Comp::Num(epoch)]];
        parts.extend(split_components(&main));
        Version { raw: raw.to_string(), parts, local }
    }

    fn cmp_lists(a: &[Vec<Comp>], b: &[Vec<Comp>]) -> Ordering {
        let fill = vec![Comp::Num(0)];
        for i in 0..a.len().max(b.len()) {
            let x = a.get(i).unwrap_or(&fill);
            let y = b.get(i).unwrap_or(&fill);
            for j in 0..x.len().max(y.len()) {
                let c = x.get(j).unwrap_or(&Comp::Num(0)).cmp(y.get(j).unwrap_or(&Comp::Num(0)));
                if c != Ordering::Equal {
                    return c;
                }
            }
        }
        Ordering::Equal
    }

    pub fn cmp(&self, o: &Version) -> Ordering {
        Version::cmp_lists(&self.parts, &o.parts).then_with(|| Version::cmp_lists(&self.local, &o.local))
    }

    /// conda's `startswith`: all of `p`'s components match, the last one
    /// as a prefix.
    fn starts_with(&self, p: &Version) -> bool {
        let n = p.parts.len();
        let zero = vec![Comp::Num(0)];
        for i in 0..n {
            let x = self.parts.get(i).unwrap_or(&zero);
            let y = &p.parts[i];
            if i + 1 < n {
                if Version::cmp_lists(std::slice::from_ref(x), std::slice::from_ref(y)) != Ordering::Equal {
                    return false;
                }
            } else {
                for (j, c) in y.iter().enumerate() {
                    if matches!(c, Comp::Str(s) if s == "*") {
                        return true;
                    }
                    match x.get(j) {
                        Some(xc) if xc.cmp(c) == Ordering::Equal => {}
                        // "1.2" matches prefix "1.2.0"
                        None if *c == Comp::Num(0) => {}
                        _ => return false,
                    }
                }
            }
        }
        true
    }
}

// ------------------------------------------------------------ specs

#[derive(Clone, Debug)]
enum Atom {
    Any,
    Cmp(Ordering, bool, Version), // (ordering wanted, or-equal, version)
    Eq(Version),
    Ne(Version),
    Prefix(Version),
    NotPrefix(Version),
}

impl Atom {
    fn ok(&self, v: &Version) -> bool {
        match self {
            Atom::Any => true,
            Atom::Cmp(o, eq, x) => {
                let c = v.cmp(x);
                c == *o || (*eq && c == Ordering::Equal)
            }
            Atom::Eq(x) => v.cmp(x) == Ordering::Equal,
            Atom::Ne(x) => v.cmp(x) != Ordering::Equal,
            Atom::Prefix(x) => v.starts_with(x),
            Atom::NotPrefix(x) => !v.starts_with(x),
        }
    }
}

/// OR of ANDs.
#[derive(Clone, Debug)]
pub struct VersionSpec(Vec<Vec<Atom>>);

impl VersionSpec {
    pub fn any() -> VersionSpec {
        VersionSpec(vec![vec![Atom::Any]])
    }

    /// `bare_exact`: whether a bare version ("1.2") means ==1.2 (as with a
    /// build string) or 1.2.* (fuzzy).
    pub fn parse(s: &str, bare_exact: bool) -> VersionSpec {
        let s = s.trim();
        if s.is_empty() || s == "*" {
            return VersionSpec::any();
        }
        let atoms = |a: &str| -> Vec<Atom> {
            let a = a.trim();
            let strip_star = |v: &str| v.trim_end_matches('*').trim_end_matches('.').to_string();
            let (op, v) = ["~=", ">=", "<=", "==", "!=", ">", "<", "="].iter().find_map(|op| a.strip_prefix(op).map(|r| (*op, r.trim()))).unwrap_or(("", a));
            let wild = v.ends_with('*');
            if v.is_empty() || v == "*" {
                return vec![Atom::Any];
            }
            let one = match op {
                ">=" => Atom::Cmp(Ordering::Greater, true, Version::parse(&strip_star(v))),
                "<=" => Atom::Cmp(Ordering::Less, true, Version::parse(&strip_star(v))),
                ">" => Atom::Cmp(Ordering::Greater, false, Version::parse(&strip_star(v))),
                "<" => Atom::Cmp(Ordering::Less, false, Version::parse(&strip_star(v))),
                "==" if wild => Atom::Prefix(Version::parse(&strip_star(v))),
                "==" => Atom::Eq(Version::parse(v)),
                "!=" if wild => Atom::NotPrefix(Version::parse(&strip_star(v))),
                "!=" => Atom::Ne(Version::parse(v)),
                "~=" => {
                    // ~=1.2.3 is >=1.2.3 and 1.2.*
                    let pre = v.rsplit_once('.').map(|(p, _)| p).unwrap_or(v);
                    return vec![Atom::Cmp(Ordering::Greater, true, Version::parse(v)), Atom::Prefix(Version::parse(pre))];
                }
                "=" => Atom::Prefix(Version::parse(&strip_star(v))),
                _ if wild => Atom::Prefix(Version::parse(&strip_star(v))),
                _ if bare_exact => Atom::Eq(Version::parse(v)),
                _ => Atom::Prefix(Version::parse(v)),
            };
            vec![one]
        };
        VersionSpec(s.split('|').map(|alt| alt.split(',').flat_map(atoms).collect()).collect())
    }

    pub fn ok(&self, v: &Version) -> bool {
        self.0.iter().any(|and| and.iter().all(|a| a.ok(v)))
    }

    pub fn is_any(&self) -> bool {
        self.0.iter().any(|and| and.iter().all(|a| matches!(a, Atom::Any)))
    }
}

#[derive(Clone, Debug)]
pub struct MatchSpec {
    pub name: String,
    pub version: VersionSpec,
    pub version_text: String,
    pub build: Option<String>,
    pub build_number: Option<u64>,
    pub text: String,
}

fn glob(pat: &str, s: &str) -> bool {
    qcore::fnmatch(pat, s, qcore::FnmatchFlags::default())
}

impl MatchSpec {
    pub fn parse(spec: &str) -> MatchSpec {
        let text = spec.trim().to_string();
        let mut s = text.clone();
        if let Some(i) = s.find("::") {
            s = s[i + 2..].to_string();
        }
        let (mut version_text, mut build, mut build_number) = (String::new(), None, None);
        // name[version='>=1',build=*_0]
        if let (Some(a), Some(b)) = (s.find('['), s.rfind(']')) {
            if a < b {
                for kv in s[a + 1..b].split(',') {
                    if let Some((k, v)) = kv.split_once('=') {
                        let v = v.trim().trim_matches(['"', '\'']).to_string();
                        match k.trim() {
                            "version" => version_text = v,
                            "build" => build = Some(v),
                            "build_number" => build_number = v.parse().ok(),
                            _ => {}
                        }
                    }
                }
                s = format!("{}{}", &s[..a], &s[b + 1..]);
            }
        }
        let toks: Vec<&str> = s.split_whitespace().collect();
        let mut name = toks.first().copied().unwrap_or("").to_string();
        if toks.len() >= 2 {
            version_text = toks[1].to_string();
        }
        if toks.len() >= 3 {
            build = Some(toks[2].to_string());
        }
        // name>=1.2 / name=1.2=build / name==1.2
        if let Some(i) = name.find(['<', '>', '=', '!', '~']) {
            let rest = name[i..].to_string();
            name.truncate(i);
            let single_eq = rest.starts_with('=') && !rest.starts_with("==");
            if single_eq && rest[1..].contains('=') {
                let r = &rest[1..];
                let (v, b) = r.split_once('=').unwrap();
                version_text = format!("={v}");
                build = Some(b.to_string());
            } else {
                version_text = rest;
            }
        }
        let bare_exact = build.is_some();
        let version = VersionSpec::parse(&version_text, bare_exact);
        MatchSpec { name: name.to_lowercase(), version, version_text, build, build_number, text }
    }

    pub fn matches(&self, r: &Record) -> bool {
        if r.name != self.name {
            return false;
        }
        if let Some(b) = &self.build {
            if b != "*" && !glob(b, &r.build) {
                return false;
            }
        }
        if let Some(n) = self.build_number {
            if n != r.build_number {
                return false;
            }
        }
        self.version.ok(&r.vo)
    }
}

// ------------------------------------------------------------ records

#[derive(Clone, Debug)]
pub struct Record {
    pub name: String,
    pub version: String,
    pub vo: Version,
    pub build: String,
    pub build_number: u64,
    pub depends: Vec<String>,
    pub constrains: Vec<String>,
    pub track_features: bool,
    pub subdir: String,
    pub filename: String,
    pub url: String,
    pub sha256: String,
    pub md5: String,
    pub size: u64,
    pub timestamp: u64,
    pub noarch: String,
    pub license: String,
    /// `depends` / `constrains`, parsed once.
    pub dep_specs: Arc<Vec<MatchSpec>>,
    pub con_specs: Arc<Vec<MatchSpec>>,
}

impl Record {
    pub fn stem(&self) -> &str {
        self.filename.strip_suffix(".conda").or_else(|| self.filename.strip_suffix(".tar.bz2")).unwrap_or(&self.filename)
    }

    fn from_value(filename: &str, v: &Value, base_url: &str, subdir: &str) -> Record {
        let hexf = |k: &str| match v.get(k) {
            Some(Value::Bin(b)) => net::hex(b),
            Some(Value::Str(s)) => s.clone(),
            _ => String::new(),
        };
        let version = v.s("version").to_string();
        let depends = v.get("depends").map(|x| x.strs()).unwrap_or_default();
        let constrains = v.get("constrains").map(|x| x.strs()).unwrap_or_default();
        let noarch = match v.get("noarch") {
            Some(Value::Str(s)) => s.clone(),
            Some(Value::Bool(true)) => "generic".into(),
            _ => String::new(),
        };
        Record {
            name: v.s("name").to_string(),
            vo: Version::parse(&version),
            version,
            build: v.s("build").to_string(),
            build_number: v.get("build_number").and_then(|x| x.int()).unwrap_or(0) as u64,
            dep_specs: Arc::new(depends.iter().map(|d| MatchSpec::parse(d)).collect()),
            con_specs: Arc::new(constrains.iter().map(|d| MatchSpec::parse(d)).collect()),
            depends,
            constrains,
            track_features: !v.s("track_features").trim().is_empty(),
            subdir: if v.s("subdir").is_empty() { subdir.to_string() } else { v.s("subdir").to_string() },
            filename: filename.to_string(),
            url: format!("{}/{}", base_url.trim_end_matches('/'), filename),
            sha256: hexf("sha256"),
            md5: hexf("md5"),
            size: v.get("size").and_then(|x| x.int()).unwrap_or(0) as u64,
            timestamp: v.get("timestamp").and_then(|x| x.int()).unwrap_or(0) as u64,
            noarch,
            license: v.s("license").to_string(),
        }
    }

    fn virtual_pkg(name: &str, version: &str, build: &str) -> Record {
        Record {
            name: name.into(),
            version: version.into(),
            vo: Version::parse(version),
            build: build.into(),
            build_number: 0,
            depends: vec![],
            constrains: vec![],
            track_features: false,
            subdir: String::new(),
            filename: String::new(),
            url: String::new(),
            sha256: String::new(),
            md5: String::new(),
            size: 0,
            timestamp: 0,
            noarch: String::new(),
            license: String::new(),
            dep_specs: Arc::new(Vec::new()),
            con_specs: Arc::new(Vec::new()),
        }
    }

    /// Preference: no track_features, newest version, build number, time.
    fn better(&self, o: &Record) -> Ordering {
        o.track_features
            .cmp(&self.track_features)
            .then_with(|| self.vo.cmp(&o.vo))
            .then_with(|| self.build_number.cmp(&o.build_number))
            .then_with(|| self.timestamp.cmp(&o.timestamp))
    }
}

/// Virtual packages of this machine (`CONDA_OVERRIDE_*` as in conda).
pub fn virtual_packages(env: &[(String, String)]) -> Vec<Record> {
    let get = |k: &str| env.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone());
    let mut v = vec![Record::virtual_pkg("__win", &get("CONDA_OVERRIDE_WIN").unwrap_or_else(|| "10.0".into()), "0")];
    v.push(Record::virtual_pkg("__archspec", "1", "x86_64"));
    if let Some(c) = get("CONDA_OVERRIDE_CUDA").filter(|c| !c.is_empty()) {
        v.push(Record::virtual_pkg("__cuda", &c, "0"));
    }
    v
}

// ------------------------------------------------------------ channel

pub struct Channel {
    pub base: String,
    pub subdirs: Vec<String>,
    cache: PathBuf,
    refresh: bool,
    index: Mutex<HashMap<String, Arc<HashMap<String, [u8; 32]>>>>,
    records: Mutex<HashMap<String, Arc<Vec<Record>>>>,
}

/// What the user should know, for whoever has their stderr. (The process's
/// own isn't: qpsh runs organic in shells whose stderr is redirected.)
static WARNINGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub(crate) fn warn(s: String) {
    let mut w = WARNINGS.lock().unwrap_or_else(|e| e.into_inner());
    if !w.contains(&s) {
        w.push(s);
    }
}

pub fn take_warnings() -> Vec<String> {
    std::mem::take(&mut *WARNINGS.lock().unwrap_or_else(|e| e.into_inner()))
}

static HOME: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Take ORGANIC_HOME from the caller's environment (qpsh's variables are
/// not the process environment).
pub fn set_home_from_env(env: &[(String, String)]) {
    let v = env.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case("ORGANIC_HOME")).map(|(_, v)| v.clone()).filter(|v| !v.is_empty());
    *HOME.lock().unwrap_or_else(|e| e.into_inner()) = v.map(PathBuf::from);
}

/// organic's own directory: ORGANIC_HOME, else %USERPROFILE%\.qpsh\organic.
pub fn cache_root() -> PathBuf {
    if let Some(h) = HOME.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return h;
    }
    if let Some(h) = std::env::var_os("ORGANIC_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(h);
    }
    // Tests keep their hands off the folder of whoever runs them.
    if cfg!(test) {
        return std::env::temp_dir().join(format!("organic-unit-tests-{}", std::process::id()));
    }
    static DEFAULT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DEFAULT.get_or_init(crate::home::find).clone()
}

/// Where libraries are built: next to organic's own directory if that was
/// chosen, else %USERPROFILE%\.qpsh\b, which is short: paths in a build can
/// get too long for some compilers.
pub fn build_root() -> PathBuf {
    let chosen = HOME.lock().unwrap_or_else(|e| e.into_inner()).is_some() || std::env::var_os("ORGANIC_HOME").is_some_and(|v| !v.is_empty());
    match std::env::var_os("USERPROFILE").filter(|v| !v.is_empty() && !chosen) {
        Some(home) => PathBuf::from(home).join(".qpsh").join("b"),
        None => cache_root().join("b"),
    }
}

/// The address of a channel, which may be given by its name on anaconda.org.
pub fn base_of(channel: &str) -> String {
    if channel.contains("://") { channel.trim_end_matches('/').to_string() } else { format!("https://conda.anaconda.org/{channel}") }
}

impl Channel {
    pub fn new(base: &str, refresh: bool) -> Channel {
        let base = base_of(base);
        let key = net::hex(&net::sha256(base.as_bytes())[..6]);
        Channel {
            cache: cache_root().join("repodata").join(key),
            base,
            subdirs: vec!["win-64".into(), "noarch".into()],
            refresh,
            index: Mutex::new(HashMap::new()),
            records: Mutex::new(HashMap::new()),
        }
    }

    /// name -> shard hash, from `repodata_shards.msgpack.zst` (cached an
    /// hour; revalidated with its ETag).
    pub fn index(&self, subdir: &str) -> Result<Arc<HashMap<String, [u8; 32]>>, String> {
        if let Some(i) = self.index.lock().unwrap().get(subdir) {
            return Ok(i.clone());
        }
        let dir = self.cache.join(subdir);
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("repodata_shards.msgpack.zst");
        let etag_file = dir.join("repodata_shards.etag");
        let fresh = std::fs::metadata(&file).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() < 3600);
        let mut data = std::fs::read(&file).ok();
        if data.is_none() || !fresh || self.refresh {
            let etag = std::fs::read_to_string(&etag_file).ok();
            let url = format!("{}/{subdir}/repodata_shards.msgpack.zst", self.base);
            if url.starts_with("http://") && self.subdirs.first().is_some_and(|s| s == subdir) {
                warn(format!("{} isn't encrypted: anyone on the way can change its packages and their hashes", self.base));
            }
            match net::get(&url, if data.is_some() { etag.as_deref() } else { None }, &mut |_, _| {}) {
                Ok(r) if r.status == 304 => {
                    let _ = std::fs::write(&file, data.as_deref().unwrap_or_default()); // touch
                }
                Ok(r) if r.status == 200 => {
                    let _ = std::fs::write(&file, &r.body);
                    if let Some(e) = r.etag {
                        let _ = std::fs::write(&etag_file, e);
                    }
                    data = Some(r.body);
                }
                Ok(r) if data.is_some() => warn(format!("HTTP {} refreshing {url}; using the cached index", r.status)),
                Ok(r) => return Err(format!("HTTP {} for {url}", r.status)),
                Err(e) if data.is_some() => warn(format!("{e}; using the cached index")),
                Err(e) => return Err(e),
            }
        }
        let raw = crate::zstd::decompress(&data.unwrap_or_default())?;
        let v = parse_msgpack(&raw)?;
        let mut map = HashMap::new();
        for (name, h) in v.get("shards").map(|s| s.obj()).unwrap_or(&[]) {
            if let Some(b) = h.bin() {
                if b.len() == 32 {
                    let mut a = [0u8; 32];
                    a.copy_from_slice(b);
                    map.insert(name.clone(), a);
                }
            }
        }
        let map = Arc::new(map);
        self.index.lock().unwrap().insert(subdir.to_string(), map.clone());
        Ok(map)
    }

    /// All packages named `name` (win-64 and noarch), newest first.
    pub fn records(&self, name: &str) -> Result<Arc<Vec<Record>>, String> {
        if let Some(r) = self.records.lock().unwrap().get(name) {
            return Ok(r.clone());
        }
        let mut all: Vec<Record> = Vec::new();
        for sd in &self.subdirs {
            let idx = self.index(sd)?;
            let Some(h) = idx.get(name) else { continue };
            let hexh = net::hex(h);
            let file = self.cache.join("shards").join(format!("{hexh}.msgpack.zst"));
            let data = match std::fs::read(&file) {
                Ok(d) if net::sha256(&d) == *h => d,
                _ => {
                    let d = net::fetch(&format!("{}/{sd}/{hexh}.msgpack.zst", self.base))?;
                    if net::sha256(&d) != *h {
                        return Err(format!("shard for {name} does not match its hash"));
                    }
                    let _ = std::fs::create_dir_all(file.parent().unwrap());
                    let _ = std::fs::write(&file, &d);
                    d
                }
            };
            let v = parse_msgpack(&crate::zstd::decompress(&data)?)?;
            let removed: HashSet<String> = v.get("removed").map(|x| x.strs()).unwrap_or_default().into_iter().collect();
            let base = format!("{}/{sd}", self.base);
            let mut by_stem: HashMap<String, Record> = HashMap::new();
            for sect in ["packages", "packages.conda"] {
                for (fname, rec) in v.get(sect).map(|s| s.obj()).unwrap_or(&[]) {
                    if removed.contains(fname) {
                        continue;
                    }
                    let r = Record::from_value(fname, rec, &base, sd);
                    // .conda replaces the .tar.bz2 of the same build.
                    by_stem.insert(r.stem().to_string(), r);
                }
            }
            all.extend(by_stem.into_values());
        }
        all.sort_by(|a, b| b.better(a));
        let all = Arc::new(all);
        self.records.lock().unwrap().insert(name.to_string(), all.clone());
        Ok(all)
    }

    /// Fetch shards for `names` (and the newest dependencies) in parallel.
    pub fn prefetch(&self, names: &[String]) {
        let mut todo: Vec<String> = names.to_vec();
        let mut seen: HashSet<String> = HashSet::new();
        for _round in 0..6 {
            todo.retain(|n| !n.starts_with("__") && seen.insert(n.clone()));
            if todo.is_empty() {
                break;
            }
            let next: Mutex<Vec<String>> = Mutex::new(Vec::new());
            let work = Mutex::new(std::mem::take(&mut todo));
            std::thread::scope(|s| {
                for _ in 0..8 {
                    s.spawn(|| loop {
                        let Some(n) = work.lock().unwrap().pop() else { break };
                        if let Ok(rs) = self.records(&n) {
                            if let Some(newest) = rs.first() {
                                let mut nx = next.lock().unwrap();
                                for d in &newest.depends {
                                    nx.push(MatchSpec::parse(d).name);
                                }
                            }
                        }
                    });
                }
            });
            todo = next.into_inner().unwrap();
        }
    }

    pub fn all_names(&self) -> Result<Vec<String>, String> {
        let mut v: Vec<String> = Vec::new();
        for sd in &self.subdirs {
            v.extend(self.index(sd)?.keys().cloned());
        }
        v.sort();
        v.dedup();
        Ok(v)
    }
}

// ------------------------------------------------------------ solver

pub struct Solver<'a> {
    chan: &'a Channel,
    virtuals: Vec<Record>,
    /// Records to keep if they still fit (installed / locked).
    prefer: HashMap<String, String>,
    /// Decide this package before all others.
    first: Option<String>,
    steps: usize,
    max_steps: usize,
    deadline: std::time::Instant,
    failure: Option<String>,
    /// Packages that need Python only when Python itself was asked for.
    allow_python: bool,
}

/// Requirements on a name: (spec, the package that asked; "" = requested).
struct State {
    assigned: BTreeMap<String, Record>,
    reqs: HashMap<String, Vec<(MatchSpec, String)>>,
    cons: HashMap<String, Vec<(MatchSpec, String)>>,
}

enum Outcome {
    Solved,
    /// The chosen packages whose choices caused the dead end
    /// (conflict-directed backjumping).
    Conflict(HashSet<String>),
    GaveUp,
}

impl<'a> Solver<'a> {
    pub fn new(chan: &'a Channel, env: &[(String, String)]) -> Solver<'a> {
        Solver {
            chan,
            virtuals: virtual_packages(env),
            prefer: HashMap::new(),
            first: None,
            steps: 0,
            max_steps: 500_000,
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(60),
            failure: None,
            allow_python: false,
        }
    }

    /// Python packages belong to pip/uv; a library that needs Python is
    /// only used when Python itself is requested.
    fn usable(&self, r: &Record) -> bool {
        r.noarch != "python" && (self.allow_python || r.name == "python" || !r.dep_specs.iter().any(|d| d.name == "python" || d.name == "python_abi"))
    }

    /// Prefer these exact packages (name -> filename) when they fit.
    pub fn prefer(&mut self, keep: HashMap<String, String>) {
        self.prefer = keep;
    }

    /// The newest packages that fit together. The search takes the newest
    /// of whatever it decides first, so one library can end up years old
    /// because another is at its very latest (fmt 12.2 leaves only spdlog
    /// 1.10 from 2022; with fmt 12.1 it is the current one). So when a
    /// requested library isn't at its newest, try deciding it first and
    /// keep what is less behind overall.
    pub fn solve(&mut self, specs: &[MatchSpec]) -> Result<Vec<Record>, String> {
        let mut best = self.solve_once(specs)?;
        let mut behind = self.behind(specs, &best)?;
        let mut late: Vec<(String, usize)> = behind.iter().filter(|(_, n)| *n > 0).cloned().collect();
        late.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        let total = |v: &[(String, usize)]| v.iter().map(|(_, n)| n).sum::<usize>();
        for (name, _) in late.into_iter().take(4) {
            self.first = Some(name);
            if let Ok(sol) = self.solve_once(specs) {
                let b = self.behind(specs, &sol)?;
                if total(&b) < total(&behind) {
                    (best, behind) = (sol, b);
                }
            }
        }
        self.first = None;
        Ok(best)
    }

    /// For each requested package, how many newer versions the request
    /// allows. (Those kept as they were are where they should be.)
    fn behind(&self, specs: &[MatchSpec], sol: &[Record]) -> Result<Vec<(String, usize)>, String> {
        let mut v: Vec<(String, usize)> = Vec::new();
        for r in sol {
            if v.iter().any(|(n, _)| *n == r.name) || !specs.iter().any(|s| s.name == r.name) {
                continue;
            }
            let mut newer: Vec<&Version> = Vec::new();
            if self.prefer.get(&r.name) != Some(&r.filename) {
                let all = self.chan.records(&r.name)?;
                for x in all.iter().filter(|x| x.vo.cmp(&r.vo) == Ordering::Greater && self.usable(x) && specs.iter().all(|s| s.name != x.name || s.matches(x))) {
                    if !newer.iter().any(|n| n.cmp(&x.vo) == Ordering::Equal) {
                        newer.push(&x.vo);
                    }
                }
                v.push((r.name.clone(), newer.len()));
            }
        }
        Ok(v)
    }

    fn solve_once(&mut self, specs: &[MatchSpec]) -> Result<Vec<Record>, String> {
        let names: Vec<String> = specs.iter().map(|s| s.name.clone()).collect();
        self.allow_python = names.iter().any(|n| n == "python");
        self.chan.prefetch(&names);
        self.deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        self.steps = 0;
        let mut st = State { assigned: BTreeMap::new(), reqs: HashMap::new(), cons: HashMap::new() };
        for v in &self.virtuals {
            st.assigned.insert(v.name.clone(), v.clone());
        }
        for s in specs {
            if s.name.starts_with("__") {
                match st.assigned.get(&s.name) {
                    Some(r) if s.matches(r) => continue,
                    _ => return Err(format!("this machine does not provide {}", s.text)),
                }
            }
            st.reqs.entry(s.name.clone()).or_default().push((s.clone(), String::new()));
        }
        match self.search(&mut st)? {
            Outcome::Solved => Ok(st.assigned.into_values().filter(|r| !r.name.starts_with("__")).collect()),
            Outcome::GaveUp => Err("the solver gave up (too many combinations); pin some versions to narrow it down".into()),
            Outcome::Conflict(_) => Err(self.failure.clone().unwrap_or_else(|| "no solution".into())),
        }
    }

    fn viable(&self, st: &State, name: &str) -> Result<Vec<Record>, String> {
        let all = self.chan.records(name)?;
        let reqs = st.reqs.get(name).map(|v| v.as_slice()).unwrap_or(&[]);
        let cons = st.cons.get(name).map(|v| v.as_slice()).unwrap_or(&[]);
        // Python-only packages are pip's business, not ours.
        let mut v: Vec<Record> = all.iter().filter(|r| self.usable(r) && reqs.iter().all(|(s, _)| s.matches(r)) && cons.iter().all(|(s, _)| s.matches(r))).cloned().collect();
        if let Some(keep) = self.prefer.get(name) {
            if let Some(i) = v.iter().position(|r| &r.filename == keep) {
                let r = v.remove(i);
                v.insert(0, r);
            }
        }
        Ok(v)
    }

    fn requirers(st: &State, name: &str) -> HashSet<String> {
        st.reqs.get(name).into_iter().flatten().chain(st.cons.get(name).into_iter().flatten()).map(|(_, by)| by.clone()).filter(|b| !b.is_empty()).collect()
    }

    fn explain(&self, st: &State, name: &str) -> String {
        let label = |by: &str| match st.assigned.get(by) {
            Some(r) => format!("{}-{}", r.name, r.version),
            None if by.is_empty() => "your request".to_string(),
            None => by.to_string(),
        };
        let why: Vec<String> = st.reqs.get(name).into_iter().flatten().chain(st.cons.get(name).into_iter().flatten()).map(|(s, by)| format!("{} (from {})", s.text, label(by))).collect();
        match self.chan.records(name) {
            Ok(r) if r.is_empty() => format!("no package named '{name}' on the channel (needed: {}); try `organic search {name}`", why.join(", ")),
            Ok(r) if r.iter().all(|x| !self.usable(x)) => format!("{name} is a Python package: `uvx {name}` runs it without installing it (`organic add uv` if you have no uv); add `python` too if you mean to embed Python (needed: {})", why.join(", ")),
            Ok(r) => {
                let mut vs: Vec<String> = Vec::new();
                for x in r.iter() {
                    if !vs.contains(&x.version) {
                        vs.push(x.version.clone());
                    }
                }
                vs.truncate(8);
                format!("cannot satisfy {}\n  available {name}: {}", why.join(" and "), vs.join(", "))
            }
            Err(e) => e,
        }
    }

    fn search(&mut self, st: &mut State) -> Result<Outcome, String> {
        self.steps += 1;
        if self.steps >= self.max_steps || std::time::Instant::now() > self.deadline || qcore::interrupted() {
            return Ok(Outcome::GaveUp);
        }
        // Most constrained open requirement first.
        let mut best: Option<(String, Vec<Record>)> = None;
        let mut open: Vec<String> = st.reqs.keys().filter(|n| !st.assigned.contains_key(*n)).cloned().collect();
        open.sort();
        for n in open {
            if n.starts_with("__") {
                self.failure = Some(format!(
                    "needs {} which this machine does not provide (set CONDA_OVERRIDE_{} to pretend)",
                    st.reqs[&n][0].0.text,
                    n.trim_start_matches("__").to_uppercase()
                ));
                return Ok(Outcome::Conflict(Solver::requirers(st, &n)));
            }
            let c = self.viable(st, &n)?;
            if c.is_empty() {
                self.failure = Some(self.explain(st, &n));
                return Ok(Outcome::Conflict(Solver::requirers(st, &n)));
            }
            let first = self.first.as_ref() == Some(&n);
            if first || best.as_ref().is_none_or(|(b, v)| c.len() < v.len() && self.first.as_ref() != Some(b)) {
                best = Some((n, c));
            }
        }
        let Some((name, cands)) = best else { return Ok(Outcome::Solved) };
        let mut culprits = Solver::requirers(st, &name);
        for c in cands {
            // The candidate's requirements must agree with what is chosen.
            let mut clash: Option<String> = None;
            for d in c.dep_specs.iter().chain(c.con_specs.iter()) {
                match st.assigned.get(&d.name) {
                    Some(a) if !d.matches(a) => {
                        clash = Some(d.name.clone());
                        break;
                    }
                    None if d.name.starts_with("__") && c.dep_specs.iter().any(|x| x.name == d.name) => {
                        clash = Some(String::new());
                        break;
                    }
                    _ => {}
                }
            }
            if let Some(by) = clash {
                if !by.is_empty() && !by.starts_with("__") {
                    culprits.insert(by);
                }
                continue;
            }
            let (deps, cons) = (c.dep_specs.clone(), c.con_specs.clone());
            st.assigned.insert(name.clone(), c);
            for d in deps.iter() {
                st.reqs.entry(d.name.clone()).or_default().push((d.clone(), name.clone()));
            }
            for d in cons.iter() {
                st.cons.entry(d.name.clone()).or_default().push((d.clone(), name.clone()));
            }
            let out = self.search(st)?;
            if matches!(out, Outcome::Solved) {
                return Ok(Outcome::Solved);
            }
            st.assigned.remove(&name);
            for (list, specs) in [(&mut st.reqs, &deps), (&mut st.cons, &cons)] {
                for d in specs.iter() {
                    if let Some(v) = list.get_mut(&d.name) {
                        v.pop();
                        if v.is_empty() {
                            list.remove(&d.name);
                        }
                    }
                }
            }
            match out {
                Outcome::Solved => unreachable!(),
                Outcome::GaveUp => return Ok(Outcome::GaveUp),
                Outcome::Conflict(s) => {
                    if !s.contains(&name) {
                        // Another choice of `name` cannot help: jump back.
                        return Ok(Outcome::Conflict(s));
                    }
                    culprits.extend(s.into_iter().filter(|x| *x != name));
                }
            }
        }
        Ok(Outcome::Conflict(culprits))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lt(a: &str, b: &str) -> bool {
        Version::parse(a).cmp(&Version::parse(b)) == Ordering::Less
    }
    fn eq(a: &str, b: &str) -> bool {
        Version::parse(a).cmp(&Version::parse(b)) == Ordering::Equal
    }

    #[test]
    fn version_order() {
        // From conda's VersionOrder documentation.
        let chain = [
            "0.4", "0.4.1.rc", "0.4.1", "0.5a1", "0.5b3", "0.5", "0.9.6", "0.960923", "1.0", "1.1dev1", "1.1_", "1.1a1", "1.1.0dev1", "1.1.a1", "1.1.0rc1", "1.1.0", "1.1.0post1", "1.1post1",
            "1996.07.12", "1!0.4.1", "1!3.1.1.6", "2!0.4.1",
        ];
        for w in chain.windows(2) {
            assert!(lt(w[0], w[1]), "{} < {}", w[0], w[1]);
        }
        assert!(eq("0.4", "0.4.0"));
        assert!(eq("0.4.1.rc", "0.4.1.RC"));
        assert!(eq("1.1.0", "1.1"));
        assert!(eq("1.1.0dev1", "1.1.dev1"));
        assert!(eq("1.1.0post1", "1.1.post1"));
        assert!(lt("2.0a0", "2.0"));
        assert!(lt("1.2.13", "2.0a0"));
    }

    #[test]
    fn newest_overall() {
        let chan = Channel::new("https://example.invalid/test", false);
        let rec = |name: &str, version: &str, deps: &[&str]| {
            let mut r = Record::virtual_pkg(name, version, "h0");
            r.filename = format!("{name}-{version}-h0.conda");
            r.dep_specs = Arc::new(deps.iter().map(|d| MatchSpec::parse(d)).collect());
            r
        };
        let mut all = HashMap::new();
        all.insert("fmt".to_string(), Arc::new(["12.2", "12.1", "11.0", "9.0"].map(|v| rec("fmt", v, &[])).to_vec()));
        let mut spdlog: Vec<Record> = ["1.17", "1.16", "1.15", "1.14", "1.13"].iter().map(|v| rec("spdlog", v, &["fmt >=12.1,<12.2"])).collect();
        spdlog.push(rec("spdlog", "1.10", &[]));
        all.insert("spdlog".to_string(), Arc::new(spdlog));
        *chan.records.lock().unwrap() = all;
        let solve = |specs: &[&str], keep: &[(&str, &str)]| {
            let mut s = Solver::new(&chan, &[]);
            s.prefer(keep.iter().map(|(n, f)| (n.to_string(), f.to_string())).collect());
            let v = s.solve(&specs.iter().map(|x| MatchSpec::parse(x)).collect::<Vec<_>>()).unwrap();
            v.iter().map(|r| format!("{} {}", r.name, r.version)).collect::<Vec<_>>().join(", ")
        };
        assert_eq!(solve(&["fmt", "spdlog"], &[]), "fmt 12.1, spdlog 1.17");
        assert_eq!(solve(&["spdlog", "fmt"], &[]), "fmt 12.1, spdlog 1.17");
        assert_eq!(solve(&["fmt"], &[]), "fmt 12.2");
        // What was asked for or is installed counts more.
        assert_eq!(solve(&["fmt >=12.2", "spdlog"], &[]), "fmt 12.2, spdlog 1.10");
        assert_eq!(solve(&["fmt", "spdlog"], &[("spdlog", "spdlog-1.10-h0.conda"), ("fmt", "fmt-12.2-h0.conda")]), "fmt 12.2, spdlog 1.10");
        // Adding spdlog to a project that has fmt 12.2.
        assert_eq!(solve(&["fmt", "spdlog"], &[("fmt", "fmt-12.2-h0.conda")]), "fmt 12.1, spdlog 1.17");
    }

    fn m(spec: &str, version: &str, build: &str) -> bool {
        let mut r = Record::virtual_pkg("pkg", version, build);
        r.name = MatchSpec::parse(spec).name;
        MatchSpec::parse(spec).matches(&r)
    }

    #[test]
    fn specs() {
        assert!(m("zlib >=1.2.13,<2.0a0", "1.3.1", "h0"));
        assert!(!m("zlib >=1.2.13,<2.0a0", "2.0", "h0"));
        assert!(!m("zlib >=1.2.13,<2.0a0", "1.2.12", "h0"));
        assert!(m("python 3.12.* *_cp312", "3.12.4", "h_cp312"));
        assert!(!m("python 3.12.* *_cp312", "3.13.0", "h_cp312"));
        assert!(m("libzlib 1.3.1 hb9d3cd8_2", "1.3.1", "hb9d3cd8_2"));
        assert!(!m("libzlib 1.3.1 hb9d3cd8_2", "1.3.1", "hb9d3cd8_1"));
        assert!(m("foo 1.2", "1.2.7", "x"));
        assert!(!m("foo 1.2", "1.20", "x"));
        assert!(m("foo=1.2", "1.2", "x"));
        assert!(m("foo==1.2", "1.2.0", "x"));
        assert!(!m("foo==1.2", "1.2.1", "x"));
        assert!(m("foo>=1.2", "1.3", "x"));
        assert!(m("foo 1.2|1.4", "1.4.1", "x"));
        assert!(!m("foo 1.2|1.4", "1.3", "x"));
        assert!(m("foo ~=1.2.3", "1.2.9", "x"));
        assert!(!m("foo ~=1.2.3", "1.3.0", "x"));
        assert!(!m("foo ~=1.2.3", "1.2.2", "x"));
        assert!(m("foo !=1.5", "1.4", "x"));
        assert!(m("conda-forge::foo >=1", "1.0", "x"));
        assert!(m("foo[version='>=2']", "2.1", "x"));
        assert!(m("vc >=14.2,<15", "14.3", "h0"));
        assert!(m("foo=1.2=py_0", "1.2.3", "py_0"));
        assert!(!m("foo=1.2=py_0", "1.2.3", "py_1"));
    }
}
