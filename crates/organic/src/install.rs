//! Installing conda packages into a prefix: a shared package cache
//! (download, verify, unpack once) and transactions on an environment
//! that keep conda's `conda-meta/` records, so conda/pixi tools can read
//! an organic environment and vice versa.

use crate::archive::{self, Kind};
use crate::net;
use crate::value::{parse_json, to_json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// One package to have in an environment (from the solver or the lock).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    pub name: String,
    pub version: String,
    pub build: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

impl Pin {
    pub fn filename(&self) -> &str {
        self.url.rsplit('/').next().unwrap_or(&self.url)
    }
    pub fn stem(&self) -> &str {
        let f = self.filename();
        f.strip_suffix(".conda").or_else(|| f.strip_suffix(".tar.bz2")).unwrap_or(f)
    }
    pub fn from_record(r: &crate::conda::Record) -> Pin {
        Pin { name: r.name.clone(), version: r.version.clone(), build: r.build.clone(), url: r.url.clone(), sha256: r.sha256.clone(), size: r.size }
    }
}

pub fn pkgs_dir() -> PathBuf {
    crate::conda::cache_root().join("pkgs")
}

/// Is this the plain name of a file? A lock file can have any address.
fn is_file_name(n: &str) -> bool {
    n.len() > 1 && !n.starts_with('.') && n.bytes().all(|c| c.is_ascii_alphanumeric() || b"+-_.!~=".contains(&c))
}

fn safe_join(base: &Path, rel: &str) -> Option<PathBuf> {
    let rel = rel.replace('\\', "/");
    if rel.starts_with('/') || rel.contains(':') || rel.split('/').any(|c| c == "..") {
        return None;
    }
    Some(base.join(rel))
}

fn unpack_tar(tar: &[u8], dest: &Path) -> Result<(), String> {
    let entries = archive::tar_entries(tar)?;
    let mut links: Vec<(PathBuf, String, bool)> = Vec::new();
    for e in &entries {
        let Some(p) = safe_join(dest, &e.path) else { return Err(format!("unsafe path in package: {}", e.path)) };
        match e.kind {
            Kind::Dir => {
                std::fs::create_dir_all(&p).map_err(|x| format!("{}: {x}", p.display()))?;
            }
            Kind::File => {
                if let Some(d) = p.parent() {
                    std::fs::create_dir_all(d).map_err(|x| format!("{}: {x}", d.display()))?;
                }
                std::fs::write(&p, e.data).map_err(|x| format!("{}: {x}", p.display()))?;
            }
            Kind::Symlink => links.push((p, e.link.clone(), true)),
            Kind::Hardlink => links.push((p, e.link.clone(), false)),
        }
    }
    // Links become copies (symlinks need privileges on Windows).
    for (p, target, sym) in links {
        // Within the package, wherever the link says.
        let at = p.parent().filter(|_| sym).unwrap_or(dest);
        let mut src = at.strip_prefix(dest).unwrap_or(Path::new("")).to_path_buf();
        let inside = !target.contains(':') && !target.starts_with(['/', '\\']) && target.split(['/', '\\']).all(|c| match c {
            ".." => src.pop(),
            "" | "." => true,
            c => {
                src.push(c);
                true
            }
        });
        if !inside {
            continue;
        }
        let src = dest.join(src);
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if src.is_file() {
            std::fs::copy(&src, &p).map_err(|x| format!("{}: {x}", p.display()))?;
        }
    }
    Ok(())
}

/// Unpack a downloaded package archive into `dest`.
pub fn unpack(filename: &str, data: &[u8], dest: &Path) -> Result<(), String> {
    if filename.ends_with(".conda") {
        for (name, member) in archive::zip_entries(data)? {
            if name.ends_with(".tar.zst") && (name.starts_with("pkg-") || name.starts_with("info-")) {
                unpack_tar(&crate::zstd::decompress(&member)?, dest)?;
            }
        }
        Ok(())
    } else if filename.ends_with(".tar.bz2") {
        unpack_tar(&crate::bzip2::decompress(data)?, dest)
    } else {
        Err(format!("unknown package format: {filename}"))
    }
}

/// Make sure the package is in the cache; returns its directory.
pub fn fetch(pin: &Pin, log: &dyn Fn(&str)) -> Result<PathBuf, String> {
    if !is_file_name(pin.filename()) {
        return Err(format!("{}: not a package's name", crate::value::plain_text(&pin.url)));
    }
    let dir = pkgs_dir().join(pin.stem());
    let marker = dir.join(".organic-ok");
    if pin.sha256.is_empty() {
        return Err(format!("{}: the channel lists no SHA-256 for it, so the download can't be checked", pin.filename()));
    }
    if std::fs::read_to_string(&marker).is_ok_and(|s| s.trim() == pin.sha256) {
        return Ok(dir);
    }
    log(&format!("downloading {} {} ({})", pin.name, pin.version, human(pin.size)));
    let data = net::fetch(&pin.url)?;
    if net::hex(&net::sha256(&data)) != pin.sha256 {
        return Err(format!("{}: checksum mismatch (download corrupted?)", pin.filename()));
    }
    let tmp = pkgs_dir().join(format!("{}.partial-{}", pin.stem(), std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    if let Err(e) = unpack(pin.filename(), &data, &tmp) {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(format!("{}: {e}", pin.filename()));
    }
    let _ = std::fs::write(tmp.join(".organic-ok"), &pin.sha256);
    let _ = std::fs::remove_dir_all(&dir);
    if std::fs::rename(&tmp, &dir).is_err() {
        // Another process unpacked it meanwhile.
        let _ = std::fs::remove_dir_all(&tmp);
        if !marker.exists() {
            return Err(format!("cannot move {} into the package cache", pin.stem()));
        }
    }
    Ok(dir)
}

pub fn human(n: u64) -> String {
    if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1u64 << 20) as f64)
    } else if n >= 1024 {
        format!("{} KB", n / 1024)
    } else {
        format!("{n} B")
    }
}

