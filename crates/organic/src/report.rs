//! What a project's libraries are, where each comes from, its licence and what it needs:
//! as a tree in the terminal, a page, or a file for other programs (CycloneDX and SPDX,
//! which are "SBOMs", Graphviz, Mermaid, JSON). All of it is in the records that conda's
//! packages, vcpkg and organic leave next to the libraries; nothing is downloaded.

use crate::prefix::{Kind, Prefix};
use crate::project::{self, Backend, Manifest, Project};
use crate::source::Spec;
use crate::value::{parse_json, to_json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum License {
    /// An SPDX expression.
    Expr(String),
    /// What the package says, which isn't one.
    Other(String),
    Unknown,
}

impl License {
    pub fn text(&self) -> &str {
        match self {
            License::Expr(s) | License::Other(s) => s,
            License::Unknown => "not recorded",
        }
    }
}

/// What a file is to an SBOM's reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Library,
    Program,
    Data,
}

/// Something to download, with its checksum (`SHA-256` or `SHA-512`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub url: String,
    pub hash: Option<(&'static str, String)>,
}

#[derive(Clone, Debug)]
pub struct Lib {
    pub name: String,
    pub version: String,
    /// `conda-forge`, `vcpkg`, `ConanCenter`, `source`, `this PC`.
    pub from: String,
    pub what: What,
    pub license: License,
    /// The package itself, where it was downloaded ready made.
    pub package: Option<File>,
    /// What it was made from.
    pub sources: Vec<File>,
    pub home: String,
    pub purl: String,
    /// The project asks for it by name.
    pub asked: bool,
    /// What it needs: places in the list.
    pub needs: Vec<usize>,
}

pub struct Report {
    pub project: String,
    pub libs: Vec<Lib>,
    /// What the project asks for and isn't here.
    pub missing: Vec<String>,
}

// ------------------------------------------------------------ licences

/// The identifiers of SPDX' licences and exceptions.
fn spdx_ids() -> &'static (HashMap<String, &'static str>, HashMap<String, &'static str>) {
    static IDS: std::sync::OnceLock<(HashMap<String, &'static str>, HashMap<String, &'static str>)> = std::sync::OnceLock::new();
    IDS.get_or_init(|| {
        let mut lines = include_str!("spdx.txt").lines().filter(|l| !l.starts_with('#'));
        let mut next = || lines.next().unwrap_or("").split(' ').map(|i| (i.to_ascii_lowercase(), i)).collect();
        (next(), next())
    })
}

/// `text` as an SPDX expression, if it is one but for upper and lower case.
pub fn license(text: &str) -> License {
    let text = text.trim();
    if text.is_empty() || matches!(text, "NOASSERTION" | "NONE") {
        return License::Unknown;
    }
    let spaced = text.replace('(', " ( ").replace(')', " ) ");
    let words: Vec<&str> = spaced.split_whitespace().collect();
    let (ids, exceptions) = spdx_ids();
    let own = |w: &str| w.strip_prefix("LicenseRef-").is_some_and(|r| !r.is_empty() && r.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.')));
    let (mut out, mut open, mut value, mut exception) = (Vec::new(), 0usize, false, false);
    for w in &words {
        let op = w.to_ascii_uppercase();
        let ok = match op.as_str() {
            "(" if !value && !exception => {
                open += 1;
                Some("(".to_string())
            }
            ")" if value && open > 0 => {
                open -= 1;
                Some(")".to_string())
            }
            "AND" | "OR" if value => {
                value = false;
                Some(op)
            }
            "WITH" if value && !matches!(out.last().map(String::as_str), Some(")")) => {
                (value, exception) = (false, true);
                Some(op)
            }
            _ if exception => {
                (value, exception) = (true, false);
                exceptions.get(&w.to_ascii_lowercase()).map(|e| e.to_string())
            }
            _ if !value && own(w) => {
                value = true;
                Some(w.to_string())
            }
            _ if !value => {
                value = true;
                let low = w.to_ascii_lowercase();
                ids.get(&low).map(|i| i.to_string()).or_else(|| Some(format!("{}+", ids.get(low.strip_suffix('+')?)?)))
            }
            _ => None,
        };
        match ok {
            Some(w) => out.push(w),
            None => return License::Other(text.to_string()),
        }
    }
    if open > 0 || !value {
        return License::Other(text.to_string());
    }
    License::Expr(out.join(" ").replace("( ", "(").replace(" )", ")"))
}

// ------------------------------------------------------------ package URLs

/// A part of a package URL (purl): all but letters, digits and `.-_~:` as `%XX`.
fn enc(s: &str) -> String {
    s.bytes().map(|c| if c.is_ascii_alphanumeric() || b".-_~:".contains(&c) { (c as char).to_string() } else { format!("%{c:02X}") }).collect()
}

/// `pkg:KIND/NAME@VERSION?K=V&...`; the keys have to be in order.
fn purl(kind: &str, name: &str, version: &str, more: &[(&str, &str)]) -> String {
    let more: Vec<String> = more.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k}={}", enc(v))).collect();
    let version = if version.is_empty() { String::new() } else { format!("@{}", enc(version)) };
    format!("pkg:{kind}/{name}{version}{}{}", if more.is_empty() { "" } else { "?" }, more.join("&"))
}

