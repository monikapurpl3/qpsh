//! Libraries that are on this PC already: from an installer, a zip that
//! somebody unpacked, scoop, an SDK. What a developer has isn't downloaded or
//! built a second time.
//!
//! No product is known by name here. Windows says what is installed and where,
//! environment variables point to SDKs, and a folder counts when it has
//! headers and libraries. What they are called, and their version, is in the
//! CMake and pkg-config files that came with them.

use crate::conda::Version;
use crate::toolchain::Family;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// A folder with headers and libraries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kit {
    pub root: PathBuf,
    /// Under `root`: where the headers are (may be empty: in it), and the
    /// libraries.
    pub include: String,
    pub lib: String,
    /// What is in it, with the version where that is known.
    pub names: Vec<(String, String)>,
}

/// The file in a project's `.organic` that says what is used from this PC:
/// `NAME`, root, include and lib, with tabs in between.
const USED: &str = "installed";

// ------------------------------------------------------------ where to look

/// Every folder that may be one or have some below it, and how far down.
fn places(env: &[(String, String)]) -> Vec<(PathBuf, usize)> {
    let get = |k: &str| env.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone()).filter(|v| !v.is_empty());
    let folder = |v: &str| qcore::is_windows_absolute(v) && v.len() > 3 && !v.contains(';') && qcore::is_dir(Path::new(v));
    let mut out: Vec<(PathBuf, usize)> = Vec::new();
    // VULKAN_SDK, BOOST_ROOT, and whatever else an SDK sets.
    for (k, v) in env {
        let k = k.to_ascii_uppercase();
        let says = ["_ROOT", "_DIR", "_HOME", "_SDK", "_PATH", "DIR", "ROOT"].iter().any(|e| k.ends_with(e)) || k.ends_with("SDK");
        if says && !k.starts_with("CONDA") && !k.starts_with("VCPKG") && !k.starts_with("MSYS") && folder(v) {
            out.push((PathBuf::from(v), 0));
        }
    }
    out.extend(registry::installed().into_iter().filter(|d| folder(d)).map(|d| (PathBuf::from(d), 2)));
    let scoop = get("SCOOP").or_else(|| Some(format!("{}\\scoop", get("USERPROFILE")?)));
    for d in scoop.into_iter().chain(get("ProgramData").map(|d| format!("{d}\\scoop"))) {
        out.extend(children(&Path::new(&d).join("apps")).into_iter().map(|a| (a.join("current"), 0)));
    }
    for d in ["ProgramW6432", "ProgramFiles"].iter().filter_map(|k| get(k)) {
        out.extend(children(Path::new(&d)).into_iter().map(|d| (d, 1)));
    }
    // What was unpacked to C:\\NAME or C:\\local\\NAME.
    let drive = format!("{}\\", get("SystemDrive").unwrap_or("C:".into()));
    for d in children(Path::new(&drive)) {
        let n = d.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if !n.starts_with(['$', '.']) && !n.starts_with("program") && !matches!(n.as_str(), "windows" | "users" | "recovery" | "perflogs" | "system volume information") {
            out.push((d, 2));
        }
    }
    out
}

fn children(d: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(d).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink())).map(|e| e.path()).collect();
    v.sort();
    v
}

