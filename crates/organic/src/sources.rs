//! Where else a library can come from when neither conda-forge nor vcpkg
//! has it: the build files of the project that asks for it, ConanCenter, and
//! the library's own source, whose address and SHA-256 xmake's repository,
//! Homebrew and Debian list for tens of thousands of projects. Organic keeps
//! no list of libraries itself. (GitHub's search is for a person to choose
//! from: anyone can put anything there.)

use crate::conda::{cache_root, Version};
use crate::net;
use crate::source::Spec;
use crate::value::{parse_json, plain_text, Value};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    /// The project's own build files say where it is (FetchContent, wraps).
    Project,
    Conan,
    Xmake,
    Homebrew,
    Debian,
}

impl Place {
    /// For "found through ...".
    pub fn name(self) -> &'static str {
        match self {
            Place::Project => "the project's build files",
            Place::Conan => "ConanCenter",
            Place::Xmake => "xmake's repository",
            Place::Homebrew => "Homebrew's index",
            Place::Debian => "Debian's index",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Found {
    pub place: Place,
    pub name: String,
    pub version: String,
    /// What organic.toml's `[source]` has for it: `conan:NAME/VERSION`,
    /// `https://...#sha256=...` or `https://...@TAG#commit=...`.
    pub spec: String,
    pub about: String,
    pub license: String,
    /// Libraries it needs, by the names of that index.
    pub needs: Vec<String>,
}

/// A name with only what tells libraries apart: `libvid.stab` = `vidstab`.
pub fn norm(n: &str) -> String {
    let s: String = n.to_ascii_lowercase().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '+').collect();
    match s.strip_prefix("lib") {
        Some(r) if r.len() > 1 => r.to_string(),
        _ => s,
    }
}

// ------------------------------------------------------------ the indexes

/// A list made from a download, kept for a week. Without a connection an
/// older one does.
fn weekly(file: &str, url: &str, make: &dyn Fn(&str) -> Result<String, String>) -> Result<String, String> {
    let path = cache_root().join("index").join(file);
    let age = std::fs::metadata(&path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    if age.is_some_and(|a| a.as_secs() < 7 * 86400) {
        if let Ok(t) = std::fs::read_to_string(&path) {
            return Ok(t);
        }
    }
    match net::fetch(url).and_then(|b| make(&String::from_utf8_lossy(&b))) {
        Ok(t) => {
            let part = path.with_extension(format!("part-{}", std::process::id()));
            let _ = std::fs::create_dir_all(path.parent().unwrap());
            if std::fs::write(&part, &t).is_err() || std::fs::rename(&part, &path).is_err() {
                let _ = std::fs::remove_file(&part);
            }
            Ok(t)
        }
        Err(e) => std::fs::read_to_string(&path).map_err(|_| e),
    }
}

fn conan_list() -> Result<String, String> {
    weekly("conan.txt", "https://center2.conan.io/v2/conans/search?q=*", &|t| {
        let v = parse_json(t)?;
        let mut all: HashMap<String, Vec<(Version, String)>> = HashMap::new();
        for r in v.get("results").map(|r| r.strs()).unwrap_or_default() {
            let Some((n, ver)) = r.split('@').next().and_then(|r| r.split_once('/')) else { continue };
            // `system`: only looks for what the PC has. Dates of a commit
            // (cci.20230114) come before any release.
            if ver != "system" {
                let rank = Version::parse(&ver.strip_prefix("cci.").map_or(ver.to_string(), |d| format!("0.0.{d}")));
                all.entry(n.to_string()).or_default().push((rank, ver.to_string()));
            }
        }
        let mut lines: Vec<String> = Vec::new();
        for (n, mut versions) in all {
            versions.sort_by(|a, b| b.0.cmp(&a.0));
            lines.push(format!("{n}\t{}", versions.iter().take(4).map(|v| v.1.as_str()).collect::<Vec<_>>().join(" ")));
        }
        lines.sort();
        Ok(lines.join("\n"))
    })
}

/// Whether ConanCenter has this version ready-made for MSVC (and so for clang and
/// Intel's compiler): then `conan install` only downloads it.
/// `versions` is ConanCenter's list ([`Indexes::conan_list`]): made for another
/// OpenSSL than the newest, a package is no good, as OpenSSL would be built.
pub fn ready_made(f: &Found, versions: &[(String, String)]) -> bool {
    let Some(r) = f.spec.strip_prefix("conan:").filter(|r| r.bytes().all(|c| c.is_ascii_alphanumeric() || b"/._+-".contains(&c))) else { return false };
    let list = weekly(&format!("conan-{}.txt", r.replace('/', "-")), &format!("https://center2.conan.io/v2/conans/{r}/_/_/search"), &|t| Ok(binaries(&parse_json(t)?).join("\n")));
    // One line for each package, with what it was made for: `openssl/3.2.Z`.
    let newest = |need: &str| {
        let Some((name, v)) = need.split_once('/') else { return true };
        let part = |v: &str, i: usize| v.split('.').nth(i).unwrap_or("").to_string();
        let fixed = v.split('.').take_while(|p| !matches!(*p, "Y" | "Z")).count();
        let same = versions.iter().find(|(n, _)| n == name).and_then(|(_, all)| all.split(' ').find(|a| part(a, 0) == part(v, 0)));
        same.is_some_and(|a| (0..fixed).all(|i| part(a, i) == part(v, i)))
    };
    list.is_ok_and(|t| t.lines().filter_map(|l| l.strip_prefix("package ")).any(|needs| needs.split(' ').filter(|n| !n.is_empty()).all(newest)))
}

/// In ConanCenter's list of a version's packages: a release library for
/// MSVC that is static and uses the C runtime's DLL, as conda-forge's do, or
/// one that is only headers.
fn binaries(list: &Value) -> Vec<String> {
    let Value::Obj(all) = list else { return Vec::new() };
    let fits = |p: &Value| {
        let of = |part: &str, k: &str| p.get(part).map(|s| s.s(k).to_string()).unwrap_or_default();
        let is = |k: &str, v: &[&str]| v.contains(&of("settings", k).as_str());
        is("os", &["", "Windows"]) && is("arch", &["", "x86_64"]) && is("build_type", &["", "Release"]) && is("compiler", &["", "msvc"])
            && is("compiler.version", &["", "192", "193", "194"]) && is("compiler.runtime", &["", "dynamic"])
    };
    let needs = |p: &Value| p.s("content").split("[requires]").nth(1).unwrap_or("").lines().skip(1).take_while(|l| !l.starts_with('[')).map(|l| l.trim().to_string()).collect::<Vec<_>>().join(" ");
    let mut out: Vec<String> = all.iter().filter(|(_, p)| fits(p)).map(|(_, p)| format!("package {}", needs(p))).collect();
    out.sort();
    out.dedup();
    out
}

/// `github.com/OWNER/NAME` in an address, in lower case.
fn repository(url: &str) -> Option<String> {
    let at = url.find("github.com/")?;
    let mut f = url[at..].split('/');
    let (host, owner, name) = (f.next()?, f.next()?, f.next()?);
    let name = name.split(['#', '?']).next()?.trim_end_matches(".git");
    (!owner.is_empty() && !name.is_empty()).then(|| format!("{host}/{owner}/{name}").to_ascii_lowercase())
}

/// Whether one of Homebrew's formulas (its names, where its source is) is for the same
/// source: the same repository, or the same name with an archive of the same name from
/// elsewhere. Two projects that only share a name don't have the same licence.
fn same_source(names: &str, theirs: &str, name: &str, ours: &Spec) -> bool {
    let url = match ours {
        Spec::Git { url, .. } | Spec::Archive { url, .. } => url,
        _ => return false,
    };
    match (repository(theirs), repository(url)) {
        (Some(a), Some(b)) => a == b,
        _ => names.split(',').any(|n| norm(n) == norm(name)) && Spec::parse(theirs).is_ok_and(|t| norm(&t.name()) == norm(&ours.name())),
    }
}

/// The licence of a library that is built from this source, as Homebrew has it; empty if
/// it doesn't know it. From the list on this PC; `ask` for the one formula if there is
/// no list (a build server).
pub fn license(name: &str, spec: &Spec, ask: bool) -> String {
    let list = std::fs::read_to_string(cache_root().join("index").join("homebrew.txt")).ok().or_else(|| {
        let known = |n: &String| ask && !n.is_empty() && n.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.+@".contains(&c));
        let mut names = vec![name.to_ascii_lowercase(), spec.name()];
        names.dedup();
        let one = |n: &String| brew_lines(&format!("[{}]", String::from_utf8_lossy(&net::fetch(&format!("https://formulae.brew.sh/api/formula/{n}.json")).ok()?))).ok();
        Some(names.iter().filter(|n| known(n)).filter_map(one).collect())
    });
    let list = list.unwrap_or_default();
    list.lines().map(|l| l.split('\t').collect::<Vec<_>>()).find(|f| f.len() == 6 && same_source(f[0], f[2], name, spec)).map(|f| f[3].to_string()).unwrap_or_default()
}

/// What a port of vcpkg needs, by its own account, and where its source is.
pub fn port(port: &str) -> (Vec<String>, String) {
    if !port.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
        return Default::default();
    }
    let base = format!("https://raw.githubusercontent.com/microsoft/vcpkg/HEAD/ports/{port}");
    let t = weekly(&format!("vcpkg-{port}.json"), &format!("{base}/vcpkg.json"), &|t| parse_json(t).map(|_| t.to_string())).unwrap_or_default();
    // `REPO OWNER/NAME`, for vcpkg_from_github.
    let build = weekly(&format!("vcpkg-{port}.cmake"), &format!("{base}/portfile.cmake"), &|t| Ok(t.to_string())).unwrap_or_default();
    let repo = build.split("vcpkg_from_github").nth(1).and_then(|t| t.split_whitespace().skip_while(|w| *w != "REPO").nth(1)).map(|r| format!("https://github.com/{r}"));
    let home = parse_json(&t).map(|j| j.s("homepage").to_string()).unwrap_or_default();
    (crate::scan::vcpkg_manifest(&t), repo.unwrap_or(home))
}

fn xmake_list() -> Result<String, String> {
    weekly("xmake.txt", "https://api.github.com/repos/xmake-io/xmake-repo/git/trees/HEAD?recursive=1", &|t| {
        let v = parse_json(t)?;
        let names: Vec<&str> = v.get("tree").map(|t| t.arr()).unwrap_or(&[]).iter().filter_map(|e| e.s("path").strip_prefix("packages/")?.strip_suffix("/xmake.lua")?.split_once('/')).map(|(_, n)| n).filter(|n| !n.contains('/')).collect();
        if names.is_empty() { Err("no packages in the list".into()) } else { Ok(names.join("\n")) }
    })
}

/// Programs that Homebrew's formulas need for a build.
fn build_tool(n: &str) -> bool {
    let n = n.split('@').next().unwrap_or(n);
    // (Python is for bindings to the library, and for its tests.)
    n.contains("python") || matches!(n, "pkgconf" | "pkg-config" | "cmake" | "ninja" | "meson" | "autoconf" | "automake" | "autoconf-archive" | "libtool" | "gettext" | "gobject-introspection" | "python" | "python-setuptools" | "bison" | "flex" | "texinfo" | "vala" | "sphinx-doc" | "doxygen" | "docbook" | "docbook-xsl" | "pandoc" | "asciidoctor" | "asciidoc" | "help2man" | "coreutils" | "gnu-sed" | "llvm" | "lld" | "swig" | "intltool" | "itstool" | "make" | "scdoc" | "xmlto" | "nasm" | "yasm" | "bash" | "perl" | "gcc" | "gawk" | "m4" | "util-macros" | "googletest" | "curl" | "git" | "gperf" | "re2c" | "ragel" | "graphviz")
}

/// Homebrew's formulas in C, C++ or assembler.
fn brew_list() -> Result<String, String> {
    weekly("homebrew.txt", "https://formulae.brew.sh/api/formula.json", &brew_lines)
}

/// Names, version, source, licence, description and needs of each formula.
fn brew_lines(t: &str) -> Result<String, String> {
    let v = parse_json(t)?;
    let other = ["go", "rust", "node", "ghc", "cabal-install", "openjdk", "maven", "gradle", "ocaml", "opam", "pnpm", "yarn", "bun", "zig", "erlang", "elixir", "crystal", "nim", "ruby", "dotnet", "swift", "haskell-stack", "dune", "deno", "uv"];
    let field = plain_text;
    let mut out = String::new();
    for f in v.arr() {
        let list = |k: &str| f.get(k).map(|d| d.strs()).unwrap_or_default();
        let (build, deps) = (list("build_dependencies"), list("dependencies"));
        let base = |d: &String| d.split('@').next().unwrap_or("").to_string();
        if build.iter().chain(&deps).any(|d| other.contains(&&base(d)[..])) || matches!(f.get("disabled"), Some(Value::Bool(true))) {
            continue;
        }
        let Some(u) = f.get("urls").and_then(|u| u.get("stable")) else { continue };
        let version = f.get("versions").map(|v| v.s("stable")).unwrap_or("");
        let spec = match (u.s("checksum"), u.s("revision")) {
            (_, rev) if !rev.is_empty() => format!("{}@{}#commit={rev}", u.s("url"), if u.s("tag").is_empty() { version } else { u.s("tag") }),
            (sum, _) if sum.len() == 64 => format!("{}#sha256={sum}", u.s("url")),
            _ => continue,
        };
        let names = [vec![f.s("name").to_string()], list("aliases"), list("oldnames")].concat().join(",");
        let needs: Vec<String> = deps.into_iter().chain(build).filter(|d| !build_tool(d)).collect();
        out.push_str(&[&names, version, &spec, f.s("license"), f.s("desc"), &needs.join(",")].map(|s| field(s)).join("\t"));
        out.push('\n');
    }
    if out.is_empty() { Err("no formulas in the list".into()) } else { Ok(out) }
}

/// The lists, for looking up several names. One that can't be had is left
/// out and named in `failed`.
pub struct Indexes {
    conan: Vec<(String, String)>,
    xmake: Vec<String>,
    brew: Vec<Vec<String>>,
    pub failed: Vec<(Place, String)>,
}

impl Indexes {
    pub fn load() -> Indexes {
        let (c, x, b) = std::thread::scope(|s| {
            let (c, x) = (s.spawn(conan_list), s.spawn(xmake_list));
            let b = brew_list();
            (c.join().unwrap(), x.join().unwrap(), b)
        });
        let mut failed = Vec::new();
        let mut text = |p: Place, r: Result<String, String>| r.unwrap_or_else(|e| {
            failed.push((p, e));
            String::new()
        });
        let (c, x, b) = (text(Place::Conan, c), text(Place::Xmake, x), text(Place::Homebrew, b));
        Indexes {
            conan: c.lines().filter_map(|l| l.split_once('\t')).map(|(a, b)| (a.to_string(), b.to_string())).collect(),
            xmake: x.lines().map(|l| l.to_string()).collect(),
            brew: b.lines().map(|l| l.split('\t').map(|f| f.to_string()).collect::<Vec<_>>()).filter(|f| f.len() == 6).collect(),
            failed,
        }
    }