/// That of a library built from this source.
fn source_purl(name: &str, version: &str, spec: &Spec) -> String {
    let (url, tag) = match spec {
        Spec::Conan(r) => {
            let (n, v) = r.split_once('/').unwrap_or((r, ""));
            return purl("conan", &enc(n), v.split(['@', '#']).next().unwrap_or(v), &[]);
        }
        Spec::Autotools => return purl("generic", &enc(name), version, &[]),
        Spec::Archive { url, .. } => (url, None),
        Spec::Git { url, tag, commit } => (url, Some(if tag.is_empty() { commit } else { tag })),
    };
    if let Some(path) = url.strip_prefix("https://github.com/") {
        let p: Vec<&str> = path.trim_end_matches(".git").split('/').collect();
        // github.com/O/R/releases/download/TAG/..., github.com/O/R/archive/refs/tags/TAG.tar.gz
        let of_archive = || match p.get(2..)? {
            ["releases", "download", t, ..] => Some(t.to_string()),
            ["archive", "refs", "tags", t] | ["archive", t] => Some(t.trim_end_matches(".zip").trim_end_matches(".gz").trim_end_matches(".tar").to_string()),
            _ => None,
        };
        if p.len() >= 2 {
            if let Some(t) = tag.cloned().or_else(of_archive) {
                return purl("github", &format!("{}/{}", enc(&p[0].to_ascii_lowercase()), enc(&p[1].to_ascii_lowercase())), &t, &[]);
            }
        }
    }
    match spec {
        Spec::Archive { url, sha256 } => purl("generic", &enc(name), version, &[("checksum", &if sha256.is_empty() { String::new() } else { format!("sha256:{sha256}") }), ("download_url", url)]),
        Spec::Git { url, tag, commit } => purl("generic", &enc(name), version, &[("vcs_url", &format!("git+{url}@{}", if commit.is_empty() { tag } else { commit }))]),
        _ => purl("generic", &enc(name), version, &[]),
    }
}

// ------------------------------------------------------------ what is here

/// What the files of a package make it.
fn what<'a>(files: impl Iterator<Item = &'a str>) -> What {
    let mut program = false;
    for f in files {
        let f = f.to_ascii_lowercase();
        let end = f.rsplit('/').next().unwrap_or("").rsplit_once('.').map_or("", |(_, e)| e);
        if matches!(end, "dll" | "lib" | "a" | "h" | "hh" | "hpp" | "hxx" | "py" | "pyd" | "pm") || f.contains("/include/") {
            return What::Library;
        }
        program |= matches!(end, "exe" | "bat" | "cmd");
    }
    if program { What::Program } else { What::Data }
}

/// A list while it is made: what each needs is known by name first.
#[derive(Default)]
struct Found {
    libs: Vec<(Lib, Vec<String>)>,
    /// Where each name is, by the kind of its records: conda's, vcpkg's, ours.
    at: HashMap<(u8, String), usize>,
}

const CONDA: u8 = 0;
const PORT: u8 = 1;
const OWN: u8 = 2;

impl Found {
    fn add(&mut self, records: u8, lib: Lib, needs: Vec<String>) {
        let key = (records, lib.name.clone());
        if !self.at.contains_key(&key) {
            self.at.insert(key, self.libs.len());
            self.libs.push((lib, needs));
        }
    }

    fn get(&self, name: &str) -> Option<usize> {
        // (As organic searches: its own builds replace nothing that the others have.)
        [CONDA, PORT, OWN].iter().find_map(|r| self.at.get(&(*r, name.to_string()))).copied()
    }

    /// The packages of a conda environment (`conda-meta`), also pixi's.
    fn conda(&mut self, env: &Path) -> Vec<String> {
        let mut asked = Vec::new();
        for (_, j) in records(&env.join("conda-meta")) {
            let (name, version, url) = (j.s("name").to_string(), j.s("version").to_string(), j.s("url").to_string());
            if name.is_empty() {
                continue;
            }
            // `https://conda.anaconda.org/conda-forge/win-64/zlib-1.3.2-h1_0.conda`
            let mut parts = url.rsplit('/');
            let (file, subdir, channel) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            let kind = if file.ends_with(".tar.bz2") { "tar.bz2" } else if file.ends_with(".conda") { "conda" } else { "" };
            if !j.s("requested_spec").is_empty() || j.get("requested_specs").is_some_and(|r| !r.arr().is_empty()) {
                asked.push(name.clone());
            }
            let hash = Some(j.s("sha256")).filter(|h| h.len() == 64).map(|h| ("SHA-256", h.to_ascii_lowercase()));
            let lib = Lib {
                purl: purl("conda", &enc(&name), &version, &[("build", j.s("build")), ("channel", channel), ("subdir", subdir), ("type", kind)]),
                from: if channel.is_empty() { "conda".into() } else { channel.to_string() },
                what: what(j.get("files").map(|f| f.arr()).unwrap_or_default().iter().filter_map(|f| f.str())),
                license: license(j.s("license")),
                package: (!url.is_empty()).then_some(File { url, hash }),
                sources: Vec::new(),
                home: String::new(),
                asked: false,
                needs: Vec::new(),
                name,
                version,
            };
            let needs = j.get("depends").map(|d| d.strs()).unwrap_or_default().iter().filter_map(|d| d.split([' ', '>', '<', '=', '!']).next().map(|n| n.rsplit("::").next().unwrap_or(n).to_string())).collect();
            self.add(CONDA, lib, needs);
        }
        asked
    }