// ------------------------------------------------------------ environments

pub struct Installed {
    pub name: String,
    pub version: String,
    pub build: String,
    pub filename: String,
    pub url: String,
    pub sha256: String,
    pub files: Vec<String>,
    meta: PathBuf,
}

pub struct Env {
    pub prefix: PathBuf,
}

/// CMake and pkg-config files that pass `-ignore:NNNN` on to whoever links
/// the library (abseil's, and so re2's and protobuf's): Microsoft's linker
/// takes it as "don't show this warning", clang++ as an unknown argument
/// that stops the build. The same text without it, if there is any.
fn without_ignore(data: &[u8]) -> Option<Vec<u8>> {
    let t = std::str::from_utf8(data).ok()?;
    let mut out = String::new();
    let mut rest = t;
    while let Some(i) = rest.find("ignore:") {
        let digits = rest[i + 7..].bytes().take_while(u8::is_ascii_digit).count();
        let (mut before, mut after) = (&rest[..i], &rest[i + 7 + digits..]);
        let flag = before.strip_suffix(['-', '/']).filter(|b| digits > 0 && b.ends_with([';', ' ', '"', ':']));
        let Some(b) = flag else {
            out.push_str(&rest[..i + 7]);
            rest = &rest[i + 7..];
            continue;
        };
        before = b;
        if let (Some(b), Some(a)) = (before.strip_suffix("$<LINK_ONLY:"), after.strip_prefix('>')) {
            (before, after) = (b.strip_suffix('\\').unwrap_or(b), a);
        }
        // One separator goes with it.
        match before.strip_suffix([';', ' ']) {
            Some(b) => before = b,
            None => after = after.strip_prefix(';').unwrap_or(after),
        }
        out.push_str(before);
        rest = after;
    }
    if out.is_empty() && rest.len() == t.len() {
        return None;
    }
    out.push_str(rest);
    (out.len() != t.len()).then(|| out.into_bytes())
}

/// An environment's folder as it is written into a file: in text with `/`, as
/// conda does, since a `\` is an escape in many of them (qt.conf, CMake's).
fn in_text(prefix: &str, binary: bool) -> String {
    if binary { prefix.to_string() } else { prefix.replace('\\', "/") }
}