    fn conan(&self, n: &(String, String)) -> Found {
        let version = n.1.split(' ').next().unwrap_or("").to_string();
        Found { place: Place::Conan, name: n.0.clone(), spec: format!("conan:{}/{version}", n.0), version, about: String::new(), license: String::new(), needs: Vec::new() }
    }

    fn brew(&self, f: &[String]) -> Found {
        let name = f[0].split(',').next().unwrap_or("").to_string();
        Found { place: Place::Homebrew, name, version: f[1].clone(), spec: f[2].clone(), license: f[3].clone(), about: f[4].clone(), needs: f[5].split(',').filter(|s| !s.is_empty() && !build_tool(s)).map(|s| s.to_string()).collect() }
    }

    /// The library whose source is in the repository at `url`, whatever it is
    /// called.
    pub fn of_repository(&self, url: &str) -> Option<Found> {
        let r = repository(url)?;
        self.brew.iter().find(|f| f.get(2).and_then(|s| repository(s)).is_some_and(|b| b == r)).map(|f| self.brew(f))
    }

    /// ConanCenter's packages with their newest versions, the newest first.
    pub fn conan_list(&self) -> &[(String, String)] {
        &self.conan
    }

    /// The newest version of each of ConanCenter's packages.
    pub fn conan_versions(&self) -> HashMap<String, String> {
        self.conan.iter().map(|(n, v)| (n.clone(), v.split(' ').next().unwrap_or("").to_string())).collect()
    }

