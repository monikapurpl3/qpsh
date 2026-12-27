//! organic's own folder: `~/.qpsh/organic`. Until 0.2.2 it was
//! `%LOCALAPPDATA%\organic`, of which each app from a package (the Claude
//! app, the Store's terminal) has a view of its own: what an agent installed
//! with `-g`, or a project it was allowed to use, the user's own terminal
//! didn't know, and the other way round.
//!
//! What is in the old place is taken along by the first qpsh that sees it.
//! There can be two of it, the app's own and behind it the real one, which
//! an app sees once its own is gone.

use crate::project::{Manifest, MANIFEST};
use crate::value::parse_json;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// What organic gets or makes again when it needs it.
const CACHES: [&str; 7] = ["pkgs", "repodata", "index", "tools", "zig", "vcpkg", "vcpkg-ports.txt"];

/// The folder, after taking along what is in the old place.
pub fn find() -> PathBuf {
    let var = |k| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let old = var("LOCALAPPDATA").map(|d| d.join("organic"));
    match (var("USERPROFILE"), old) {
        (Some(home), old) => {
            let new = home.join(".qpsh").join("organic");
            match old.filter(|o| qcore::is_dir(o)) {
                Some(o) if !take(&o, &new) && !qcore::is_dir(&new) => o,
                _ => new,
            }
        }
        (None, Some(old)) => old,
        (None, None) => std::env::temp_dir().join("organic"),
    }
}

/// Move `old` to `new`, or into it. False if a program from it is running:
/// then the next one tries again.
fn take(old: &Path, new: &Path) -> bool {
    let Some(parent) = new.parent().filter(|p| std::fs::create_dir_all(p).is_ok()) else { return false };
    // One at a time: a build starts many shells at once. The lock goes with
    // the process that has it.
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    let lock = parent.join("organic.moving");
    let mut tries = 0;
    let _lock = loop {
        match std::fs::OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE).open(&lock) {
            Ok(f) => break f,
            Err(_) if tries < 500 => tries += 1,
            Err(_) => return false,
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let part = parent.join("organic.part");
    // One that was interrupted, the app's own, the real one.
    for _ in 0..3 {
        if !qcore::is_dir(&part) {
            if !qcore::is_dir(old) {
                break;
            }
            if std::fs::rename(old, &part).is_err() {
                return false;
            }
        }
        // The build tools have their path in too many places.
        let _ = std::fs::remove_dir_all(part.join("tools"));
        relocate(&part.join("global"), old, new);
        if !qcore::is_dir(new) {
            if std::fs::rename(&part, new).is_err() {
                return false;
            }
        } else {
            merge(&part, new);
        }
    }
    !qcore::is_dir(old)
}

fn merge(from: &Path, to: &Path) {
    let read = |d: &Path| std::fs::read_to_string(d.join("trusted")).unwrap_or_default();
    let (known, more) = (read(to), read(from));
    let id = |l: &str| l.split('\t').next().unwrap_or("").to_string();
    let missing: String = more.lines().filter(|l| l.contains('\t') && !known.lines().any(|k| id(k) == id(l))).map(|l| format!("{l}\n")).collect();
    if !missing.is_empty() {
        use std::io::Write;
        let _ = std::fs::OpenOptions::new().append(true).create(true).open(to.join("trusted")).and_then(|mut f| f.write_all(missing.as_bytes()));
    }
    let _ = std::fs::remove_file(from.join("trusted"));
    for e in std::fs::read_dir(from).into_iter().flatten().flatten() {
        let there = to.join(e.file_name());
        if qcore::file_attrs(&there).is_none() {
            let _ = std::fs::rename(e.path(), there);
        }
    }
    // Global packages in both: the names are kept, for `organic sync -g`.
    let (a, b) = (from.join("global").join(MANIFEST), to.join("global").join(MANIFEST));
    if a.is_file() {
        let (theirs, mut ours) = (Manifest::read(&a), Manifest::read(&b));
        let new: Vec<_> = [("dependencies", &theirs.deps), ("vcpkg", &theirs.vcpkg), ("source", &theirs.source)].into_iter().flat_map(|(t, v)| v.iter().map(move |(n, s)| (t, n.clone(), s.clone()))).filter(|(_, n, _)| !ours.has(n)).collect();
        for (table, name, spec) in &new {
            ours.set_in(table, name, spec);
        }
        if !new.is_empty() {
            if ours.write(&b).is_err() {
                return;
            }
            let names: Vec<&str> = new.iter().map(|(_, n, _)| n.as_str()).collect();
            crate::conda::warn(format!("another app had these global packages: {}; `organic sync -g` installs them here", names.join(", ")));
        }
        let _ = std::fs::remove_dir_all(from.join("global"));
    }
    for c in CACHES {
        let p = from.join(c);
        let _ = if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) };
    }
    // Whatever else somebody put there stays, out of the way.
    if std::fs::remove_dir(from).is_err() {
        let _ = (1..100).map(|n| from.with_file_name(format!("organic.old{n}"))).find(|d| qcore::file_attrs(d).is_none()).map(|d| std::fs::rename(from, d));
    }
}