/// Prefix-placeholder replacement for one file.
pub(crate) fn replace_prefix(data: &[u8], placeholder: &str, prefix: &str, binary: bool) -> Option<Vec<u8>> {
    let mut out = data.to_vec();
    if binary {
        let (ph, new) = (placeholder.as_bytes(), prefix.as_bytes());
        if new.len() > ph.len() {
            return None;
        }
        let mut i = 0;
        while let Some(pos) = find(&out[i..], ph).map(|p| p + i) {
            // Replace within this NUL-terminated string and pad it.
            let end = out[pos..].iter().position(|&b| b == 0).map(|e| pos + e).unwrap_or(out.len());
            let seg = out[pos..end].to_vec();
            let mut rep = Vec::with_capacity(seg.len());
            let mut j = 0;
            while j < seg.len() {
                if seg[j..].starts_with(ph) {
                    rep.extend_from_slice(new);
                    j += ph.len();
                } else {
                    rep.push(seg[j]);
                    j += 1;
                }
            }
            rep.resize(seg.len(), 0);
            out[pos..end].copy_from_slice(&rep);
            i = end.max(pos + 1);
        }
        return Some(out);
    }
    for (old, new) in [(placeholder.to_string(), prefix.to_string()), (placeholder.replace('\\', "/"), prefix.replace('\\', "/"))] {
        if old.is_empty() {
            continue;
        }
        let mut res = Vec::with_capacity(out.len());
        let mut i = 0;
        while let Some(p) = find(&out[i..], old.as_bytes()) {
            res.extend_from_slice(&out[i..i + p]);
            res.extend_from_slice(new.as_bytes());
            i += p + old.len();
        }
        res.extend_from_slice(&out[i..]);
        out = res;
    }
    Some(out)
}

/// The builder's folder in a script that conda doesn't know to have one,
/// since it is written the Unix way: `/d/bld/NAME_123/_h_env` (gettext's
/// autopoint). Returns the script with this environment's instead.
fn unix_prefix(data: &[u8], prefix: &str) -> Option<Vec<u8>> {
    let t = std::str::from_utf8(data).ok().filter(|t| t.starts_with("#!"))?;
    let end = t.find("/_h_env").map(|i| i + 7).or_else(|| t.find("/h_env").map(|i| i + 6))?;
    let start = t[..end].rfind(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '=' | ':' | ';' | '(')).map_or(0, |i| i + 1);
    let old = &t[start..end];
    let b = old.as_bytes();
    let drive = b.len() > 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b'/';
    drive.then(|| t.replace(old, &prefix.replace('\\', "/")).into_bytes())
}

pub(crate) fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    h.windows(n.len()).position(|w| w == n)
}

struct PathEntry {
    path: String,
    placeholder: Option<String>,
    binary: bool,
    softlink: bool,
}

fn package_paths(pkg: &Path) -> Vec<PathEntry> {
    if let Ok(t) = std::fs::read_to_string(pkg.join("info/paths.json")) {
        if let Ok(v) = parse_json(&t) {
            return v
                .get("paths")
                .map(|p| p.arr())
                .unwrap_or(&[])
                .iter()
                .map(|e| PathEntry {
                    path: e.s("_path").to_string(),
                    placeholder: e.get("prefix_placeholder").and_then(|x| x.str()).map(|s| s.to_string()),
                    binary: e.s("file_mode") == "binary",
                    softlink: e.s("path_type") == "softlink",
                })
                .filter(|e| !e.path.is_empty())
                .collect();
        }
    }
    // Old packages: info/files plus info/has_prefix.
    let mut prefixed: Vec<(String, String, bool)> = Vec::new();
    if let Ok(t) = std::fs::read_to_string(pkg.join("info/has_prefix")) {
        for l in t.lines() {
            let parts: Vec<&str> = l.split_whitespace().collect();
            match parts.as_slice() {
                [ph, mode, path] => prefixed.push((path.to_string(), ph.trim_matches('"').to_string(), *mode == "binary")),
                [path] => prefixed.push((path.to_string(), String::new(), false)),
                _ => {}
            }
        }
    }
    std::fs::read_to_string(pkg.join("info/files"))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let pf = prefixed.iter().find(|(p, _, _)| p == l);
            PathEntry { path: l.to_string(), placeholder: pf.map(|(_, ph, _)| ph.clone()).filter(|s| !s.is_empty()), binary: pf.is_some_and(|x| x.2), softlink: false }
        })
        .collect()
}

impl Env {
    pub fn new(prefix: PathBuf) -> Env {
        Env { prefix }
    }

    fn meta(&self) -> PathBuf {
        self.prefix.join("conda-meta")
    }