    /// All names in the lists.
    pub fn names(&self) -> Vec<String> {
        let brew = self.brew.iter().flat_map(|f| f[0].split(',')).map(|n| n.to_string());
        self.conan.iter().map(|c| c.0.clone()).chain(self.xmake.iter().cloned()).chain(brew).collect()
    }

    /// The indexes on this PC (and xmake's recipe) that have a library of one
    /// of these names, the most likely name first.
    fn local(&self, names: &[String]) -> Vec<Found> {
        let same = |a: &str, n: &str| a == n || norm(a) == norm(n);
        let mut out: Vec<Found> = Vec::new();
        for n in names {
            let has = |out: &Vec<Found>, p: Place| out.iter().any(|f| f.place == p);
            // The exact name before one that is spelled differently.
            if !has(&out, Place::Conan) {
                out.extend(self.conan.iter().find(|c| c.0 == *n).or_else(|| self.conan.iter().find(|c| same(&c.0, n))).map(|c| self.conan(c)));
            }
            if !has(&out, Place::Xmake) {
                out.extend(self.xmake.iter().find(|x| same(x, n)).and_then(|x| xmake_package(x)));
            }
            if !has(&out, Place::Homebrew) {
                out.extend(self.brew.iter().find(|f| f[0].split(',').any(|a| same(a, n))).map(|f| self.brew(f)));
            }
            if !out.is_empty() {
                break;
            }
        }
        out.sort_by_key(|f| f.place);
        out
    }