    /// What vcpkg installed, its helpers included; `dir` is `vcpkg_installed`.
    fn vcpkg(&mut self, dir: &Path, triplet: &str) {
        let mut status = std::fs::read_to_string(dir.join("vcpkg/status")).unwrap_or_default().replace("\r\n", "\n");
        // (What it did last and hasn't written there yet.)
        let mut updates: Vec<_> = std::fs::read_dir(dir.join("vcpkg/updates")).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
        updates.sort();
        for u in updates {
            status.push_str("\n\n");
            status.push_str(&std::fs::read_to_string(u).unwrap_or_default().replace("\r\n", "\n"));
        }
        // One paragraph for a port, and one more for each of its optional parts.
        let mut ports: BTreeMap<(String, String), (String, String, Vec<String>)> = BTreeMap::new();
        for p in status.split("\n\n") {
            let field = |k: &str| p.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix(": ")).unwrap_or("").trim().to_string();
            let key = (field("Package"), field("Architecture"));
            if key.0.is_empty() {
                continue;
            }
            if !field("Status").ends_with("ok installed") {
                if field("Feature").is_empty() {
                    ports.remove(&key);
                }
                continue;
            }
            let e = ports.entry(key).or_default();
            if field("Feature").is_empty() {
                (e.0, e.1) = (field("Version"), field("Port-Version"));
            }
            for d in field("Depends").split(',') {
                // `zlib`, `zlib:x64-windows`, `curl[ssl]`
                let n = d.trim().split(['[', ':', ' ']).next().unwrap_or("").to_string();
                if !n.is_empty() && !e.2.contains(&n) {
                    e.2.push(n);
                }
            }
        }
        // (Those for the programs first: a helper is often there for two.)
        let mut ports: Vec<_> = ports.into_iter().collect();
        ports.sort_by_key(|((_, t), _)| t != triplet);
        for ((name, arch), (version, port_version, needs)) in ports {
            let about = std::fs::read_to_string(dir.join(&arch).join("share").join(&name).join("vcpkg.spdx.json")).ok().and_then(|t| parse_json(&t).ok());
            let parts = about.as_ref().and_then(|j| j.get("packages")).map(|p| p.arr()).unwrap_or_default();
            let port = parts.iter().find(|p| p.s("SPDXID") == "SPDXRef-port");
            let says = |k: &str| port.map(|p| p.s(k)).filter(|v| !v.is_empty() && *v != "NOASSERTION" && *v != "NONE").unwrap_or("");
            let sources = parts.iter().filter(|p| p.s("SPDXID").starts_with("SPDXRef-resource") && p.s("downloadLocation").contains("://")).map(|p| {
                let sum = p.get("checksums").map(|c| c.arr()).unwrap_or_default().iter().find(|c| c.s("algorithm") == "SHA512").map(|c| c.s("checksumValue").to_ascii_lowercase());
                File { url: p.s("downloadLocation").to_string(), hash: sum.filter(|h| h.len() == 128).map(|h| ("SHA-512", h)) }
            });
            let list = std::fs::read_to_string(dir.join("vcpkg/info").join(format!("{name}_{}_{arch}.list", if port_version.is_empty() || port_version == "0" { version.clone() } else { format!("{version}#{port_version}") }))).or_else(|_| std::fs::read_to_string(dir.join("vcpkg/info").join(format!("{name}_{version}_{arch}.list")))).unwrap_or_default();
            let lib = Lib {
                purl: purl("vcpkg", &enc(&name), &version, &[("port_version", if port_version == "0" { "" } else { &port_version }), ("triplet", &arch)]),
                from: "vcpkg".into(),
                what: what(list.lines()),
                license: license(if says("licenseConcluded").is_empty() { says("licenseDeclared") } else { says("licenseConcluded") }),
                package: None,
                sources: sources.collect(),
                home: Some(says("homepage")).filter(|h| h.starts_with("http")).unwrap_or("").to_string(),
                asked: false,
                needs: Vec::new(),
                name,
                version,
            };
            self.add(PORT, lib, needs);
        }
    }

    /// What organic built from source itself. Nobody wrote down what these need, but
    /// their `.pc` files say it.
    fn own(&mut self, root: &Path, pc_dirs: &[std::path::PathBuf]) {
        let opts = crate::pc::ParseOpts { define_prefix: true, prefix_var: "prefix", globals: &[], sysroot: "" };
        for (name, text) in crate::source::installed(root) {
            let Ok(spec) = Spec::parse(&text) else { continue };
            let files = crate::source::files_of(root, &name);
            let mut needs = Vec::new();
            for f in files.iter().filter(|f| f.ends_with(".pc")) {
                let Ok((pc, _)) = crate::pc::parse(&root.join(f), "", &opts) else { continue };
                let all = format!("{} {}", pc.field("requires"), pc.field("requires.private"));
                for m in all.split([' ', ',']).filter(|m| m.starts_with(|c: char| c.is_ascii_alphabetic())) {
                    let Some(file) = pc_dirs.iter().map(|d| d.join(format!("{m}.pc"))).find(|p| p.is_file()) else { continue };
                    if let Some(o) = crate::source::owner(&file).filter(|o| *o != name && !needs.contains(o)) {
                        needs.push(o);
                    }
                }
            }
            let source = match &spec {
                Spec::Archive { url, sha256 } => Some(File { url: url.clone(), hash: (!sha256.is_empty()).then(|| ("SHA-256", sha256.clone())) }),
                Spec::Git { url, tag, commit } => Some(File { url: format!("git+{url}@{}", if commit.is_empty() { tag } else { commit }), hash: None }),
                Spec::Conan(_) | Spec::Autotools => None,
            };
            // (Built before its licence was noted: what the lists on this PC say.)
            let said = Some(crate::source::license(root, &name)).filter(|l| !l.is_empty()).unwrap_or_else(|| crate::sources::license(&name, &spec, false));
            let lib = Lib {
                version: spec.version(),
                from: if matches!(spec, Spec::Conan(_)) { "ConanCenter".into() } else { "source".into() },
                what: what(files.iter().map(String::as_str)),
                license: license(&said),
                package: None,
                sources: source.into_iter().collect(),
                home: String::new(),
                purl: source_purl(&name, &spec.version(), &spec),
                asked: false,
                needs: Vec::new(),
                name,
            };
            self.add(OWN, lib, needs);
        }
    }
}