    pub fn installed(&self) -> Vec<Installed> {
        let mut v = Vec::new();
        let Ok(rd) = std::fs::read_dir(self.meta()) else { return v };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let Ok(t) = std::fs::read_to_string(&p) else { continue };
            let Ok(j) = parse_json(&t) else { continue };
            v.push(Installed {
                name: j.s("name").to_string(),
                version: j.s("version").to_string(),
                build: j.s("build").to_string(),
                filename: j.s("fn").to_string(),
                url: j.s("url").to_string(),
                sha256: j.s("sha256").to_string(),
                files: j.get("files").map(|f| f.strs()).unwrap_or_default(),
                meta: p,
            });
        }
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    fn unlink(&self, inst: &Installed, others: &std::collections::HashSet<String>) {
        let mut dirs: Vec<PathBuf> = Vec::new();
        for f in &inst.files {
            // Another package owns this path too (it replaced ours).
            if others.contains(&f.to_ascii_lowercase()) {
                continue;
            }
            if let Some(p) = safe_join(&self.prefix, f) {
                let _ = std::fs::remove_file(&p);
                if let Some(d) = p.parent() {
                    dirs.push(d.to_path_buf());
                }
            }
        }
        // Remove directories left empty, deepest first.
        dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        dirs.dedup();
        for d in dirs {
            let mut cur = Some(d);
            while let Some(c) = cur {
                if c == self.prefix || std::fs::remove_dir(&c).is_err() {
                    break;
                }
                cur = c.parent().map(|p| p.to_path_buf());
            }
        }
        let _ = std::fs::remove_file(&inst.meta);
    }

    fn link(&self, pin: &Pin, pkg: &Path, warnings: &Mutex<Vec<String>>) -> Result<(), String> {
        let is_config = |p: &str| p.ends_with(".cmake") || p.ends_with(".pc");
        let prefix_str = self.prefix.to_string_lossy().replace('/', "\\");
        let mut files = Vec::new();
        let mut paths_data = Vec::new();
        for e in package_paths(pkg) {
            if e.path.starts_with("info/") {
                continue;
            }
            let Some(src) = safe_join(pkg, &e.path) else { continue };
            let Some(dst) = safe_join(&self.prefix, &e.path) else { continue };
            if let Some(d) = dst.parent() {
                std::fs::create_dir_all(d).map_err(|x| format!("{}: {x}", d.display()))?;
            }
            if dst.exists() {
                let _ = std::fs::remove_file(&dst);
            }
            let mut kind = "hardlink";
            match &e.placeholder {
                Some(ph) => {
                    let data = std::fs::read(&src).map_err(|x| format!("{}: {x}", src.display()))?;
                    let out = match replace_prefix(&data, ph, &in_text(&prefix_str, e.binary), e.binary) {
                        Some(o) => o,
                        None => {
                            // Debug databases keep the build path; harmless.
                            if !e.path.ends_with(".pdb") {
                                warnings.lock().unwrap().push(format!("{}: {} keeps its build path (the environment's path is longer)", pin.name, e.path));
                            }
                            data
                        }
                    };
                    let out = if is_config(&e.path) { without_ignore(&out).unwrap_or(out) } else { out };
                    std::fs::write(&dst, out).map_err(|x| format!("{}: {x}", dst.display()))?;
                    kind = "copy";
                }
                None if is_config(&e.path) && std::fs::read(&src).ok().and_then(|d| without_ignore(&d)).is_some_and(|d| std::fs::write(&dst, d).is_ok()) => {
                    kind = "copy";
                }
                None if e.path.starts_with("Library/bin/") && dst.extension().is_none() && std::fs::read(&src).ok().and_then(|d| unix_prefix(&d, &prefix_str)).is_some_and(|d| std::fs::write(&dst, d).is_ok()) => {
                    kind = "copy";
                }
                None if e.softlink || std::fs::hard_link(&src, &dst).is_err() => {
                    std::fs::copy(&src, &dst).map_err(|x| format!("{}: {x}", dst.display()))?;
                    kind = "copy";
                }
                None => {}
            }
            files.push(e.path.clone());
            paths_data.push(Value::Obj(vec![("_path".into(), Value::Str(e.path.clone())), ("path_type".into(), Value::Str(kind.into()))]));
        }
        // Add the name builds use when nothing has it.
        for f in files.clone() {
            let gnu = gnu_name(&f).filter(|(_, others)| !others.iter().any(|o| files.iter().any(|x| x.eq_ignore_ascii_case(o)))).map(|(n, _)| n).filter(|_| is_import_library(&self.prefix.join(&f)));
            let Some(alias) = usual_name(&f).or(gnu) else { continue };
            let (src, dst) = (self.prefix.join(&f), self.prefix.join(&alias));
            if dst.exists() || files.iter().any(|x| x.eq_ignore_ascii_case(&alias)) {
                continue;
            }
            if std::fs::hard_link(&src, &dst).is_ok() || std::fs::copy(&src, &dst).is_ok() {
                files.push(alias.clone());
                paths_data.push(Value::Obj(vec![("_path".into(), Value::Str(alias)), ("path_type".into(), Value::Str("hardlink".into()))]));
            }
        }
        // The record: info/index.json plus where it came from.
        let mut rec = std::fs::read_to_string(pkg.join("info/index.json")).ok().and_then(|t| parse_json(&t).ok()).unwrap_or(Value::Obj(vec![]));
        let channel = pin.url.rsplitn(3, '/').nth(2).unwrap_or("").to_string();
        rec.set("fn", Value::Str(pin.filename().to_string()));
        rec.set("url", Value::Str(pin.url.clone()));
        rec.set("channel", Value::Str(channel));
        rec.set("sha256", Value::Str(pin.sha256.clone()));
        rec.set("size", Value::Int(pin.size as i64));
        rec.set("files", Value::Arr(files.into_iter().map(Value::Str).collect()));
        rec.set("paths_data", Value::Obj(vec![("paths".into(), Value::Arr(paths_data)), ("paths_version".into(), Value::Int(1))]));
        rec.set("extracted_package_dir", Value::Str(pkg.to_string_lossy().into_owned()));
        rec.set("link", Value::Obj(vec![("source".into(), Value::Str(pkg.to_string_lossy().into_owned())), ("type".into(), Value::Int(1))]));
        rec.set("requested_spec", Value::Str(String::new()));
        let meta = self.meta().join(format!("{}.json", pin.stem()));
        std::fs::write(&meta, to_json(&rec)).map_err(|x| format!("{}: {x}", meta.display()))?;
        Ok(())
    }