    /// Everywhere a library of one of these names is, the best place first.
    /// Debian knows the package behind a pkg-config module or a library
    /// (opencore-amrnb: opencore-amr), so without a hit it is asked; with
    /// `all`, it always is.
    pub fn find(&self, names: &[String], all: bool) -> Vec<Found> {
        let mut out = self.local(names);
        if out.is_empty() || all {
            if let Some(d) = debian(names) {
                if out.is_empty() && !names.contains(&d.name) {
                    out = self.local(std::slice::from_ref(&d.name));
                }
                out.push(d);
            }
        }
        out
    }

    /// Everything with `term` in its name (or Homebrew's description).
    pub fn search(&self, term: &str) -> Vec<Found> {
        let t = norm(term);
        let hit = |n: &str| norm(n).contains(&t);
        let mut v: Vec<Found> = self.conan.iter().filter(|c| hit(&c.0)).map(|c| self.conan(c)).collect();
        let listed = |x: &&String| hit(x);
        v.extend(self.xmake.iter().filter(listed).take(8).filter_map(|x| xmake_package(x)));
        v.extend(self.brew.iter().filter(|f| f[0].split(',').any(hit) || f[4].to_lowercase().contains(&term.to_lowercase())).map(|f| self.brew(f)));
        if !v.iter().any(|f| norm(&f.name) == t) {
            v.extend(debian(&[term.to_string()]));
        }
        v.sort_by_key(|f| (norm(&f.name) != t, f.name.len(), f.place));
        v
    }
}

/// The text between the quotes of `call("...`, for each such call.
pub(crate) fn quoted<'a>(t: &'a str, call: &str) -> Vec<Vec<&'a str>> {
    let mut out = Vec::new();
    let mut rest = t;
    while let Some(i) = rest.find(call) {
        rest = &rest[i + call.len()..];
        // To the parenthesis that isn't in a string.
        let mut inside = false;
        let end = rest.find(|c: char| {
            inside ^= c == '"';
            c == ')' && !inside
        });
        out.push(rest[..end.unwrap_or(rest.len())].split('"').skip(1).step_by(2).collect());
    }
    out
}