/// Packages have the path of their environment in some files, put there when
/// they were installed. Change it from `old` to `new`, both organic's own
/// folder, in the global environment `dir`.
fn relocate(dir: &Path, old: &Path, new: &Path) {
    let env = dir.join("env");
    let mut files = Vec::new();
    for e in std::fs::read_dir(env.join("conda-meta")).into_iter().flatten().flatten() {
        let p = e.path();
        // Of a package's files, only those that aren't links to the cache.
        if let Some(v) = p.extension().filter(|x| *x == "json").and_then(|_| std::fs::read_to_string(&p).ok()).and_then(|t| parse_json(&t).ok()) {
            let list = v.get("paths_data").and_then(|d| d.get("paths")).map(|a| a.arr().to_vec()).unwrap_or_default();
            files.extend(list.iter().filter(|f| f.s("path_type") == "copy").map(|f| env.join(f.s("_path"))));
            files.push(p);
        }
    }
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir() && *p != env).collect();
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => dirs.push(e.path()),
                Ok(t) if t.is_file() => files.push(e.path()),
                _ => {}
            }
        }
    }
    let form = |p: &Path, sep: &str| p.to_string_lossy().replace(['/', '\\'], sep);
    for f in files {
        let Ok(mut data) = std::fs::read(&f) else { continue };
        let mut changed = false;
        for sep in ["\\", "/", "\\\\"] {
            let was = form(old, sep);
            if crate::install::find(&data, was.as_bytes()).is_some() {
                if let Some(d) = crate::install::replace_prefix(&data, &was, &form(new, sep), data.contains(&0)) {
                    (data, changed) = (d, true);
                }
            }
        }
        // A new file: the old one may be open, or a link to the cache.
        let part = f.with_extension("organic-part");
        if changed && std::fs::write(&part, data).and_then(|_| std::fs::rename(&part, &f)).is_err() {
            let _ = std::fs::remove_file(&part);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(p: PathBuf, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn folder(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let d = std::env::temp_dir().join(format!("organic-home-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        (d.join("local").join("organic"), d.join(".qpsh").join("organic"), d)
    }

    /// An old folder with a package that has its path in a script, in a
    /// program and in its record.
    fn filled(old: &Path, dep: &str, id: &str) {
        let env = old.join("global/env");
        let path = env.to_string_lossy().replace('/', "\\");
        put(old.join("global").join(MANIFEST), &format!("[dependencies]\n{dep} = \"*\"\n"));
        put(env.join("bin/tool.bat"), &format!("exec {path}/bin/tool.exe {}\n", path.replace('\\', "/")));
        put(env.join("bin/tool.exe"), &format!("MZ\0{path}\\share\0end"));
        put(env.join("bin/linked.txt"), &path);
        put(env.join("conda-meta/tool-1.json"), &format!(r#"{{"name": "tool", "extracted_package_dir": "{}\\pkgs\\tool-1", "paths_data": {{"paths": [{{"_path": "bin/tool.bat", "path_type": "copy"}}, {{"_path": "bin/tool.exe", "path_type": "copy"}}, {{"_path": "bin/linked.txt", "path_type": "hardlink"}}]}}}}"#, old.to_string_lossy().replace('\\', "\\\\")));
        put(old.join("global/source-gnu/lib/pkgconfig/z.pc"), &format!("prefix={}/source-gnu\n", old.join("global").to_string_lossy().replace('\\', "/")));
        put(old.join("trusted"), &format!("{id}\tC:/src/{id}\n"));
        put(old.join("pkgs/tool-1/file"), "x");
        put(old.join("tools/perl/env/file"), "x");
    }

    #[test]
    fn the_old_folder_moves() {
        let (old, new, d) = folder("moves");
        filled(&old, "tool", "1-2-3");
        assert!(take(&old, &new));
        let env = new.join("global/env");
        let path = env.to_string_lossy().replace('/', "\\");
        let read = |p: &str| std::fs::read_to_string(new.join(p)).unwrap();
        assert_eq!(read("global/env/bin/tool.bat"), format!("exec {path}/bin/tool.exe {}\n", path.replace('\\', "/")));
        let exe = read("global/env/bin/tool.exe");
        assert!(exe.starts_with(&format!("MZ\0{path}\\share\0")) && exe.ends_with("\0end"), "{exe:?}");
        assert_eq!(exe.len(), format!("MZ\0{}\\global\\env\\share\0end", old.display()).len());
        assert!(read("global/env/conda-meta/tool-1.json").contains(&format!("{}\\\\pkgs", new.to_string_lossy().replace('\\', "\\\\"))));
        assert!(read("global/env/bin/linked.txt").contains("local"), "a link to the cache was written to");
        assert_eq!(read("global/source-gnu/lib/pkgconfig/z.pc"), format!("prefix={}/source-gnu\n", new.join("global").to_string_lossy().replace('\\', "/")));
        assert!(new.join("pkgs/tool-1/file").is_file() && read("trusted").starts_with("1-2-3\t"));
        assert!(!new.join("tools").exists() && !old.exists());
        assert_eq!(std::fs::read_dir(d.join(".qpsh")).unwrap().count(), 1, "something is left beside it");
        // Again: nothing to do.
        assert!(take(&old, &new));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_second_one_is_merged() {
        let (old, new, d) = folder("merged");
        filled(&old, "tool", "1-2-3");
        assert!(take(&old, &new));
        filled(&old, "other", "4-5-6");
        put(old.join("notes.txt"), "mine");
        put(old.join("vcpkg-ports.txt"), "zlib");
        assert!(take(&old, &new));
        let read = |p: &str| std::fs::read_to_string(new.join(p)).unwrap();
        assert_eq!(read("trusted"), "1-2-3\tC:/src/1-2-3\n4-5-6\tC:/src/4-5-6\n");
        let m = Manifest::read(&new.join("global").join(MANIFEST));
        assert!(m.has("tool") && m.has("other"));
        assert_eq!((read("notes.txt"), read("vcpkg-ports.txt")), ("mine".into(), "zlib".into()));
        assert!(!old.exists());
        assert_eq!(std::fs::read_dir(d.join(".qpsh")).unwrap().count(), 1);
        assert!(crate::conda::take_warnings().iter().any(|w| w.contains("global packages: other;")));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn one_in_use_waits() {
        let (old, new, d) = folder("busy");
        filled(&old, "tool", "1-2-3");
        let f = std::fs::OpenOptions::new().read(true).share_mode(1).open(old.join("global/env/bin/tool.exe")).unwrap();
        assert!(!take(&old, &new) && old.join("trusted").is_file() && !new.exists());
        drop(f);
        assert!(take(&old, &new) && new.join("trusted").is_file());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn many_at_once() {
        let (old, new, d) = folder("many");
        filled(&old, "tool", "1-2-3");
        std::thread::scope(|s| {
            for _ in 0..12 {
                s.spawn(|| assert!(take(&old, &new)));
            }
        });
        let bat = std::fs::read_to_string(new.join("global/env/bin/tool.bat")).unwrap();
        assert!(bat.contains(".qpsh") && !bat.contains("local"), "{bat}");
        assert_eq!(std::fs::read_to_string(new.join("trusted")).unwrap().lines().count(), 1);
        assert_eq!(std::fs::read_dir(d.join(".qpsh")).unwrap().count(), 1);
        std::fs::remove_dir_all(d).unwrap();
    }
}