/// Names of what Windows' list of programs says, for everybody and this user.
mod registry {
    type Key = *mut core::ffi::c_void;
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(key: Key, sub: *const u16, options: u32, access: u32, out: *mut Key) -> i32;
        fn RegEnumKeyExW(key: Key, i: u32, name: *mut u16, len: *mut u32, reserved: *mut u32, class: *mut u16, class_len: *mut u32, time: *mut u64) -> i32;
        fn RegGetValueW(key: Key, sub: *const u16, value: *const u16, flags: u32, kind: *mut u32, data: *mut core::ffi::c_void, len: *mut u32) -> i32;
        fn RegCloseKey(key: Key) -> i32;
    }

    /// The folders programs were installed to (`InstallLocation`).
    pub fn installed() -> Vec<String> {
        const LOCAL_MACHINE: usize = 0x8000_0002;
        const CURRENT_USER: usize = 0x8000_0001;
        const KEY_READ: u32 = 0x2_0019;
        const RRF_RT_REG_SZ: u32 = 2;
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let mut out = Vec::new();
        // (A 32-bit installer writes to the second one, also for 64-bit files.)
        for (root, sub) in [
            (LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
            (LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
            (CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        ] {
            // SAFETY: buffers with their lengths, and a key that is closed.
            unsafe {
                let mut key: Key = std::ptr::null_mut();
                if RegOpenKeyExW(root as isize as i32 as isize as Key, wide(sub).as_ptr(), 0, KEY_READ, &mut key) != 0 {
                    continue;
                }
                for i in 0.. {
                    let (mut name, mut n) = ([0u16; 256], 256u32);
                    use std::ptr::null_mut;
                    if RegEnumKeyExW(key, i, name.as_mut_ptr(), &mut n, null_mut(), null_mut(), null_mut(), null_mut()) != 0 {
                        break;
                    }
                    let (mut v, mut len) = ([0u16; 1024], 2048u32);
                    if RegGetValueW(key, name.as_ptr(), wide("InstallLocation").as_ptr(), RRF_RT_REG_SZ, null_mut(), v.as_mut_ptr().cast(), &mut len) == 0 {
                        let s = String::from_utf16_lossy(&v[..(len as usize / 2).saturating_sub(1)]);
                        out.push(s.trim_matches(['"', ' ']).trim_end_matches(['\\', '/']).to_string());
                    }
                }
                RegCloseKey(key);
            }
        }
        out.retain(|d| !d.is_empty());
        out.sort();
        out.dedup();
        out
    }
}

// ------------------------------------------------------------ what counts

fn listing(d: &Path) -> Vec<String> {
    std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
}

fn ends(n: &str, e: &str) -> bool {
    n.len() > e.len() && n.is_char_boundary(n.len() - e.len()) && n[n.len() - e.len()..].eq_ignore_ascii_case(e)
}

/// A folder's libraries: where, if they are for this family of compilers.
fn lib_dir(root: &Path, all: &[String], family: Family) -> Option<String> {
    // `lib`, or one for a compiler or processor: lib64, lib64-msvc-14.3.
    let mut dirs: Vec<&String> = all.iter().filter(|n| n.to_ascii_lowercase().starts_with("lib") && !["32", "86", "arm"].iter().any(|o| n.to_ascii_lowercase().contains(o)) && qcore::is_dir(&root.join(n))).collect();
    dirs.sort_by(|a, b| Version::parse(b).cmp(&Version::parse(a)).then(b.cmp(a)));
    dirs.sort_by_key(|n| !n.eq_ignore_ascii_case("lib"));
    let fits = |n: &str| {
        let files = listing(&root.join(n));
        let msvc = files.iter().any(|f| ends(f, ".lib"));
        let gnu = files.iter().any(|f| ends(f, ".a"));
        if family.mingw() { gnu } else { msvc && !files.iter().any(|f| ends(f, ".dll.a")) }
    };
    dirs.into_iter().find(|n| fits(n)).cloned()
}

/// Where the headers are: `include`, or the folder itself (`boost/version.hpp`).
fn include_dir(root: &Path, all: &[String]) -> Option<String> {
    if let Some(i) = all.iter().find(|n| n.eq_ignore_ascii_case("include")).filter(|n| qcore::is_dir(&root.join(n))) {
        return Some(i.clone());
    }
    let header = |n: &String| [".h", ".hpp"].iter().any(|e| ends(n, e));
    let has = |n: &&String| !n.to_ascii_lowercase().starts_with("lib") && !["src", "doc", "docs", "tests", "test", "examples", "tools", "libs"].contains(&n.to_ascii_lowercase().as_str()) && listing(&root.join(n)).iter().any(header);
    all.iter().take(60).any(|n| has(&n)).then(String::new)
}

/// What is installed there by its own account.
pub fn names_in(root: &Path, lib: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut add = |n: &str, v: String| {
        if !out.iter().any(|(o, _)| o.eq_ignore_ascii_case(n)) {
            out.push((n.to_string(), v));
        }
    };
    for d in [root.join(lib).join("pkgconfig"), root.join("share/pkgconfig")] {
        for f in listing(&d) {
            if let Some(n) = f.strip_suffix(".pc") {
                let t = std::fs::read_to_string(d.join(&f)).unwrap_or_default();
                add(n, t.lines().find_map(|l| l.strip_prefix("Version:")).map(|v| v.trim().to_string()).unwrap_or_default());
            }
        }
    }
    // `lib/cmake/NAME/NAMEConfig.cmake` or `name-config.cmake`, also in
    // share/NAME and in the folder's own `cmake`.
    let at = [root.join(lib).join("cmake"), root.join("share/cmake"), root.join("share"), root.join("cmake")];
    for d in at.iter().flat_map(|d| children(d)).chain([root.join("cmake"), root.join(lib).join("cmake")]) {
        let files = listing(&d);
        for f in &files {
            let Some((n, end)) = f.strip_suffix("Config.cmake").map(|n| (n, "ConfigVersion.cmake")).or_else(|| f.strip_suffix("-config.cmake").map(|n| (n, "-config-version.cmake"))) else { continue };
            // (Qt's includes another file, which has it.)
            let own = format!("{n}{end}");
            let other = files.iter().filter(|f| **f != own && f.starts_with(&own[..own.len() - 6]));
            let v = std::iter::once(&own).chain(other).map(|f| cmake_version(&std::fs::read_to_string(d.join(f)).unwrap_or_default())).find(|v| !v.is_empty());
            add(n, v.unwrap_or_default());
        }
    }
    out
}

/// `set(PACKAGE_VERSION "1.90.0")`
fn cmake_version(t: &str) -> String {
    let v = t.match_indices("PACKAGE_VERSION ").map(|(i, _)| t[i + 16..].trim_start_matches(['"', ' '])).find(|v| v.starts_with(|c: char| c.is_ascii_digit())).unwrap_or("");
    v[..v.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.')).unwrap_or(v.len())].to_string()
}

fn kit(root: &Path, family: Family) -> Option<Kit> {
    let all = listing(root);
    // A whole Unix has its libraries for its own compilers.
    if all.is_empty() || root.join("usr/bin/msys-2.0.dll").exists() || root.parent().is_some_and(|p| p.join("usr/bin/msys-2.0.dll").exists()) {
        return None;
    }
    let lib = lib_dir(root, &all, family)?;
    let include = include_dir(root, &all)?;
    let names = names_in(root, &lib);
    (!names.is_empty()).then(|| Kit { root: root.to_path_buf(), include, lib, names })
}

/// All of them on this PC for a family of compilers, each folder once.
pub fn kits(env: &[(String, String)], family: Family) -> Vec<Kit> {
    fn look(d: &Path, depth: usize, family: Family, out: &mut Vec<Kit>) {
        if let Some(k) = kit(d, family) {
            out.push(k);
        } else if depth > 0 {
            let below = children(d);
            // (A folder with more than that is no installation.)
            if below.len() <= 64 {
                below.iter().for_each(|c| look(c, depth - 1, family, out));
            }
        }
    }
    // (One can be in the list of programs and on the drive.)
    let mut todo: Vec<(PathBuf, usize)> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for (d, depth) in places(env) {
        match seen.get(&qcore::display_path(&d).to_lowercase()) {
            Some(&i) => todo[i].1 = todo[i].1.max(depth),
            None => {
                seen.insert(qcore::display_path(&d).to_lowercase(), todo.len());
                todo.push((d, depth));
            }
        }
    }
    // Nearly all of it is waiting for the drive, so many at a time.
    let next = AtomicUsize::new(0);
    let found: Mutex<Vec<(usize, Vec<Kit>)>> = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..todo.len().min(16) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((d, depth)) = todo.get(i) else { break };
                    let mut v = Vec::new();
                    look(d, *depth, family, &mut v);
                    if !v.is_empty() {
                        found.lock().unwrap().push((i, v));
                    }
                }
            });
        }
    });
    let mut found = found.into_inner().unwrap();
    found.sort_by_key(|(i, _)| *i);
    let gcc = crate::toolchain::find_program(env, "gcc");
    let mut out: Vec<Kit> = Vec::new();
    for k in found.into_iter().flat_map(|(_, v)| v) {
        if !out.iter().any(|o| same(&o.root, &k.root)) && !of_another_gcc(&k.root, gcc.as_deref()) {
            out.push(k);
        }
    }
    out
}