/// Address, version and hash from a recipe of xmake's repository.
fn xmake_recipe(name: &str, lua: &str) -> Option<Found> {
    let mut versions: Vec<(Version, String)> = quoted(lua, "add_versions(").into_iter().filter(|a| a.len() == 2).map(|a| (Version::parse(a[0].rsplit(':').next().unwrap_or("").trim_start_matches('v')), format!("{} {}", a[0].rsplit(':').next().unwrap_or(""), a[1]))).collect();
    versions.sort_by(|a, b| a.0.cmp(&b.0));
    let urls: Vec<&str> = ["add_urls(", "set_urls("].iter().flat_map(|c| quoted(lua, c)).flatten().filter(|u| u.starts_with("https://")).collect();
    // The project's own address before a mirror's.
    let mirror = |u: &&str| ["mirror", ".ustc.", ".tsinghua.", "fastgit", "jsdelivr"].iter().any(|m| u.contains(m));
    let urls: Vec<&str> = urls.iter().copied().filter(|u| !mirror(u)).chain(urls.iter().copied().filter(|u| mirror(u))).collect();
    let (version, spec) = versions.iter().rev().find_map(|(v, s)| {
        let (raw, hash) = s.split_once(' ')?;
        let git = |u: &&&str| u.ends_with(".git");
        let spec = match hash.len() {
            64 => format!("{}#sha256={hash}", urls.iter().find(|u| !git(u))?.replace("$(version)", raw)),
            40 => format!("{}@{raw}#commit={hash}", urls.iter().find(git)?),
            _ => return None,
        };
        (!spec.contains("$(")).then(|| (v.raw.clone(), spec))
    })?;
    let one = |c: &str| plain_text(quoted(lua, c).first().and_then(|a| a.first()).unwrap_or(&""));
    // Those it always needs: at the top level of the package.
    let needs = lua.lines().filter(|l| l.starts_with("    add_deps(")).flat_map(|l| quoted(l, "add_deps(")).flatten().map(|d| d.split(' ').next().unwrap_or(d).to_string()).filter(|d| !build_tool(d)).collect();
    Some(Found { place: Place::Xmake, name: name.to_string(), version, spec, about: one("set_description("), license: one("set_license("), needs })
}