/// The JSON files in a folder, in the order of their names.
fn records(dir: &Path) -> Vec<(String, Value)> {
    let mut v: Vec<(String, Value)> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| {
        let n = e.file_name().to_string_lossy().into_owned();
        let t = n.ends_with(".json").then(|| std::fs::read_to_string(e.path()).ok())??;
        Some((n, parse_json(&t).ok()?))
    }).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

/// What is installed for a project: from `prefixes`, those that are its own.
pub fn read(p: &Project, prefixes: &[Prefix]) -> Report {
    let mut f = Found::default();
    let mut asked: Vec<String> = Vec::new();
    let pc_dirs: Vec<_> = prefixes.iter().flat_map(|p| p.pkgconfig_dirs()).collect();
    let mut pcs = Vec::new();
    for x in prefixes {
        match &x.kind {
            Kind::Organic | Kind::Global | Kind::Conda | Kind::Pixi => {
                if let Some(env) = x.root.parent() {
                    asked.extend(f.conda(env));
                }
            }
            Kind::VcpkgManifest | Kind::VcpkgClassic => {
                if let Some(dir) = x.root.parent() {
                    f.vcpkg(dir, &x.detail);
                }
            }
            Kind::Source => f.own(&x.root, &pc_dirs),
            Kind::Installed { lib, .. } => pcs.push((x, lib)),
            Kind::Explicit => {}
        }
    }
    for (x, lib) in pcs {
        let version = crate::onpc::names_in(&x.root, lib).into_iter().find(|(n, _)| crate::sources::norm(n) == crate::sources::norm(&x.detail)).map(|(_, v)| v).unwrap_or_default();
        let of = Lib { name: x.detail.clone(), purl: purl("generic", &enc(&x.detail), &version, &[]), version, from: "this PC".into(), what: What::Library, license: License::Unknown, package: None, sources: Vec::new(), home: String::new(), asked: true, needs: Vec::new() };
        f.add(OWN, of, Vec::new());
    }
    match p.backend {
        Backend::Conda => {
            let m = Manifest::read(&p.root.join(project::MANIFEST));
            asked = m.deps.iter().chain(&m.vcpkg).chain(&m.source).map(|(n, _)| n.clone()).collect();
        }
        Backend::Vcpkg => asked = crate::scan::vcpkg_manifest(&std::fs::read_to_string(p.root.join("vcpkg.json")).unwrap_or_default()),
        Backend::Pixi => {}
    }
    let mut missing = Vec::new();
    for n in &asked {
        match f.get(n) {
            Some(i) => f.libs[i].0.asked = true,
            None => missing.push(n.clone()),
        }
    }
    let needs: Vec<Vec<usize>> = f.libs.iter().enumerate().map(|(i, (_, needs))| {
        let mut v: Vec<usize> = needs.iter().filter_map(|n| f.get(n)).filter(|n| *n != i).collect();
        v.sort_unstable();
        v.dedup();
        v
    }).collect();
    let mut libs: Vec<Lib> = f.libs.into_iter().zip(needs).map(|((l, _), needs)| Lib { needs, ..l }).collect();
    sort(&mut libs);
    let name = p.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Report { project: if p.global { "global environment".into() } else { name }, libs, missing }
}

/// By name; what each needs stays right.
fn sort(libs: &mut Vec<Lib>) {
    let mut order: Vec<usize> = (0..libs.len()).collect();
    order.sort_by(|a, b| (libs[*a].name.to_ascii_lowercase(), &libs[*a].from).cmp(&(libs[*b].name.to_ascii_lowercase(), &libs[*b].from)));
    let mut now = vec![0; libs.len()];
    for (new, old) in order.iter().enumerate() {
        now[*old] = new;
    }
    let mut sorted: Vec<Lib> = order.iter().map(|i| libs[*i].clone()).collect();
    for l in &mut sorted {
        l.needs = l.needs.iter().map(|n| now[*n]).collect();
        l.needs.sort_unstable();
    }
    *libs = sorted;
}

impl Report {
    /// Where the tree starts: what the project asks for, and what nothing needs.
    pub(crate) fn roots(&self) -> Vec<usize> {
        let needed: HashSet<usize> = self.libs.iter().flat_map(|l| l.needs.iter().copied()).collect();
        let mut v: Vec<usize> = (0..self.libs.len()).filter(|i| self.libs[*i].asked).collect();
        v.extend((0..self.libs.len()).filter(|i| !self.libs[*i].asked && !needed.contains(i)));
        // (And one of each circle that nothing else leads to.)
        let mut seen = self.reached(&v);
        for i in 0..self.libs.len() {
            if !seen[i] {
                v.push(i);
                seen = self.reached(&v);
            }
        }
        v
    }

    fn reached(&self, from: &[usize]) -> Vec<bool> {
        let mut seen = vec![false; self.libs.len()];
        let mut todo = from.to_vec();
        while let Some(i) = todo.pop() {
            if !std::mem::replace(&mut seen[i], true) {
                todo.extend(&self.libs[i].needs);
            }
        }
        seen
    }