/// Is this the folder of a gcc that isn't the one in use (Strawberry Perl's)? Its
/// libraries are its own: made for its C and C++ runtime, and a build would find the
/// others that it has in there as well.
fn of_another_gcc(root: &Path, gcc: Option<&Path>) -> bool {
    let bin = root.join("bin");
    qcore::is_file(&bin.join("gcc.exe")) && !gcc.and_then(Path::parent).is_some_and(|d| same(d, &bin))
}

fn same(a: &Path, b: &Path) -> bool {
    let n = |p: &Path| std::fs::canonicalize(p).unwrap_or(p.to_path_buf());
    n(a) == n(b)
}

/// The newest of `kits` that has the library `asked` (in any of its names), as
/// what it calls it, with the version.
pub fn find<'a>(kits: &'a [Kit], asked: &[String]) -> Option<(&'a Kit, String, String)> {
    let mut all: Vec<(&Kit, &(String, String))> = kits.iter().filter_map(|k| Some((k, k.names.iter().find(|(n, _)| asked.iter().any(|a| crate::scan::same_library(n, a)))?))).collect();
    all.sort_by(|a, b| Version::parse(&b.1.1).cmp(&Version::parse(&a.1.1)));
    all.first().map(|(k, (n, v))| (*k, n.clone(), v.clone()))
}