fn xmake_package(name: &str) -> Option<Found> {
    let lua = net::fetch(&format!("https://raw.githubusercontent.com/xmake-io/xmake-repo/HEAD/packages/{}/{name}/xmake.lua", name.chars().next()?)).ok()?;
    xmake_recipe(name, &String::from_utf8_lossy(&lua))
}

/// Debian's source package behind lib*-dev of one of these names: the
/// archive the project released, not Debian's changes to it.
fn debian(names: &[String]) -> Option<Found> {
    let plain = |n: &String| n.bytes().all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(&c));
    let ask: Vec<String> = names.iter().filter(|n| plain(n)).flat_map(|n| [format!("{n}-dev"), format!("lib{n}-dev")]).collect();
    if ask.is_empty() {
        return None;
    }
    let b = net::fetch(&format!("https://api.ftp-master.debian.org/madison?package={}&s=sid&f=json", ask.join("+").replace("++", "%2B%2B"))).ok()?;
    let v = parse_json(&String::from_utf8_lossy(&b)).ok()?;
    let found = v.arr().first()?;
    let (package, (_, about)) = ask.iter().find_map(|a| Some((a, found.get(a)?.obj().first()?.1.obj().first().cloned()?)))?;
    let source = about.s("source").to_string();
    let d = net::fetch(&format!("https://api.ftp-master.debian.org/dsc_in_suite/sid/{source}")).ok()?;
    let d = parse_json(&String::from_utf8_lossy(&d)).ok()?;
    let d = d.arr().first()?;
    if d.s("component") != "main" {
        return None; // not free software
    }
    let dir = format!("https://deb.debian.org/debian/pool/main/{}", d.s("filename").rsplit_once('/')?.0);
    let dsc = net::fetch(&format!("https://deb.debian.org/debian/pool/main/{}", d.s("filename"))).ok()?;
    let (file, sum) = orig_archive(&String::from_utf8_lossy(&dsc))?;
    let version = file.split('_').nth(1)?.split(".orig").next()?.split(".tar").next()?.to_string();
    Some(Found { place: Place::Debian, name: source, version, spec: format!("{dir}/{file}#sha256={sum}"), about: package.clone(), license: String::new(), needs: Vec::new() })
}