    /// The tree as text. What a library needs is shown once, and `(*)` later.
    /// `only`: just these.
    pub fn tree(&self, only: &[usize]) -> String {
        struct Walk<'a> {
            r: &'a Report,
            seen: HashSet<usize>,
            out: String,
        }
        impl Walk<'_> {
            fn lib(&mut self, i: usize, top: bool, before: &str, last: bool) {
                let l = &self.r.libs[i];
                let again = !l.needs.is_empty() && !self.seen.insert(i);
                let branch = if top { "" } else if last { "└── " } else { "├── " };
                let note = if again { " (*)" } else { "" };
                let from = if top { format!("  {}, {}", l.from, l.license.text()) } else { String::new() };
                self.out.push_str(&format!("{before}{branch}{} {}{from}{note}\n", l.name, l.version).replace(" \n", "\n"));
                if again {
                    return;
                }
                let below = if top { String::new() } else { format!("{before}{}", if last { "    " } else { "│   " }) };
                for (k, n) in l.needs.iter().enumerate() {
                    self.lib(*n, false, &below, k + 1 == l.needs.len());
                }
            }
        }
        let mut w = Walk { r: self, seen: HashSet::new(), out: String::new() };
        for i in if only.is_empty() { self.roots() } else { only.to_vec() } {
            w.lib(i, true, "", true);
        }
        w.out
    }

    /// A name for each that no other has, for the formats that need one.
    fn ids(&self) -> Vec<String> {
        let mut used = HashSet::new();
        self.libs.iter().map(|l| {
            let base: String = format!("{}-{}", l.name, l.version).chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') { c } else { '-' }).collect();
            let mut id = base.clone();
            let mut n = 2;
            while !used.insert(id.clone()) {
                id = format!("{base}-{n}");
                n += 1;
            }
            id
        }).collect()
    }

    pub fn json(&self) -> String {
        let names = |v: &[usize]| Value::Arr(v.iter().map(|i| text(&self.libs[*i].name)).collect());
        let libs = self.libs.iter().map(|l| {
            let mut o = vec![("name", text(&l.name)), ("version", text(&l.version)), ("from", text(&l.from)), ("kind", text(kind(l.what))), ("asked_for", Value::Bool(l.asked))];
            o.push(("license", if l.license == License::Unknown { Value::Null } else { text(l.license.text()) }));
            o.push(("purl", text(&l.purl)));
            let file = |f: &File| obj([("url", text(&f.url))].into_iter().chain(f.hash.as_ref().map(|(k, h)| (if *k == "SHA-256" { "sha256" } else { "sha512" }, text(h)))));
            o.extend(l.package.as_ref().map(|f| ("package", file(f))));
            if !l.sources.is_empty() {
                o.push(("sources", Value::Arr(l.sources.iter().map(file).collect())));
            }
            o.push(("needs", names(&l.needs)));
            obj(o)
        });
        to_json(&obj([("project", text(&self.project)), ("packages", Value::Arr(libs.collect())), ("missing", Value::Arr(self.missing.iter().map(|m| text(m)).collect()))]))
    }

    /// CycloneDX 1.6.
    pub fn cyclonedx(&self, now: u64) -> String {
        let ids = self.ids();
        let parts = self.libs.iter().zip(&ids).map(|(l, id)| {
            let mut o = vec![("type", text(kind(l.what))), ("bom-ref", text(id))];
            if l.package.is_some() {
                o.push(("supplier", obj([("name", text(&l.from))])));
            }
            o.extend([("name", text(&l.name)), ("version", text(&l.version))]);
            let hashes = |f: &File| f.hash.as_ref().map(|(k, h)| ("hashes", Value::Arr(vec![obj([("alg", text(k)), ("content", text(h))])])));
            o.extend(l.package.as_ref().and_then(hashes));
            match &l.license {
                License::Expr(e) => o.push(("licenses", Value::Arr(vec![obj([("expression", text(e))])]))),
                License::Other(e) => o.push(("licenses", Value::Arr(vec![obj([("license", obj([("name", text(e))]))])]))),
                License::Unknown => {}
            }
            o.push(("purl", text(&l.purl)));
            let link = |kind: &str, f: &File| obj([("type", text(kind)), ("url", text(&f.url))].into_iter().chain(hashes(f)));
            let mut links: Vec<Value> = l.package.iter().map(|f| link("distribution", f)).chain(l.sources.iter().map(|f| link(if f.url.starts_with("git+") { "vcs" } else { "source-distribution" }, f))).collect();
            if !l.home.is_empty() {
                links.push(obj([("type", text("website")), ("url", text(&l.home))]));
            }
            if !links.is_empty() {
                o.push(("externalReferences", Value::Arr(links)));
            }
            obj(o)
        });
        let needs = |id: &str, v: &[usize]| obj([("ref", text(id)), ("dependsOn", Value::Arr(v.iter().map(|i| text(&ids[*i])).collect()))]);
        let project = "the-project";
        let mut doc = vec![
            ("$schema", text("http://cyclonedx.org/schema/bom-1.6.schema.json")),
            ("bomFormat", text("CycloneDX")),
            ("specVersion", text("1.6")),
            ("version", Value::Int(1)),
            (
                "metadata",
                obj([
                    ("timestamp", text(&stamp(now))),
                    ("tools", obj([("components", Value::Arr(vec![obj([("type", text("application")), ("name", text("organic")), ("version", text(crate::VERSION))])]))])),
                    ("component", obj([("type", text("application")), ("bom-ref", text(project)), ("name", text(&self.project))])),
                ]),
            ),
            ("components", Value::Arr(parts.collect())),
            ("dependencies", Value::Arr(std::iter::once(needs(project, &self.roots())).chain(self.libs.iter().zip(&ids).map(|(l, id)| needs(id, &l.needs))).collect())),
        ];
        doc.insert(3, ("serialNumber", text(&format!("urn:uuid:{}", uuid(&to_json(&obj(doc.clone())))))));
        to_json(&obj(doc))
    }

    /// SPDX 2.3.
    pub fn spdx(&self, now: u64) -> String {
        let ids: Vec<String> = self.ids().iter().map(|i| format!("SPDXRef-{i}")).collect();
        let none = || text("NOASSERTION");
        let mut own: Vec<(String, String)> = Vec::new();
        let mut packages = vec![obj([
            ("SPDXID", text("SPDXRef-the-project")),
            ("name", text(&self.project)),
            ("downloadLocation", none()),
            ("filesAnalyzed", Value::Bool(false)),
            ("licenseConcluded", none()),
            ("licenseDeclared", none()),
            ("copyrightText", none()),
            ("primaryPackagePurpose", text("APPLICATION")),
        ])];
        for (l, id) in self.libs.iter().zip(&ids) {
            let license = match &l.license {
                License::Expr(e) => {
                    for w in e.split([' ', '(', ')']).filter(|w| w.starts_with("LicenseRef-") && !own.iter().any(|(r, _)| r == w)).collect::<Vec<_>>() {
                        own.push((w.to_string(), format!("{w}, as the package {} calls it. Its text is in the package.", l.name)));
                    }
                    text(e)
                }
                License::Other(e) => {
                    let r = format!("LicenseRef-{}", e.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') { c } else { '-' }).collect::<String>());
                    if !own.iter().any(|(o, _)| *o == r) {
                        own.push((r.clone(), e.clone()));
                    }
                    text(&r)
                }
                License::Unknown => none(),
            };
            let file = l.package.as_ref().or(l.sources.first());
            let mut o = vec![("SPDXID", text(id)), ("name", text(&l.name))];
            if !l.version.is_empty() {
                o.push(("versionInfo", text(&l.version)));
            }
            o.push(("supplier", if l.package.is_some() { text(&format!("Organization: {}", l.from)) } else { none() }));
            o.push(("downloadLocation", file.map_or_else(none, |f| text(&f.url))));
            o.push(("filesAnalyzed", Value::Bool(false)));
            if let Some((k, h)) = file.and_then(|f| f.hash.as_ref()) {
                o.push(("checksums", Value::Arr(vec![obj([("algorithm", text(&k.replace('-', ""))), ("checksumValue", text(h))])])));
            }
            if !l.home.is_empty() {
                o.push(("homepage", text(&l.home)));
            }
            o.extend([("licenseConcluded", none()), ("licenseDeclared", license), ("copyrightText", none())]);
            o.push(("externalRefs", Value::Arr(vec![obj([("referenceCategory", text("PACKAGE-MANAGER")), ("referenceType", text("purl")), ("referenceLocator", text(&l.purl))])])));
            o.push((
                "primaryPackagePurpose",
                text(match l.what {
                    What::Library => "LIBRARY",
                    What::Program => "APPLICATION",
                    What::Data => "OTHER",
                }),
            ));
            packages.push(obj(o));
        }
        let rel = |a: &str, k: &str, b: &str| obj([("spdxElementId", text(a)), ("relationshipType", text(k)), ("relatedSpdxElement", text(b))]);
        let mut rels = vec![rel("SPDXRef-DOCUMENT", "DESCRIBES", "SPDXRef-the-project")];
        rels.extend(self.roots().iter().map(|i| rel("SPDXRef-the-project", "DEPENDS_ON", &ids[*i])));
        rels.extend(self.libs.iter().zip(&ids).flat_map(|(l, id)| l.needs.iter().map(|n| rel(id, "DEPENDS_ON", &ids[*n])).collect::<Vec<_>>()));
        let mut doc = vec![
            ("spdxVersion", text("SPDX-2.3")),
            ("dataLicense", text("CC0-1.0")),
            ("SPDXID", text("SPDXRef-DOCUMENT")),
            ("name", text(&self.project)),
            ("creationInfo", obj([("created", text(&stamp(now))), ("creators", Value::Arr(vec![text(&format!("Tool: organic-{}", crate::VERSION))]))])),
            ("packages", Value::Arr(packages)),
            ("relationships", Value::Arr(rels)),
        ];
        if !own.is_empty() {
            doc.push(("hasExtractedLicensingInfos", Value::Arr(own.iter().map(|(r, t)| obj([("licenseId", text(r)), ("extractedText", text(t))])).collect())));
        }
        let id = uuid(&to_json(&obj(doc.clone())));
        doc.insert(4, ("documentNamespace", text(&format!("https://spdx.org/spdxdocs/{}-{id}", enc(&self.project)))));
        to_json(&obj(doc))
    }

    /// For Graphviz' `dot`.
    pub fn dot(&self) -> String {
        let q = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let mut s = format!("digraph \"{}\" {{\n  rankdir=LR;\n  node [shape=box, style=rounded, fontname=\"Segoe UI\"];\n", q(&self.project));
        for (i, l) in self.libs.iter().enumerate() {
            s.push_str(&format!("  n{i} [label=\"{}\\n{}\"{}];\n", q(&l.name), q(&l.version), if l.asked { ", penwidth=2" } else { "" }));
        }
        for (i, l) in self.libs.iter().enumerate() {
            s.extend(l.needs.iter().map(|n| format!("  n{i} -> n{n};\n")));
        }
        s + "}\n"
    }

    /// For Mermaid, which GitHub and GitLab draw in Markdown.
    pub fn mermaid(&self) -> String {
        let q = |s: &str| s.replace('&', "#amp;").replace('"', "#quot;").replace('<', "#lt;").replace('>', "#gt;");
        let mut s = "flowchart LR\n".to_string();
        for (i, l) in self.libs.iter().enumerate() {
            s.push_str(&format!("  n{i}[\"{} {}\"]\n", q(&l.name), q(&l.version)));
        }
        for (i, l) in self.libs.iter().enumerate() {
            s.extend(l.needs.iter().map(|n| format!("  n{i} --> n{n}\n")));
        }
        s
    }
}