    /// Make the environment contain exactly `want`. Returns (added,
    /// removed) names.
    pub fn apply(&self, want: &[Pin], command: &str, log: &dyn Fn(&str)) -> Result<(Vec<String>, Vec<String>), String> {
        std::fs::create_dir_all(self.meta()).map_err(|e| format!("{}: {e}", self.meta().display()))?;
        let installed = self.installed();
        let keep = |i: &Installed| want.iter().any(|w| w.filename() == i.filename && (w.sha256.is_empty() || i.sha256.is_empty() || w.sha256 == i.sha256));
        let to_add: Vec<&Pin> = want.iter().filter(|w| !installed.iter().any(|i| i.filename == w.filename() && keep(i))).collect();
        let to_remove: Vec<&Installed> = installed.iter().filter(|i| !keep(i)).collect();
        // Fetch everything first: nothing changes if a download fails.
        let dirs: Mutex<Vec<(usize, PathBuf)>> = Mutex::new(Vec::new());
        let errors: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let next = Mutex::new(0usize);
        // Workers report progress through a channel; this thread prints.
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        std::thread::scope(|s| {
            for _ in 0..6.min(to_add.len().max(1)) {
                let tx = tx.clone();
                let (next, dirs, errors, to_add) = (&next, &dirs, &errors, &to_add);
                s.spawn(move || loop {
                    let i = {
                        let mut n = next.lock().unwrap();
                        let i = *n;
                        *n += 1;
                        i
                    };
                    if i >= to_add.len() {
                        break;
                    }
                    match fetch(to_add[i], &|m: &str| {
                        let _ = tx.send(m.to_string());
                    }) {
                        Ok(d) => dirs.lock().unwrap().push((i, d)),
                        Err(e) => errors.lock().unwrap().push(e),
                    }
                });
            }
            drop(tx);
            for m in rx {
                log(&m);
            }
        });
        let errors = errors.into_inner().unwrap();
        if !errors.is_empty() {
            return Err(errors.join("\n"));
        }
        let mut dirs = dirs.into_inner().unwrap();
        dirs.sort();
        for (i, d) in &dirs {
            let idx = std::fs::read_to_string(d.join("info/index.json")).ok().and_then(|t| parse_json(&t).ok());
            if idx.as_ref().is_some_and(|v| v.s("noarch") == "python") {
                return Err(format!("{} is a Python package; install it with pip/uv (or use pixi)", to_add[*i].name));
            }
        }
        // Files that packages staying in the environment still own.
        let staying: std::collections::HashSet<String> = installed.iter().filter(|i| keep(i)).flat_map(|i| i.files.iter().map(|f| f.to_ascii_lowercase())).collect();
        for r in &to_remove {
            self.unlink(r, &staying);
        }
        let warnings = Mutex::new(Vec::new());
        for (i, d) in &dirs {
            self.link(to_add[*i], d, &warnings)?;
        }
        for w in warnings.into_inner().unwrap() {
            log(&format!("warning: {w}"));
        }
        // conda-meta/history, as conda writes it.
        if !to_add.is_empty() || !to_remove.is_empty() {
            let mut h = String::new();
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            h.push_str(&format!("==> {} <==\n# cmd: {command}\n# conda version: organic {}\n", fmt_time(now), crate::VERSION));
            for r in &to_remove {
                h.push_str(&format!("-{}\n", r.filename.trim_end_matches(".conda").trim_end_matches(".tar.bz2")));
            }
            for a in &to_add {
                h.push_str(&format!("+{}\n", a.stem()));
            }
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.meta().join("history")) {
                let _ = f.write_all(h.as_bytes());
            }
        }
        Ok((to_add.iter().map(|p| p.name.clone()).collect(), to_remove.iter().map(|r| r.name.clone()).collect()))
    }
}