/// The project's own archive in a Debian .dsc, with its SHA-256.
fn orig_archive(dsc: &str) -> Option<(String, String)> {
    let sums = dsc.split("Checksums-Sha256:").nth(1)?;
    let files: Vec<Vec<&str>> = sums.lines().skip(1).take_while(|l| l.starts_with(' ')).map(|l| l.split_whitespace().collect()).filter(|f: &Vec<&str>| f.len() == 3).collect();
    let archive = |f: &&Vec<&str>| f[2].contains(".tar.") && !f[2].ends_with(".asc") && !f[2].contains(".debian.");
    let f = files.iter().filter(archive).find(|f| f[2].contains(".orig.")).or_else(|| files.iter().find(archive))?;
    Some((f[2].to_string(), f[0].to_string()))
}

/// Repositories on GitHub with this name, for a person to choose from:
/// (owner/name, stars, language, description).
pub fn github(term: &str) -> Vec<(String, i64, String, String)> {
    let t: String = term.chars().filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).collect();
    let Ok(b) = net::fetch(&format!("https://api.github.com/search/repositories?q={t}+in:name&sort=stars&per_page=5")) else { return Vec::new() };
    let Ok(v) = parse_json(&String::from_utf8_lossy(&b)) else { return Vec::new() };
    v.get("items").map(|i| i.arr()).unwrap_or(&[]).iter().map(|r| (plain_text(r.s("full_name")), r.get("stargazers_count").and_then(|s| s.int()).unwrap_or(0), plain_text(r.s("language")), plain_text(r.s("description")))).collect()
}