pub(crate) fn kind(w: What) -> &'static str {
    match w {
        What::Library => "library",
        What::Program => "application",
        What::Data => "data",
    }
}

fn text(s: &str) -> Value {
    Value::Str(s.to_string())
}

fn obj<'a>(fields: impl IntoIterator<Item = (&'a str, Value)>) -> Value {
    Value::Obj(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

/// `2027-01-01T20:30:00Z`
fn stamp(secs: u64) -> String {
    format!("{}Z", crate::install::fmt_time(secs).replace(' ', "T"))
}

/// The same for the same content, so that two runs give the same file (version 8 of
/// RFC 9562: made in a way of one's own).
fn uuid(content: &str) -> String {
    let mut b = [0u8; 16];
    b.copy_from_slice(&qcore::hash::sha256(content.as_bytes())[..16]);
    b[6] = b[6] & 0x0f | 0x80;
    b[8] = b[8] & 0x3f | 0x80;
    let h = qcore::hash::hex(&b);
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn licenses() {
        let e = |s: &str| License::Expr(s.to_string());
        assert_eq!(license("mit"), e("MIT"));
        assert_eq!(license("LGPL-2.1-only or MPL-1.1"), e("LGPL-2.1-only OR MPL-1.1"));
        assert_eq!(license("(MIT AND (0BSD OR Zlib))"), e("(MIT AND (0BSD OR Zlib))"));
        assert_eq!(license("Apache-2.0 WITH LLVM-exception"), e("Apache-2.0 WITH LLVM-exception"));
        assert_eq!(license("Apache-2.0+"), e("Apache-2.0+"));
        assert_eq!(license("LicenseRef-wxWindows"), e("LicenseRef-wxWindows"));
        for s in ["GPLv3", "Custom", "MIT, BSD", "MIT BSD", "MIT AND", "(MIT", "MIT)", "AND MIT", "MIT WITH MIT", "(MIT) WITH LLVM-exception", "GPL3+, partial:GCCRLE"] {
            assert_eq!(license(s), License::Other(s.to_string()));
        }
        assert_eq!((license(" "), license("NOASSERTION")), (License::Unknown, License::Unknown));
    }

    #[test]
    fn package_urls() {
        let p = |n: &str, s: &str| {
            let spec = Spec::parse(s).unwrap();
            source_purl(n, &spec.version(), &spec)
        };
        assert_eq!(p("botan", "conan:botan/3.14.1"), "pkg:conan/botan@3.14.1");
        assert_eq!(p("libass", "https://github.com/libass/libass/releases/download/0.17.5/libass-0.17.5.tar.gz"), "pkg:github/libass/libass@0.17.5");
        assert_eq!(p("x", "https://github.com/O/X/archive/refs/tags/v1.2.tar.gz"), "pkg:github/o/x@v1.2");
        assert_eq!(p("opusfile", "https://github.com/xiph/opusfile.git@0.12+20260328#commit=6dfd29e7adb87f2e193575fc3fa88cbf1a0b27df"), "pkg:github/xiph/opusfile@0.12%2B20260328");
        assert_eq!(p("lua", &format!("https://www.lua.org/ftp/lua-5.4.7.tar.gz#sha256={}", "a".repeat(64))), format!("pkg:generic/lua@5.4.7?checksum=sha256:{}&download_url=https:%2F%2Fwww.lua.org%2Fftp%2Flua-5.4.7.tar.gz", "a".repeat(64)));
    }

    /// A project with packages from everywhere, as conda, vcpkg and organic record them.
    #[test]
    fn a_project() {
        let root = std::env::temp_dir().join(format!("organic-report-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let put = |f: &str, t: &str| {
            let f = root.join(f);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        };
        put("organic.toml", "[dependencies]\nzlib = \"*\"\nlost = \"*\"\n[vcpkg]\naudio = \"[asio]\"\n[source]\nown = \"conan:own/2.0\"\n");
        let conda = |n: &str, more: &str| put(&format!(".organic/env/conda-meta/{n}-1-0.json"), &format!("{{\"name\": \"{n}\", \"version\": \"1\", \"build\": \"h_0\", \"url\": \"https://conda.anaconda.org/conda-forge/win-64/{n}-1-h_0.conda\", \"sha256\": \"{}\", {more}}}", "0".repeat(64)));
        conda("runtime", "\"license\": \"GPLv3\", \"depends\": [], \"files\": [\"Library/bin/r.exe\"]");
        put(".organic/env/Library/lib/pkgconfig/zlib.pc", "Name: zlib\nVersion: 1\nDescription: z\n");
        conda("zlib", "\"license\": \"Zlib\", \"depends\": [\"runtime >=3\", \"__win\"], \"files\": [\"Library/lib/pkgconfig/zlib.pc\", \"Library/bin/zlib.dll\"]");
        let v = ".organic/vcpkg/vcpkg_installed";
        put(&format!("{v}/vcpkg/status"), "Package: audio\nVersion: 19.7\nPort-Version: 8\nDepends: helper\nArchitecture: x64-windows\nStatus: install ok installed\n\nPackage: audio\nFeature: asio\nDepends: sdk\nArchitecture: x64-windows\nStatus: install ok installed\n\nPackage: helper\nVersion: 1\nArchitecture: x64-windows\nStatus: install ok installed\n\nPackage: sdk\nVersion: 2\nArchitecture: x64-windows\nStatus: install ok installed\n\nPackage: removed\nVersion: 2\nArchitecture: x64-windows\nStatus: purge ok not-installed\n");
        put(&format!("{v}/vcpkg/info/audio_19.7_x64-windows.list"), "x64-windows/\nx64-windows/include/audio.h\n");
        put(&format!("{v}/x64-windows/share/audio/vcpkg.spdx.json"), &format!("{{\"packages\": [{{\"SPDXID\": \"SPDXRef-port\", \"licenseConcluded\": \"MIT\"}}, {{\"SPDXID\": \"SPDXRef-resource-0\", \"downloadLocation\": \"git+https://github.com/a/b@1\", \"checksums\": [{{\"algorithm\": \"SHA512\", \"checksumValue\": \"{}\"}}]}}]}}", "b".repeat(128)));
        put(".organic/source/.packages/own", "conan:own/2.0\tBSL-1.0\nlib/pkgconfig/own.pc\ninclude/own.h\n");
        put(".organic/source/lib/pkgconfig/own.pc", "Name: own\nVersion: 2.0\nDescription: o\nRequires: zlib >= 1\n");
        let prefix = |kind, dir: &str, detail: &str| Prefix { kind, root: root.join(dir), detail: detail.into(), source: String::new() };
        let prefixes = [prefix(Kind::Organic, ".organic/env/Library", ""), prefix(Kind::VcpkgManifest, &format!("{v}/x64-windows"), "x64-windows"), prefix(Kind::Source, ".organic/source", "")];
        let r = read(&Project { root: root.clone(), backend: Backend::Conda, global: false }, &prefixes);
        let _ = std::fs::remove_dir_all(&root);

        let got: Vec<(&str, &str, bool, &str, Vec<&str>)> = r.libs.iter().map(|l| (l.name.as_str(), l.from.as_str(), l.asked, kind(l.what), l.needs.iter().map(|n| r.libs[*n].name.as_str()).collect())).collect();
        assert_eq!(got, [
            ("audio", "vcpkg", true, "library", vec!["helper", "sdk"]),
            ("helper", "vcpkg", false, "data", vec![]),
            ("own", "ConanCenter", true, "library", vec!["zlib"]),
            ("runtime", "conda-forge", false, "application", vec![]),
            ("sdk", "vcpkg", false, "data", vec![]),
            ("zlib", "conda-forge", true, "library", vec!["runtime"]),
        ]);
        assert_eq!(r.missing, ["lost"]);
        assert_eq!(r.libs[0].purl, "pkg:vcpkg/audio@19.7?port_version=8&triplet=x64-windows");
        assert_eq!(r.libs[5].purl, "pkg:conda/zlib@1?build=h_0&channel=conda-forge&subdir=win-64&type=conda");
        assert_eq!(r.tree(&[]), "audio 19.7  vcpkg, MIT\n├── helper 1\n└── sdk 2\nown 2.0  ConanCenter, BSL-1.0\n└── zlib 1\n    └── runtime 1\nzlib 1  conda-forge, Zlib (*)\n");
        assert_eq!(r.tree(&[3]), "runtime 1  conda-forge, GPLv3\n");

        // The same time and the same libraries: the same file.
        let (a, b) = (r.cyclonedx(0), r.cyclonedx(0));
        assert!(a == b && a != r.cyclonedx(1));
        for t in [&a, &r.spdx(0), &r.json()] {
            assert!(parse_json(t).is_ok() && t.contains(&"b".repeat(128)), "{t}");
        }
        assert!(a.contains("\"timestamp\": \"1970-01-01T00:00:00Z\"") && a.contains("\"expression\": \"Zlib\"") && a.contains("\"name\": \"GPLv3\""), "{a}");
        let s = r.spdx(0);
        assert!(s.contains("\"licenseDeclared\": \"LicenseRef-GPLv3\"") && s.contains("\"extractedText\": \"GPLv3\""), "{s}");
        assert!(r.dot().contains("n5 -> n3;") && r.mermaid().contains("n5 --> n3"), "{}", r.dot());
    }

    #[test]
    fn circles() {
        let lib = |n: &str, needs: &[usize]| Lib { name: n.into(), version: "1".into(), from: "x".into(), what: What::Library, license: License::Unknown, package: None, sources: Vec::new(), home: String::new(), purl: String::new(), asked: false, needs: needs.to_vec() };
        let r = Report { project: "p".into(), libs: vec![lib("a", &[1]), lib("b", &[0])], missing: Vec::new() };
        assert_eq!(r.tree(&[]), "a 1  x, not recorded\n└── b 1\n    └── a 1 (*)\n");
    }
}