/// UTC "YYYY-MM-DD HH:MM:SS".
pub fn fmt_time(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// The name builds use for a file that packages call something else.
/// Unix-style `-lfoo` means foo.lib to MSVC, but many packages ship
/// libfoo.lib; winflexbison calls its programs win_bison and win_flex.
fn usual_name(f: &str) -> Option<String> {
    if let Some(p) = f.strip_prefix("Library/bin/win_") {
        return matches!(p, "bison.exe" | "flex.exe").then(|| format!("Library/bin/{p}"));
    }
    let rest = f.strip_prefix("Library/lib/")?;
    let lib = !rest.contains('/') && rest.len() >= 8 && rest.get(..3)?.eq_ignore_ascii_case("lib") && rest.to_ascii_lowercase().ends_with(".lib");
    lib.then(|| format!("Library/lib/{}", &rest[3..]))
}

/// What MinGW calls the import library `z.lib`, and what else would do in its place.
/// gcc's linker takes z.lib for `-lz` as well, but libtool only looks for `libz.*`, and
/// without one it makes static libraries only.
fn gnu_name(f: &str) -> Option<(String, [String; 2])> {
    let stem = f.strip_prefix("Library/lib/")?.strip_suffix(".lib")?;
    let ok = !stem.is_empty() && !stem.contains('/') && !stem.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("lib"));
    ok.then(|| (format!("Library/lib/lib{stem}.dll.a"), [format!("Library/lib/lib{stem}.lib"), format!("Library/lib/lib{stem}.a")]))
}