/// The folder for lists, which `organic clean` empties.
pub fn dir() -> PathBuf {
    cache_root().join("index")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for (a, b) in [("vid.stab", "libvidstab"), ("svtjpegxs", "svt-jpeg-xs"), ("SvtJpegxs", "svt-jpeg-xs"), ("lc3", "liblc3"), ("lib", "lib")] {
            assert_eq!(norm(a), norm(b), "{a} {b}");
        }
        assert!(norm("libx") != norm("xx") && norm("sigc++") != norm("sigc"));
    }

    /// What ConanCenter and vcpkg say about a package.
    #[test]
    fn ready_made_and_ports() {
        let p = |os: &str, v: &str, shared: &str, needs: &str| format!(r#"{{"settings": {{"os": "{os}", "arch": "x86_64", "compiler": "msvc", "compiler.version": "{v}", "compiler.runtime": "dynamic", "build_type": "Release"}}, "options": {{"shared": "{shared}"}}, "content": "[settings]\nos=x\n[requires]\n{needs}[options]\n"}}"#);
        let all = format!(r#"{{"a": {}, "b": {}, "c": {}, "d": {}}}"#, p("Linux", "194", "False", ""), p("Windows", "194", "True", ""), p("Windows", "193", "False", "openssl/3.2.Z\\nzlib/1.3.1\\n"), p("Windows", "195", "False", ""));
        assert_eq!(binaries(&parse_json(&all).unwrap()), ["package ", "package openssl/3.2.Z zlib/1.3.1"]);
        assert_eq!(binaries(&parse_json(r#"{"x": {"settings": {}, "content": ""}}"#).unwrap()), ["package "]);
        assert_eq!(repository("https://github.com/Arvidn/libtorrent/releases/download/x.tar.gz").as_deref(), Some("github.com/arvidn/libtorrent"));
        assert_eq!((repository("https://github.com/a/b.git#tag=1").as_deref(), repository("https://e.org/a")), (Some("github.com/a/b"), None));
    }

    #[test]
    fn recipes_of_xmake() {
        let lua = r#"
package("vo-amrwbenc")
    set_homepage("https://sourceforge.net/projects/opencore-amr/")
    set_description("VisualOn AMR-WB encoder (3GPP TS 26.173)")
    set_license("Apache-2.0")

    add_urls("https://downloads.sourceforge.net/project/opencore-amr/vo-amrwbenc/vo-amrwbenc-$(version).tar.gz",
             "https://example.org/vo-amrwbenc.git")
    add_versions("0.1.2", "aaaa000000000000000000000000000000000000000000000000000000000000")
    add_versions("0.1.13", "bbbb000000000000000000000000000000000000000000000000000000000000")
    add_deps("cmake", "zlib 1.2.x")
    if is_plat("linux") then
        add_deps("libx11")
    end
"#;
        let f = xmake_recipe("vo-amrwbenc", lua).unwrap();
        assert_eq!((&f.version[..], &f.about[..], &f.license[..]), ("0.1.13", "VisualOn AMR-WB encoder (3GPP TS 26.173)", "Apache-2.0"));
        assert_eq!(f.spec, "https://downloads.sourceforge.net/project/opencore-amr/vo-amrwbenc/vo-amrwbenc-0.1.13.tar.gz#sha256=bbbb000000000000000000000000000000000000000000000000000000000000");
        assert_eq!(f.needs, ["zlib"]);
        let git = "    add_urls(\"https://github.com/a/b.git\")\n    add_versions(\"git:2024.1.1\", \"0123456789012345678901234567890123456789\")\n";
        assert_eq!(xmake_recipe("b", git).unwrap().spec, "https://github.com/a/b.git@2024.1.1#commit=0123456789012345678901234567890123456789");
        assert!(xmake_recipe("c", "    add_urls(\"https://x/$(version).tgz\")").is_none());
    }

    #[test]
    fn the_same_source() {
        let same = |names: &str, theirs: &str, name: &str, ours: &str| same_source(names, theirs, name, &Spec::parse(ours).unwrap());
        // Another release, a mirror, the repository instead of an archive.
        assert!(same("libass", "https://github.com/libass/libass/releases/download/0.17.5/libass-0.17.5.tar.xz#sha256=", "libass", "https://github.com/libass/libass/releases/download/0.17.4/libass-0.17.4.tar.gz"));
        assert!(same("opusfile", "https://ftp.osuosl.org/pub/xiph/releases/opus/opusfile-0.12.tar.gz", "opusfile", "https://github.com/xiph/opusfile.git@v0.12"));
        assert!(same("libtorrent-rasterbar", "https://github.com/arvidn/libtorrent/releases/download/v2.1.3/libtorrent-rasterbar-2.1.3.tar.gz", "libtorrent", "https://github.com/arvidn/libtorrent.git@v2.1.3"));
        // Only the name is the same.
        assert!(!same("json", "https://github.com/a/json/archive/v1.tar.gz", "json", "https://github.com/b/json/archive/v1.tar.gz"));
        assert!(!same("ada", "https://example.org/other-1.0.tar.gz", "ada", "https://example.net/ada-1.0.tar.gz"));
        assert!(!same("zlib", "https://zlib.net/zlib-1.3.tar.gz", "zlib", "conan:zlib/1.3"));
    }

    #[test]
    fn archive_in_dsc() {
        let dsc = "Files:\n x 1 a_1.orig.tar.gz\nChecksums-Sha256:\n 11 2212 libcaca_0.99.beta20-8.dsc\n 22 700 libcaca_0.99.beta20.orig.tar.gz.asc\n 33 729604 libcaca_0.99.beta20.orig.tar.gz\n 44 12212 libcaca_0.99.beta20-8.debian.tar.xz\nHomepage: x\n";
        assert_eq!(orig_archive(dsc), Some(("libcaca_0.99.beta20.orig.tar.gz".into(), "33".into())));
        assert_eq!(orig_archive("Checksums-Sha256:\n 55 9 native_1.tar.xz\n"), Some(("native_1.tar.xz".into(), "55".into())));
        assert_eq!(orig_archive("nothing"), None);
    }
}