/// Is the version that is here older than what is asked for?
pub fn older(here: &str, asked: &str) -> bool {
    !here.is_empty() && Version::parse(here).cmp(&Version::parse(asked)).is_lt()
}

// ------------------------------------------------------------ for a project

/// What a project uses from this PC: its name in organic.toml, and where.
pub fn used(dot: &Path) -> Vec<(String, Kit)> {
    // (Asked on every `cd`: most projects have none.)
    let file = dot.join(USED);
    if !qcore::is_file(&file) {
        return Vec::new();
    }
    let t = std::fs::read_to_string(file).unwrap_or_default();
    t.lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let (name, root, include, lib) = (f.next()?, f.next()?, f.next()?, f.next()?);
            Some((name.to_string(), Kit { root: PathBuf::from(root), include: include.into(), lib: lib.into(), names: Vec::new() }))
        })
        .filter(|(_, k)| qcore::is_dir(&k.root))
        .collect()
}

/// Use `kit` for `name` from now on, or nothing any more.
pub fn set_used(dot: &Path, name: &str, kit: Option<&Kit>) -> Result<(), String> {
    let mut all = used(dot);
    let had = all.len();
    all.retain(|(n, _)| n != name);
    match kit {
        Some(k) => all.push((name.to_string(), k.clone())),
        None if all.len() == had => return Ok(()),
        None => {}
    }
    let file = dot.join(USED);
    let text: String = all.iter().map(|(n, k)| format!("{n}\t{}\t{}\t{}\n", qcore::display_path(&k.root), k.include, k.lib)).collect();
    let done = if text.is_empty() { std::fs::remove_file(&file) } else { std::fs::create_dir_all(dot).and_then(|_| std::fs::write(&file, text)) };
    done.map_err(|e| format!("{}: {}", qcore::display_path(&file), qcore::strerror(&e)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// cargo test -p organic --lib -- --ignored --nocapture on_this_pc
    #[test]
    #[ignore]
    fn on_this_pc() {
        let env: Vec<(String, String)> = std::env::vars().collect();
        for f in [Family::Msvc, Family::Gnu] {
            let t = std::time::Instant::now();
            let n = places(&env).len();
            let p = t.elapsed();
            let all = kits(&env, f);
            println!("{}: {n} places in {p:?}, all in {:?}", f.name(), t.elapsed());
            for k in all {
                println!("  {} [{}|{}] {} names, {:?}", k.root.display(), k.include, k.lib, k.names.len(), k.names.iter().take(4).collect::<Vec<_>>());
            }
        }
    }

    fn put(p: PathBuf, t: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, t).unwrap();
    }

    /// Folders as installers leave them, with names nobody has heard of.
    #[test]
    fn what_is_installed() {
        let d = std::env::temp_dir().join(format!("organic-onpc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        // VERSION/COMPILER, with CMake files.
        for (v, c, l) in [("5.1.2", "msvc2022_64", "Zork5Core.lib"), ("6.2.0", "msvc2022_64", "Zork6Core.lib"), ("6.2.0", "mingw_64", "libZork6Core.dll.a")] {
            let r = d.join("Zork").join(v).join(c);
            put(r.join("include/Zork/zork.h"), "");
            put(r.join("lib").join(l), "");
            let n = format!("Zork{}", &v[..1]);
            put(r.join(format!("lib/cmake/{n}/{n}Config.cmake")), "");
            put(r.join(format!("lib/cmake/{n}/{n}ConfigVersion.cmake")), "# sets PACKAGE_VERSION in the file\ninclude(x)\n");
            put(r.join(format!("lib/cmake/{n}/{n}ConfigVersionImpl.cmake")), &format!("# x\nset(PACKAGE_VERSION \"{v}\")\n"));
        }
        // Headers in the folder itself, libraries for each compiler.
        let r = d.join("local/frob_1_90_0");
        put(r.join("frob/version.hpp"), "");
        for l in ["lib32-msvc-14.3", "lib64-msvc-14.2", "lib64-msvc-14.3"] {
            put(r.join(l).join("frob_x.lib"), "");
            put(r.join(l).join("cmake/Frob-1.90.0/FrobConfig.cmake"), "");
            put(r.join(l).join("cmake/Frob-1.90.0/FrobConfigVersion.cmake"), "set(PACKAGE_VERSION 1.90.0)");
        }
        // pkg-config only; and a program, which is no library.
        put(d.join("apps/quux/current/include/quux.h"), "");
        put(d.join("apps/quux/current/lib/quux.lib"), "");
        put(d.join("apps/quux/current/lib/pkgconfig/quux.pc"), "Name: quux\nVersion: 0.9\n");
        put(d.join("apps/editor/current/lib/plugin.dll"), "");
        put(d.join("unix/usr/bin/msys-2.0.dll"), "");
        put(d.join("unix/mingw64/include/a.h"), "");
        put(d.join("unix/mingw64/lib/a.lib"), "");
        put(d.join("unix/mingw64/lib/pkgconfig/a.pc"), "Version: 1\n");
        let env = vec![("SystemDrive".to_string(), d.to_string_lossy().into_owned()), ("SCOOP".into(), d.to_string_lossy().into_owned())];
        let here = |k: &Kit| k.root.starts_with(&d);
        let all: Vec<Kit> = kits(&env, Family::Msvc).into_iter().filter(here).collect();
        let ask = |n: &str| find(&all, &[n.to_string()]).map(|(k, n, v)| (k.root.strip_prefix(&d).unwrap().to_string_lossy().replace('\\', "/"), k.include.clone(), k.lib.clone(), n, v));
        let is = |r: &str, i: &str, l: &str, n: &str, v: &str| Some((r.to_string(), i.to_string(), l.to_string(), n.to_string(), v.to_string()));
        assert_eq!(ask("zork6"), is("Zork/6.2.0/msvc2022_64", "include", "lib", "Zork6", "6.2.0"));
        assert_eq!(ask("zork5"), is("Zork/5.1.2/msvc2022_64", "include", "lib", "Zork5", "5.1.2"));
        assert_eq!(ask("frob"), is("local/frob_1_90_0", "", "lib64-msvc-14.3", "Frob", "1.90.0"));
        assert_eq!(ask("libquux"), is("apps/quux/current", "include", "lib", "quux", "0.9"));
        assert_eq!((ask("editor"), ask("a")), (None, None));
        let gnu: Vec<Kit> = kits(&env, Family::Gnu).into_iter().filter(here).collect();
        assert_eq!(gnu.iter().map(|k| k.root.strip_prefix(&d).unwrap().to_string_lossy().replace('\\', "/")).collect::<Vec<_>>(), ["Zork/6.2.0/mingw_64"]);
        assert!(older("1.2.11", "1.3") && !older("1.3.1", "1.3") && !older("", "1"));
        // What a project uses of them.
        let dot = d.join("project/.organic");
        set_used(&dot, "frob", find(&all, &["frob".into()]).map(|f| f.0)).unwrap();
        set_used(&dot, "zork6", find(&all, &["zork6".into()]).map(|f| f.0)).unwrap();
        set_used(&dot, "frob", None).unwrap();
        assert_eq!(used(&dot).iter().map(|(n, k)| (n.as_str(), k.lib.as_str())).collect::<Vec<_>>(), [("zork6", "lib")]);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