/// Whether a library is one for a DLL: after the tables of names and three objects that
/// describe the DLL, its members are short records instead of code.
fn is_import_library(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let look = || -> std::io::Result<bool> {
        let mut f = std::fs::File::open(path)?;
        let mut magic = [0; 8];
        f.read_exact(&mut magic)?;
        let mut at = 8;
        for _ in 0..if magic == *b"!<arch>\n" { 12 } else { 0 } {
            let mut head = [0; 64];
            f.seek(SeekFrom::Start(at))?;
            f.read_exact(&mut head)?;
            if head[60..] == [0, 0, 0xFF, 0xFF] {
                return Ok(true);
            }
            let Some(size) = std::str::from_utf8(&head[48..58]).ok().and_then(|s| s.trim().parse::<u64>().ok()) else { break };
            at += 60 + size + size % 2;
        }
        Ok(false)
    };
    look().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_libraries_get_mingws_name() {
        let n = |f| gnu_name(f).map(|(n, _)| n).unwrap_or_default();
        assert_eq!(n("Library/lib/z.lib"), "Library/lib/libz.dll.a");
        for f in ["Library/lib/libpng16.lib", "Library/lib/cmake/z.lib", "Library/lib/z.a", "Library/bin/z.lib", "Library/lib/.lib"] {
            assert_eq!(n(f), "", "{f}");
        }
        let member = |name: &str, data: &[u8]| {
            let mut m = format!("{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n", 0, "", "", 0, data.len()).into_bytes();
            m.extend_from_slice(data);
            m.resize(m.len() + m.len() % 2, b'\n');
            m
        };
        let file = std::env::temp_dir().join(format!("organic-import-{}.lib", std::process::id()));
        let is = |members: &[Vec<u8>]| {
            std::fs::write(&file, [b"!<arch>\n".to_vec(), members.concat()].concat()).unwrap();
            is_import_library(&file)
        };
        let (table, object) = (member("/", &[0; 7]), member("x.obj/", &[0x64, 0x86, 1, 0, 0]));
        assert!(is(&[table.clone(), table.clone(), object.clone(), member("z.dll/", &[0, 0, 0xFF, 0xFF, 0, 0])]));
        assert!(!is(&[table, object.clone(), object]));
        assert!(!is(&[]));
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn names_of_packages() {
        let get = |url: &str| fetch(&Pin { name: "x".into(), version: "1".into(), build: "0".into(), url: url.into(), sha256: "00".into(), size: 1 }, &|_| {});
        for bad in ["https://127.0.0.1:9/..\\\\..\\\\x.conda", "https://127.0.0.1:9/a:b.conda", "https://127.0.0.1:9/", "https://127.0.0.1:9/.."] {
            assert!(get(bad).unwrap_err().ends_with("not a package's name"), "{bad}");
        }
    }

    #[test]
    fn usual_names() {
        let n = |f| usual_name(f).unwrap_or_default();
        assert_eq!(n("Library/lib/libmp3lame.lib"), "Library/lib/mp3lame.lib");
        assert_eq!(n("Library/bin/win_bison.exe"), "Library/bin/bison.exe");
        for f in ["Library/lib/z.lib", "Library/lib/lib.lib", "Library/lib/cmake/libx.lib", "Library/bin/win_x.exe", "Library/lib/üüü.lib"] {
            assert_eq!(n(f), "", "{f}");
        }
    }

    #[test]
    fn no_hash_no_install() {
        let pin = Pin { name: "x".into(), version: "1".into(), build: "0".into(), url: "https://localhost:1/win-64/x-1-0.conda".into(), sha256: String::new(), size: 1 };
        assert!(fetch(&pin, &|_| panic!("must not download")).unwrap_err().contains("lists no SHA-256"));
    }

    #[test]
    fn ignore_flags() {
        let f = |s: &str| without_ignore(s.as_bytes()).map(|b| String::from_utf8(b).unwrap());
        assert_eq!(f("L \"absl::dll;-ignore:4221\"\nM \"-ignore:4221;x\"\n").as_deref(), Some("L \"absl::dll\"\nM \"x\"\n"));
        assert_eq!(f("L \"absl::dll;\\$<LINK_ONLY:-ignore:4221>\"\n").as_deref(), Some("L \"absl::dll\"\n"));
        assert_eq!(f("Libs: -L${libdir}  -ignore:4221\n").as_deref(), Some("Libs: -L${libdir} \n"));
        assert_eq!(f("Libs: /ignore:4221 -lx\n").as_deref(), Some("Libs: -lx\n"));
        assert_eq!(f("# signore:12, -ignore:me\n"), None);
        assert_eq!(f("nothing"), None);
    }

    #[test]
    fn prefix_replacement() {
        let ph = "D:\\bld\\pkg_h_env";
        let t = b"prefix=D:/bld/pkg_h_env/Library\nx=D:\\bld\\pkg_h_env\\bin\n";
        let out = replace_prefix(t, ph, &in_text("C:\\proj\\.organic\\env", false), false).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "prefix=C:/proj/.organic/env/Library\nx=C:/proj/.organic/env\\bin\n");
        let s = b"#!/bin/sh\nprefix=\"/d/bld/gettext-split_178/_h_env/Library\"\nx=/d/bld/gettext-split_178/_h_env/y\n";
        assert_eq!(unix_prefix(s, r"C:\p\env").unwrap(), b"#!/bin/sh\nprefix=\"C:/p/env/Library\"\nx=C:/p/env/y\n");
        assert_eq!(unix_prefix(b"#!/bin/sh\necho /_h_env\n", "C:/p"), None);
        let b = b"\x00abc/ph_long_placeholder/lib\x00tail";
        let out = replace_prefix(b, "/ph_long_placeholder", "/p", true).unwrap();
        assert_eq!(&out, b"\x00abc/p/lib\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00tail");
        assert_eq!(fmt_time(0), "1970-01-01 00:00:00");
        assert_eq!(fmt_time(1_765_000_000), "2025-12-06 05:46:40");
    }
}
