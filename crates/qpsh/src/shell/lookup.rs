//! Command resolution: builtins, functions, applets, PATH search (cached,
//! one `FindFirstFileExW` per directory), shebang classification,
//! native-tool fallbacks, argument path conversion and response files.

#![allow(non_snake_case)]

use super::ast::Node;
use super::exec::{BuiltinFn, Shell};
use crate::sys;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub type AppletFn = fn(&[String], &mut qcore::Ctx) -> i32;

pub enum Resolved {
    Special(BuiltinFn),
    Function(Arc<Node>),
    Builtin(BuiltinFn),
    Applet(AppletFn, &'static str),
    External(PathBuf),
    NotFound,
}

// ------------------------------------------------------------ FFI

#[repr(C)]
struct WIN32_FIND_DATAW {
    dwFileAttributes: u32,
    ftCreationTime: [u32; 2],
    ftLastAccessTime: [u32; 2],
    ftLastWriteTime: [u32; 2],
    nFileSizeHigh: u32,
    nFileSizeLow: u32,
    dwReserved0: u32,
    dwReserved1: u32,
    cFileName: [u16; 260],
    cAlternateFileName: [u16; 14],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn FindFirstFileExW(name: *const u16, level: u32, data: *mut WIN32_FIND_DATAW, op: u32, filter: *mut core::ffi::c_void, flags: u32) -> sys::HANDLE;
    fn FindNextFileW(h: sys::HANDLE, data: *mut WIN32_FIND_DATAW) -> i32;
    fn FindClose(h: sys::HANDLE) -> i32;
}

/// Names (original case) in `dir` matching `pattern` (Windows wildcard).
fn find_names(dir: &str, pattern: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut full = String::with_capacity(dir.len() + pattern.len() + 1);
    full.push_str(dir);
    if !full.ends_with('\\') && !full.ends_with('/') {
        full.push('\\');
    }
    full.push_str(pattern);
    let w = sys::wide_str(&full);
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let h = unsafe { FindFirstFileExW(w.as_ptr(), 1, &mut data, 0, std::ptr::null_mut(), 2) };
    if h == sys::INVALID_HANDLE_VALUE {
        return out;
    }
    loop {
        let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(260);
        let name = String::from_utf16_lossy(&data.cFileName[..len]);
        out.push((name, data.dwFileAttributes & sys::FILE_ATTRIBUTE_DIRECTORY != 0));
        if unsafe { FindNextFileW(h, &mut data) } == 0 {
            break;
        }
    }
    unsafe { FindClose(h) };
    out
}

// ------------------------------------------------------------ PATH lists

/// Split a PATH value, accepting both `;` and POSIX `:` separators (a
/// drive-letter colon is not a separator).
pub fn split_path_list(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    for piece in s.split(';') {
        let b = piece.as_bytes();
        let mut start = 0;
        let mut i = 0;
        while i < b.len() {
            if b[i] == b':' {
                let is_drive = i == start + 1 && b[start].is_ascii_alphabetic() && (i + 1 == b.len() || b[i + 1] == b'/' || b[i + 1] == b'\\');
                if !is_drive {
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
    }
    out.retain(|s| !s.trim().is_empty());
    out
}

/// PATH as native Windows children expect it.
/// PATH as qpsh keeps it: a `;` list of Windows paths with forward
/// slashes. Backslashes are escapes in shell code, sed and make, and
/// configure scripts put PATH entries into all three (AC_PATH_PROG gives
/// `$dir/m4`). Native programs get native_path_list.
pub fn shell_path_list(s: &str) -> String {
    let parts: Vec<String> = split_path_list(s)
        .into_iter()
        .map(|p| qcore::posix_to_windows(&p).unwrap_or(p).replace('\\', "/"))
        .collect();
    parts.join(";")
}

pub fn native_path_list(s: &str) -> String {
    let parts: Vec<String> = split_path_list(s)
        .into_iter()
        .map(|p| qcore::posix_to_windows(&p).unwrap_or(p).replace('/', "\\"))
        .collect();
    parts.join(";")
}

// ------------------------------------------------------------ cache

struct Entry {
    path: Option<PathBuf>,
    at: u64,
}

static CACHE: Mutex<Option<HashMap<u64, HashMap<String, Entry>>>> = Mutex::new(None);

fn key_hash(path: &str, pathext: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut h);
    pathext.hash(&mut h);
    h.finish()
}

/// Counts changes of any shell's PATH (see [`Front`]).
static PATH_GEN: AtomicU64 = AtomicU64::new(1);

pub fn path_changed() {
    PATH_GEN.fetch_add(1, Ordering::Relaxed);
}

/// The directories a script has put in front of the PATH qpsh started
/// with, as of a PATH_GEN.
#[derive(Clone, Default)]
pub struct Front {
    at: u64,
    dirs: Arc<Vec<PathBuf>>,
    /// Some are relative: to where the shell is now.
    relative: bool,
}

/// `.` or `bin` in PATH: counted from where the shell is.
fn relative_dir(d: &str) -> bool {
    !qcore::is_absolute(d) && !d.starts_with('~')
}

fn dir_key(d: &str) -> String {
    let d = qcore::posix_to_windows(d).unwrap_or_else(|| d.to_string());
    qcore::to_slash(&d).trim_end_matches('/').to_ascii_lowercase()
}

/// PATH entries that don't take a built-in tool's place: those qpsh was
/// started with (true: here the front ends) and those it adds itself
/// (false: toolchains, organic).
fn quiet_dirs() -> &'static Mutex<HashMap<String, bool>> {
    static DIRS: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    DIRS.get_or_init(|| {
        let mut m: HashMap<String, bool> = split_path_list(&std::env::var("PATH").unwrap_or_default()).iter().map(|d| (dir_key(d), true)).collect();
        m.insert(dir_key(&super::exec::global().bin_dir.to_string_lossy()), true);
        Mutex::new(m)
    })
}

/// qpsh itself adds these directories to PATH.
pub fn add_quiet_dirs<'a>(dirs: impl IntoIterator<Item = &'a str>) {
    let mut m = quiet_dirs().lock().unwrap_or_else(|e| e.into_inner());
    for d in dirs {
        m.entry(dir_key(d)).or_insert(false);
    }
    path_changed();
}

/// `list` with the folders of Git's or MSYS2's Unix tools by their short
/// names, where there is a space in them: scripts look for tools in $PATH
/// themselves and then write `$AWK`, not `"$AWK"`, which `C:/Program
/// Files/Git/usr/bin/gawk` doesn't survive.
pub fn spaceless_tools(mut list: String) -> String {
    if !list.contains(' ') {
        return list;
    }
    for d in split_path_list(&list) {
        let l = d.to_ascii_lowercase();
        let root = l.trim_end_matches('/').strip_suffix("/bin").map(|r| ["/usr/local", "/usr", "/mingw64", "/ucrt64", "/clang64", "/clangarm64", "/mingw32"].iter().find_map(|s| r.strip_suffix(s)).unwrap_or(r).len());
        let Some(root) = root.filter(|_| d.contains(' ')) else { continue };
        if !qcore::is_file(Path::new(&format!("{}/usr/bin/msys-2.0.dll", &d[..root]))) {
            continue;
        }
        if let Some(s) = qcore::spaceless_path(&d) {
            quiet_dirs().lock().unwrap_or_else(|e| e.into_inner()).insert(dir_key(&s), true);
            list = list.replace(&d, &s);
        }
    }
    list
}

/// A command a script has put before the built-in tool of that name:
/// `PATH=$PWD/stubs:$PATH; date` runs stubs/date, as in bash. Only in the
/// directories the script put in front ([`Front`]), so that Windows' own
/// sort.exe or an MSYS2 on PATH don't replace the built-in tools.
pub fn overriding(sh: &mut Shell, name: &str) -> Option<PathBuf> {
    let at = PATH_GEN.load(Ordering::Relaxed);
    if sh.path_front.at != at {
        // A subshell that is new finds what the last one found out.
        static LAST: Mutex<Option<(String, Front)>> = Mutex::new(None);
        let path = sh.get("PATH").unwrap_or_default();
        let known = LAST.lock().unwrap().as_ref().filter(|(p, f)| f.at == at && *p == path).map(|(_, f)| f.clone());
        if let Some(f) = known {
            sh.path_front = f;
            return overriding(sh, name);
        }
        let list = split_path_list(&path);
        let quiet = quiet_dirs().lock().unwrap_or_else(|e| e.into_inner());
        let dirs: Vec<PathBuf> = list
            .iter()
            .map(|d| (d, quiet.get(&dir_key(d)).copied()))
            .take_while(|(_, q)| *q != Some(true))
            .filter(|(_, q)| q.is_none())
            .map(|(d, _)| if relative_dir(d) { PathBuf::from(d) } else { qcore::resolve(&sh.cwd, d) })
            .collect();
        drop(quiet);
        let relative = dirs.iter().any(|d| relative_dir(&d.to_string_lossy()));
        sh.path_front = Front { at, dirs: Arc::new(dirs), relative };
        if !relative {
            *LAST.lock().unwrap() = Some((path, sh.path_front.clone()));
        }
    }
    if sh.path_front.dirs.is_empty() || super::builtins::is_bash_builtin(name) {
        return None;
    }
    let (dirs, relative) = (sh.path_front.dirs.clone(), sh.path_front.relative);
    dirs.iter().find_map(|d| {
        let here = relative.then(|| qcore::resolve(&sh.cwd, &d.to_string_lossy()));
        let d = here.as_ref().unwrap_or(d);
        if !dir_has(d, name) {
            return None;
        }
        let ext = pathext_list(sh).into_iter().chain([String::new()]).map(|e| d.join(format!("{name}{e}")));
        ext.into_iter().find(|p| executable_path(sh, p).is_some_and(|q| q == *p))
    })
}

/// Whether directory `d` has `name`, or it with an extension. The names of a
/// directory are remembered with its last-write time, which changes when an
/// entry is added or removed (one changed in the last clock ticks is read
/// again: a second change could leave the same time).
fn dir_has(d: &Path, name: &str) -> bool {
    type Names = Arc<HashSet<String>>;
    static CACHE: Mutex<Option<HashMap<PathBuf, (u64, Names)>>> = Mutex::new(None);
    const RACY: u64 = 200_000; // 20 ms
    let Some((_, stamp)) = qcore::file_attrs(d) else { return false };
    let known = CACHE.lock().unwrap().get_or_insert_default().get(d).filter(|(t, _)| *t == stamp).map(|(_, n)| n.clone());
    let names = match known {
        Some(n) => n,
        None => {
            let mut set = HashSet::new();
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let n = e.file_name().to_string_lossy().to_ascii_lowercase();
                if let Some(i) = n.rfind('.') {
                    set.insert(n[..i].to_string());
                }
                set.insert(n);
            }
            let n: Names = Arc::new(set);
            if sys::now_filetime().saturating_sub(stamp) > RACY {
                CACHE.lock().unwrap().get_or_insert_default().insert(d.to_path_buf(), (stamp, n.clone()));
            }
            n
        }
    };
    names.contains(&name.to_ascii_lowercase())
}

pub fn clear_cache() {
    *CACHE.lock().unwrap() = None;
}

pub fn pathext_list(sh: &Shell) -> Vec<String> {
    let pe = sh.get("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
    pe.split(';').filter(|s| s.starts_with('.')).map(|s| s.to_ascii_lowercase()).collect()
}

/// Search PATH for `name` (no directory part).
pub fn find_in_path(sh: &Shell, name: &str) -> Option<PathBuf> {
    let path = sh.get("PATH").unwrap_or_default();
    let pathext = sh.get("PATHEXT").unwrap_or_default();
    let mut k = key_hash(&path, &pathext);
    let in_cwd = |k: u64| key_hash(&sh.cwd.to_string_lossy(), &k.to_string());
    let lname = name.to_ascii_lowercase();
    let now = sys::tick_ms();
    {
        let mut g = CACHE.lock().unwrap();
        let map = g.get_or_insert_with(HashMap::new);
        // This PATH has relative entries: what it finds depends on the folder.
        if map.get(&k).is_some_and(|m| m.contains_key("")) {
            k = in_cwd(k);
        }
        if let Some(m) = map.get(&k) {
            if let Some(e) = m.get(&lname) {
                match &e.path {
                    Some(p) => return Some(p.clone()),
                    None if now.saturating_sub(e.at) < 1500 => return None,
                    None => {}
                }
            }
        }
    }
    let exts = pathext_list(sh);
    let has_ext = name.rfind('.').is_some_and(|i| exts.contains(&name[i..].to_ascii_lowercase()));
    let mut found = None;
    let mut relative = false;
    'dirs: for dir in split_path_list(&path) {
        let dir = if relative_dir(&dir) {
            relative = true;
            qcore::resolve(&sh.cwd, &dir).to_string_lossy().into_owned()
        } else {
            qcore::posix_to_windows(&dir).unwrap_or(dir)
        };
        let names = find_names(&dir, &format!("{name}*"));
        if names.is_empty() {
            continue;
        }
        let pick = |n: &str| names.iter().find(|(f, d)| !d && f.eq_ignore_ascii_case(n)).map(|(f, _)| f.clone());
        if has_ext {
            if let Some(f) = pick(name) {
                found = Some(Path::new(&dir).join(f));
                break 'dirs;
            }
            continue;
        }
        for e in &exts {
            if let Some(f) = pick(&format!("{name}{e}")) {
                found = Some(Path::new(&dir).join(f));
                break 'dirs;
            }
        }
        if let Some(f) = pick(name) {
            // Extensionless file: a #! script, or a file chmod +x made
            // executable (run as a shell script, as bash does).
            let p = Path::new(&dir).join(&f);
            if is_script_file(&p) || qcore::lxmeta::get_mode(&p).is_some_and(|m| m & 0o111 != 0) {
                found = Some(p);
                break 'dirs;
            }
        }
    }
    let found = found.map(|p| PathBuf::from(qcore::to_slash(&p.to_string_lossy())));
    let mut g = CACHE.lock().unwrap();
    let map = g.get_or_insert_with(HashMap::new);
    if map.len() > 64 {
        map.clear();
    }
    if relative && !map.get(&k).is_some_and(|m| m.contains_key("")) {
        let marked = key_hash(&path, &pathext);
        if marked == k {
            map.entry(k).or_default().insert(String::new(), Entry { path: None, at: now });
            k = in_cwd(k);
        }
    }
    map.entry(k).or_default().insert(lname, Entry { path: found.clone(), at: now });
    found
}

/// Every program `name` on PATH, in its order (`type -a`), and before them
/// the file of a built-in tool.
pub fn find_all(sh: &mut Shell, name: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = tool_file(sh, name).into_iter().collect();
    let exts = pathext_list(sh);
    let has_ext = name.rfind('.').is_some_and(|i| exts.contains(&name[i..].to_ascii_lowercase()));
    for dir in split_path_list(&sh.get("PATH").unwrap_or_default()) {
        let base = qcore::resolve(&sh.cwd, &dir).join(name);
        let mut names: Vec<PathBuf> = if has_ext { Vec::new() } else { exts.iter().map(|e| PathBuf::from(format!("{}{e}", base.display()))).collect() };
        names.push(base);
        if let Some(p) = names.into_iter().find(|p| executable_path(sh, p).is_some_and(|q| q == *p)) {
            let p = PathBuf::from(qcore::to_slash(&p.to_string_lossy()));
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// The file that stands for a built-in tool (`type -P ls`): what a script put
/// before it on PATH, or its link beside qpsh.
pub fn tool_file(sh: &mut Shell, name: &str) -> Option<PathBuf> {
    if crate::applets::find(name).is_none() && !matches!(name, "sh" | "bash" | "make") {
        return None;
    }
    let link = super::exec::global().bin_dir.join(format!("{name}.exe"));
    overriding(sh, name).or_else(|| link.is_file().then_some(link)).map(|p| PathBuf::from(qcore::to_slash(&p.to_string_lossy())))
}

/// An executable file named with a path (command -v ./x, type ./x): a
/// program by extension, a #! script, or a file with an x mode bit.
pub fn executable_path(sh: &Shell, p: &Path) -> Option<PathBuf> {
    let ok = |p: &Path| p.is_file() && (has_exec_ext(sh, p) || is_script_file(p) || qcore::lxmeta::get_mode(p).is_some_and(|m| m & 0o111 != 0));
    if ok(p) {
        return Some(p.to_path_buf());
    }
    let pe = sh.get("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
    for e in pe.split(';').filter(|e| !e.is_empty()) {
        let q = PathBuf::from(format!("{}{}", p.display(), e.to_ascii_lowercase()));
        if q.is_file() {
            return Some(q);
        }
    }
    None
}

fn has_exec_ext(sh: &Shell, p: &Path) -> bool {
    let Some(ext) = p.extension().and_then(|e| e.to_str()) else { return false };
    let pe = sh.get("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
    pe.split(';').any(|e| e.len() > 1 && e[1..].eq_ignore_ascii_case(ext))
}

fn is_script_file(p: &Path) -> bool {
    use std::io::Read;
    let mut b = [0u8; 5];
    let Ok(n) = std::fs::File::open(p).and_then(|mut f| f.read(&mut b)) else { return false };
    let head = &b[..n];
    head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head).starts_with(b"#!")
}

/// Native tools to try when a POSIX tool name is not on PATH.
pub fn fallbacks(name: &str) -> &'static [&'static str] {
    match name {
        "cc" | "c99" | "c11" => &["clang", "gcc", "icx"],
        "c++" | "CC" => &["clang++", "g++", "icpx"],
        "gcc" => &["clang"],
        "g++" => &["clang++"],
        "cpp" => &["clang-cpp"],
        "ar" => &["llvm-ar"],
        "ranlib" => &["llvm-ranlib"],
        "nm" => &["llvm-nm"],
        "strip" => &["llvm-strip"],
        "objdump" => &["llvm-objdump"],
        "objcopy" => &["llvm-objcopy"],
        "readelf" => &["llvm-readelf"],
        "size" => &["llvm-size"],
        "strings" => &["llvm-strings"],
        "addr2line" => &["llvm-addr2line"],
        "dlltool" => &["llvm-dlltool"],
        "c++filt" => &["llvm-cxxfilt"],
        "windres" => &["llvm-windres", "llvm-rc"],
        "ld" => &["ld.lld"],
        "gfortran" | "f77" | "f95" | "fc" => &["ifx", "flang"],
        "python3" => &["python", "py"],
        "python" => &["python3", "py"],
        "pip3" => &["pip"],
        "gdb" => &["lldb"],
        _ => &[],
    }
}


pub fn applet_disabled(sh: &Shell, name: &str) -> bool {
    match sh.var("QPSH_NATIVE").and_then(|v| v.value.as_ref()).and_then(|v| v.scalar()) {
        Some(list) => list.split([' ', ',', ':']).any(|n| n == name),
        None => false,
    }
}

/// Resolve a command name.
pub fn resolve(sh: &mut Shell, name: &str) -> Resolved {
    // (`\` alone is the root folder, never a command.)
    if name == "\\" {
        return Resolved::NotFound;
    }
    let r = resolve_inner(sh, name);
    // A toolchain command that isn't on PATH yet (cl, link, icx, ...):
    // load its environment and look again, also for `command -v`/`type`.
    if matches!(r, Resolved::NotFound) && !name.contains(['/', '\\']) && crate::envimport::auto_import(sh, name, None) {
        clear_cache();
        return resolve_inner(sh, name);
    }
    r
}

/// The same without loading or getting anything for it.
pub fn resolve_inner(sh: &mut Shell, name: &str) -> Resolved {
    if name.is_empty() {
        return Resolved::NotFound;
    }
    let has_sep = name.contains('/') || name.contains('\\');
    // `link.exe` means a program, never the builtin/applet `link`.
    let explicit_exe = name.len() > 4 && name[name.len() - 4..].eq_ignore_ascii_case(".exe");
    if !has_sep {
        if !explicit_exe {
            // bash: a function may take a special builtin's name (not in
            // POSIX mode).
            if !sh.opts.posix && !sh.funcs.is_empty() {
                if let Some(b) = sh.funcs.get(name) {
                    return Resolved::Function(b.clone());
                }
            }
            // (`enable -n` turned it off: a program, or an applet like `test`.)
            let off = !sh.disabled.is_empty() && sh.disabled.contains(name);
            if let Some(f) = super::builtins::special(name).filter(|_| !off) {
                return Resolved::Special(f);
            }
            if let Some(b) = sh.funcs.get(name) {
                return Resolved::Function(b.clone());
            }
            if let Some(f) = super::builtins::regular(name).filter(|_| !off) {
                return Resolved::Builtin(f);
            }
            if let Some((f, canon)) = crate::applets::find(name) {
                if let Some(p) = overriding(sh, name) {
                    return own_exe(sh, p);
                }
                // Weak applets yield to a real program of that name
                // (`link` is far more often MSVC's linker than coreutils').
                if WEAK_APPLETS.contains(&canon) {
                    if let Some(p) = find_in_path(sh, name) {
                        if !is_own_exe(&p) {
                            return Resolved::External(p);
                        }
                    }
                }
                if !applet_disabled(sh, name) {
                    return Resolved::Applet(f, canon);
                }
            }
        }
        if let Some(p) = sh.hashed.lock().unwrap().get(name).cloned() {
            return Resolved::External(p);
        }
        if let Some(p) = find_in_path(sh, name) {
            return own_exe(sh, p);
        }
        for f in fallbacks(name) {
            if let Some(p) = find_in_path(sh, f) {
                let compiler = matches!(name, "cc" | "c99" | "c11" | "c++" | "CC" | "gcc" | "g++" | "gfortran" | "f77" | "f95" | "fc");
                if compiler && organic::toolchain::wrong_substitute(&sh.cwd, &crate::envimport::family_env(sh), &p) {
                    continue;
                }
                if *f == "llvm-rc" {
                    return crate::envimport::windres(&p).map_or(Resolved::NotFound, Resolved::External);
                }
                return Resolved::External(p);
            }
        }
        return Resolved::NotFound;
    }
    // A function's name may have a slash in it (lib/print).
    if let Some(b) = sh.funcs.get(name) {
        return Resolved::Function(b.clone());
    }
    let p = qcore::resolve(&sh.cwd, name);
    if let Some(a) = sys::file_attributes(&p) {
        if a & sys::FILE_ATTRIBUTE_DIRECTORY == 0 {
            return own_exe(sh, p);
        }
    }
    // Try PATHEXT extensions.
    if p.extension().is_none() {
        for e in pathext_list(sh) {
            let mut s = p.as_os_str().to_owned();
            s.push(&e);
            let c = PathBuf::from(s);
            if sys::file_attributes(&c).is_some_and(|a| a & sys::FILE_ATTRIBUTE_DIRECTORY == 0) {
                return own_exe(sh, c);
            }
        }
    }
    if p.is_dir() {
        return Resolved::External(p);
    }
    // Well-known POSIX locations: /bin/sh, /usr/bin/env, ...
    let n = qcore::to_slash(name);
    for prefix in ["/bin/", "/usr/bin/", "/usr/local/bin/", "/sbin/", "/usr/sbin/", "/usr/local/sbin/", "/usr/xpg4/bin/", "/opt/local/bin/"] {
        if let Some(base) = n.strip_prefix(prefix) {
            if !base.contains('/') && !base.is_empty() {
                return resolve(sh, base);
            }
        }
    }
    Resolved::NotFound
}

/// If `p` is one of our own hardlinks (bin/ls.exe → qpsh), run in-process.
/// Applets that give way to a program of the same name on PATH.
pub const WEAK_APPLETS: &[&str] = &["link"];

fn is_own_exe(p: &Path) -> bool {
    p.parent().is_some_and(|d| same_dir(d, &super::exec::global().bin_dir))
}

fn own_exe(_sh: &Shell, p: PathBuf) -> Resolved {
    let g = super::exec::global();
    if let (Some(parent), Some(stem)) = (p.parent(), p.file_stem()) {
        let ext_ok = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"));
        if ext_ok && same_dir(parent, &g.bin_dir) {
            let stem = stem.to_string_lossy().to_ascii_lowercase();
            if let Some(f) = super::builtins::regular(&stem) {
                return Resolved::Builtin(f);
            }
            if let Some((f, canon)) = crate::applets::find(&stem) {
                return Resolved::Applet(f, canon);
            }
        }
    }
    Resolved::External(p)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let na = qcore::to_slash(&a.to_string_lossy()).trim_end_matches('/').to_ascii_lowercase();
    let nb = qcore::to_slash(&b.to_string_lossy()).trim_end_matches('/').to_ascii_lowercase();
    na == nb
}

// ------------------------------------------------------------ file kinds

pub enum FileKind {
    Native,
    Batch,
    PowerShell,
    /// Shell or other script: interpreter (path/name) and its arguments.
    Script(Option<(String, Vec<String>)>),
    Directory,
    Missing,
    Unreadable,
}

pub fn classify_file(p: &Path) -> FileKind {
    let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "exe" | "com" => FileKind::Native,
        "bat" | "cmd" => FileKind::Batch,
        "ps1" => FileKind::PowerShell,
        _ => classify_content(p),
    }
}

/// What a file is by what is in it. (automake for Windows has Perl scripts
/// called aclocal.exe.)
pub fn classify_content(p: &Path) -> FileKind {
    use std::io::Read;
    let mut f = match std::fs::File::open(p) {
        Ok(f) => f,
        Err(e) => {
            return match e.kind() {
                std::io::ErrorKind::NotFound => FileKind::Missing,
                _ if p.is_dir() => FileKind::Directory,
                _ => FileKind::Unreadable,
            };
        }
    };
    if p.is_dir() {
        return FileKind::Directory;
    }
    let mut buf = [0u8; 512];
    let n = f.read(&mut buf).unwrap_or(0);
    let head = &buf[..n];
    if head.starts_with(b"MZ") {
        return FileKind::Native;
    }
    // A UTF-8 byte order mark before #! (Windows editors).
    let head = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    if head.starts_with(b"#!") {
        let end = head.iter().position(|&b| b == b'\n').unwrap_or(head.len());
        let line = String::from_utf8_lossy(&head[2..end]).trim().trim_end_matches('\r').to_string();
        let mut parts = line.split_whitespace().map(|s| s.to_string());
        let interp = match parts.next() {
            Some(i) => i,
            None => return FileKind::Script(None),
        };
        let mut args: Vec<String> = parts.collect();
        let base = interp.rsplit(['/', '\\']).next().unwrap_or(&interp).to_string();
        if base == "env" {
            // #!/usr/bin/env [-S] prog args
            while args.first().is_some_and(|a| a.starts_with('-')) {
                args.remove(0);
            }
            if args.is_empty() {
                return FileKind::Script(None);
            }
            let prog = args.remove(0);
            return FileKind::Script(Some((prog, args)));
        }
        return FileKind::Script(Some((interp, args)));
    }
    // UTF-16 text (Windows PowerShell 5's `>`) is a shell script too.
    if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) {
        return FileKind::Script(None);
    }
    let probe = &head[..head.len().min(80)];
    if probe.contains(&0) {
        return FileKind::Unreadable;
    }
    FileKind::Script(None)
}

// ------------------------------------------------------------ args

/// Convert a POSIX-style path argument for a native program. Only
/// unambiguous forms are converted: `/c/...` (with a slash after the
/// drive letter), `/cygdrive/c/...`, `/tmp...` and `/dev/null`. A bare
/// `/c` (e.g. `cmd /c`) is never touched.
pub fn convert_arg(a: &str) -> Option<String> {
    // MSYS convention: `//c` means a literal `/c` (cmd //c, findstr //i).
    if let Some(rest) = a.strip_prefix("//") {
        if !rest.is_empty() && !rest.contains('/') {
            return Some(format!("/{rest}"));
        }
        return None;
    }
    // `--prefix=/c/x`, `-I/c/x`, `-L/tmp/lib`: convert the path part.
    if !a.starts_with('/') {
        if let Some(eq) = a.find("=/") {
            if a[..eq].starts_with('-') || a[..eq].bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
                if let Some(t) = convert_path_only(&a[eq + 1..]) {
                    return Some(format!("{}{}", &a[..=eq], t));
                }
            }
        }
        if a.len() > 3 && a.starts_with('-') && a.as_bytes()[2] == b'/' && matches!(a.as_bytes()[1], b'I' | b'L') {
            if let Some(t) = convert_path_only(&a[2..]) {
                return Some(format!("{}{}", &a[..2], t));
            }
        }
        return None;
    }
    convert_path_only(a)
}

fn convert_path_only(a: &str) -> Option<String> {
    if !a.starts_with('/') || a.len() < 3 {
        if a == "/tmp" {
            return qcore::posix_to_windows(a);
        }
        return None;
    }
    if a == "/dev/null" {
        // Spelled as gcc knows it: any other name for it can't be both
        // input and output.
        return Some("nul".to_string());
    }
    let b = a.as_bytes();
    let drive = b[1].is_ascii_alphabetic() && b[2] == b'/';
    if drive || a.starts_with("/cygdrive/") || a.starts_with("/tmp/") || a == "/tmp" {
        return qcore::posix_to_windows(a);
    }
    None
}

/// Convert the value of an environment variable for a native program, as
/// MSYS2 does: a path, `-I/c/x`, or a list of paths, which becomes a `;`
/// list. Options in a row (CFLAGS) are converted one by one. None when
/// nothing in it is a POSIX path of ours.
pub fn convert_env(v: &str) -> Option<String> {
    if !v.contains('/') {
        return None;
    }
    if v.starts_with('-') && v.contains(' ') {
        let words: Vec<Option<String>> = v.split(' ').map(|w| if w.starts_with("//") { None } else { convert_arg(w) }).collect();
        if words.iter().all(|w| w.is_none()) {
            return None;
        }
        return Some(v.split(' ').zip(words).map(|(w, c)| c.unwrap_or_else(|| w.to_string())).collect::<Vec<_>>().join(" "));
    }
    // A `:` list of absolute POSIX paths, or a `;` list.
    let sep = if v.contains(';') { ';' } else { ':' };
    if v.contains(sep) && (sep == ';' || v.split(':').all(|p| p.is_empty() || p.starts_with('/')) && !v.starts_with("//")) {
        let parts: Vec<Option<String>> = v.split(sep).map(convert_path_only).collect();
        if parts.iter().all(|p| p.is_none()) {
            return None;
        }
        return Some(v.split(sep).zip(parts).map(|(p, c)| c.unwrap_or_else(|| p.to_string())).collect::<Vec<_>>().join(";"));
    }
    if v.starts_with("//") { None } else { convert_arg(v) }
}

/// CMake's makefile generators take the first of cc, c++ and g++ on PATH,
/// where Ninja's looks for cl: with a MinGW around, its compiler would get
/// MSVC's environment and libraries. Whether CMake is to be told to use cl;
/// `var` gives the shell's variables, MSVC's environment is loaded.
pub fn cmake_needs_cl(path: &Path, argv: &[String], var: impl Fn(&str) -> Option<String>) -> bool {
    if !path.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("cmake")) || ["CC", "CXX", "CMAKE_TOOLCHAIN_FILE"].iter().any(|v| var(v).is_some_and(|v| !v.is_empty())) {
        return false;
    }
    let mingw = |g: &str| g.contains("MinGW Makefiles") || g.contains("MSYS Makefiles");
    !var("CMAKE_GENERATOR").is_some_and(|g| mingw(&g))
        && !argv[1..].iter().any(|a| mingw(a) || matches!(a.as_str(), "--build" | "--install" | "-E" | "-P" | "--toolchain") || a.starts_with("-DCMAKE_C_COMPILER") || a.starts_with("-DCMAKE_CXX_COMPILER") || a.starts_with("-DCMAKE_TOOLCHAIN_FILE"))
}

/// `avutil.lib` with `-libpath:libavutil`, where the file is `libavutil.a`:
/// what a makefile for gcc makes of `-lavutil` when its compiler is cl. The
/// file's own name for it; also for cl, which ignores -libpath.
fn named_libraries(stem: &str, argv: &[String], cwd: &Path, libpath: &dyn Fn(&str) -> Option<String>) -> Option<Vec<String>> {
    let compiler = matches!(stem, "cl" | "clang-cl" | "icx" | "icx-cl" | "icpx" | "ifx");
    if !compiler && !matches!(stem, "link" | "lld-link") {
        return None;
    }
    let dirs: Vec<PathBuf> = argv.iter().filter_map(|a| libpath(a)).map(|d| cwd.join(qcore::posix_to_windows(&d).unwrap_or(d))).collect();
    let mut changed = false;
    let out = argv
        .iter()
        .map(|a| {
            let name = a.strip_suffix(".lib").filter(|n| !n.is_empty() && !n.contains(['/', '\\', ':']) && !n.starts_with('-'));
            let Some(n) = name.filter(|_| !qcore::is_file(&cwd.join(a))) else { return a.clone() };
            // The linker finds a.lib itself, behind cl it doesn't look there.
            let files = [a.clone(), format!("lib{n}.a"), format!("{n}.a")];
            let found = dirs.iter().find_map(|d| files.iter().position(|f| qcore::is_file(&d.join(f))).map(|i| (i, d)));
            match found {
                Some((i, d)) if i > 0 || compiler => {
                    changed = true;
                    qcore::display_path(&d.join(&files[i]))
                }
                _ => a.clone(),
            }
        })
        .collect();
    changed.then_some(out)
}

/// Libraries given the Unix way, `-L<dir> -l<name>` (what pkg-config
/// prints), for compilers that would ignore them. cl, clang-cl and Intel's
/// take a library by its file name; zig doesn't look in LIBRARY_PATH.
/// `list` is that compiler's variable: LIB or LIBRARY_PATH.
pub fn library_args(path: &Path, argv: &[String], cwd: &Path, list: impl Fn(&str) -> Option<String>) -> Option<Vec<String>> {
    const LIBPATH: &str = "-libpath:";
    let has_path = |a: &str| a.get(..LIBPATH.len()).is_some_and(|p| p.eq_ignore_ascii_case(LIBPATH));
    let is_lib = |a: &String| a.len() > 2 && a.starts_with("-l") && !a.eq_ignore_ascii_case("-link") && !has_path(a);
    let libpath = argv.iter().any(|a| has_path(a));
    if !libpath && !argv.iter().any(|a| is_lib(a) || a == "-pthread") {
        return None;
    }
    let stem = path.file_stem()?.to_string_lossy().to_ascii_lowercase();
    if libpath && !argv.iter().any(is_lib) {
        return named_libraries(&stem, argv, cwd, &|a| has_path(a).then(|| a[LIBPATH.len()..].to_string()));
    }
    if stem == "nvcc" && argv.iter().any(|a| a == "-pthread") {
        // cl ignores it (it has threads anyway), nvcc stops.
        return Some(argv.iter().filter(|a| *a != "-pthread").cloned().collect());
    }
    if !argv.iter().any(is_lib) {
        return None;
    }
    if stem == "zig" && argv.get(1).is_some_and(|a| a == "cc" || a == "c++") {
        let mut v = argv.to_vec();
        v.extend(split_path_list(&list("LIBRARY_PATH")?).iter().map(|d| format!("-L{d}")));
        return Some(v);
    }
    if !matches!(stem.as_str(), "cl" | "clang-cl" | "icx" | "icx-cl" | "icpx" | "ifx") {
        return None;
    }
    // After -link they are link.exe's; -LD and -LN are options of cl.
    let end = argv.iter().position(|a| a.eq_ignore_ascii_case("-link") || a.eq_ignore_ascii_case("/link")).unwrap_or(argv.len());
    let dir_of = |a: &String| a.strip_prefix("-L").filter(|d| d.contains(['/', '\\', ':'])).map(|d| cwd.join(qcore::posix_to_windows(d).unwrap_or_else(|| d.to_string())));
    let mut dirs: Vec<PathBuf> = argv[..end].iter().filter_map(dir_of).collect();
    dirs.extend(split_path_list(&list("LIB").unwrap_or_default()).into_iter().map(PathBuf::from));
    let find = |n: &str| dirs.iter().find_map(|d| [format!("{n}.lib"), format!("lib{n}.lib")].iter().map(|f| d.join(f)).find(|p| qcore::is_file(p)));
    let mut out = Vec::with_capacity(argv.len());
    for (i, a) in argv.iter().enumerate() {
        if i < end && is_lib(a) {
            // One that isn't there (-lm) is ignored by the compiler as before.
            out.push(find(&a[2..]).map(|p| qcore::display_path(&p)).unwrap_or_else(|| a.clone()));
        } else if i >= end || dir_of(a).is_none() {
            out.push(a.clone());
        }
    }
    Some(out)
}

/// MinGW's inner programs, `<root>/x86_64-w64-mingw32/bin/ld.exe` (what
/// libtool finds through gcc) and those that `<root>/bin/gcc.exe` starts,
/// need DLLs that are in `<root>/bin`. With another program's zlib1.dll or
/// libintl-8.dll earlier in PATH, ld ends without a word about the error.
pub fn mingw_inner(path: &Path) -> Option<PathBuf> {
    let bin = path.parent()?;
    let stem = path.file_stem()?.to_str()?.to_ascii_lowercase();
    if ["gcc", "g++", "c++", "gfortran", "cc"].iter().any(|c| stem == *c || stem.ends_with(&format!("-{c}"))) {
        return Some(bin.to_path_buf()).filter(|b| b.parent().is_some_and(|r| qcore::is_file(&r.join(r"x86_64-w64-mingw32\bin\ld.exe"))));
    }
    let triple = bin.parent()?;
    if !triple.file_name()?.to_str()?.ends_with("-w64-mingw32") {
        return None;
    }
    Some(triple.parent()?.join("bin")).filter(|b| b.is_dir())
}

/// Programs that start a compiler themselves.
pub fn starts_compilers(path: &Path) -> bool {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    matches!(stem.as_str(), "cmake" | "ctest" | "ninja" | "meson" | "uv" | "uvx" | "conan" | "mingw32-make" | "cargo")
}

/// PATH with gcc's folder `bin` before the first one that has a DLL of the
/// same name as one of gcc's; None when it is there already. The folders of
/// organic's environments stay in front.
pub fn path_for_gcc(list: &str, bin: &str) -> Option<String> {
    const DLLS: [&str; 7] = ["zlib1.dll", "libzstd.dll", "libintl-8.dll", "libiconv-2.dll", "libwinpthread-1.dll", "libgcc_s_seh-1.dll", "libstdc++-6.dll"];
    let ours: Vec<&str> = DLLS.into_iter().filter(|d| qcore::is_file(&Path::new(bin).join(d))).collect();
    let same = |d: &str| d.replace('\\', "/").trim_end_matches('/').eq_ignore_ascii_case(bin);
    let dirs: Vec<&str> = list.split(';').collect();
    let at = dirs.iter().position(|d| same(d) || !d.is_empty() && !d.contains("organic") && ours.iter().any(|f| qcore::is_file(&Path::new(d).join(f))))?;
    if same(dirs[at]) {
        return None;
    }
    let mut out = dirs.clone();
    out.insert(at, bin);
    Some(out.join(";"))
}

/// Write a response file for long command lines, if the tool supports it.
pub fn response_file(path: &Path, argv: &[String]) -> std::io::Result<Option<PathBuf>> {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let msvc = matches!(stem.as_str(), "cl" | "link" | "lib" | "lld-link" | "clang-cl" | "icx-cl" | "icl" | "ml64" | "rc" | "mt" | "llvm-lib" | "dumpbin");
    let gnu = stem.starts_with("clang")
        || stem.starts_with("gcc")
        || stem.starts_with("g++")
        || stem.ends_with("-gcc")
        || stem.ends_with("-g++")
        || matches!(stem.as_str(), "cc" | "c++" | "ld" | "ld.lld" | "lld" | "ar" | "llvm-ar" | "icx" | "icpx" | "ifx" | "nvcc" | "llvm-ranlib" | "zig");
    if !msvc && !gnu {
        return Ok(None);
    }
    let g = super::exec::global();
    let n = g.counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let file = qcore::temp_dir().join(format!("qpsh-{}-{}.rsp", g.pid, n));
    let mut text = String::new();
    for a in &argv[1..] {
        let a = convert_arg(a).unwrap_or_else(|| a.clone());
        if msvc {
            sys::quote_arg(&mut text, &a, false);
        } else {
            // GNU response file: backslash escapes inside double quotes.
            text.push('"');
            for c in a.chars() {
                if c == '"' || c == '\\' {
                    text.push('\\');
                }
                text.push(c);
            }
            text.push('"');
        }
        text.push('\n');
    }
    if msvc {
        let mut bytes = vec![0xFF, 0xFE];
        for u in text.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(&file, bytes)?;
    } else {
        std::fs::write(&file, text)?;
    }
    Ok(Some(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libraries_by_name() {
        let t = std::env::temp_dir().join(format!("qpsh-named-{}", std::process::id()));
        std::fs::create_dir_all(t.join("libavutil")).unwrap();
        std::fs::write(t.join("libavutil/libavutil.a"), "").unwrap();
        std::fs::write(t.join("here.lib"), "").unwrap();
        let args = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        let full = qcore::display_path(&t.join("libavutil").join("libavutil.a"));
        let run = |s: &str| {
            let a = args(s);
            library_args(Path::new(&a[0]), &a, &t, |_| None)
        };
        assert_eq!(run("link -libpath:libavutil avutil.lib here.lib user32.lib"), Some(args(&format!("link -libpath:libavutil {full} here.lib user32.lib"))));
        assert_eq!(run("cl a.obj avutil.lib -libpath:libavutil"), Some(args(&format!("cl a.obj {full} -libpath:libavutil"))));
        assert_eq!(run("link -libpath:libavutil here.lib"), None);
        assert_eq!(run("gcc -libpath:libavutil avutil.lib"), None);
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn dlls_of_gcc() {
        let t = std::env::temp_dir().join(format!("qpsh-dllhint-{}", std::process::id()));
        for f in ["m/bin/zlib1.dll", "m/bin/gcc.exe", "m/x86_64-w64-mingw32/bin/ld.exe", "ff/zlib1.dll", "organic/zlib1.dll", "no/x.dll"] {
            let f = t.join(f);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, "").unwrap();
        }
        let d = |s: &str| qcore::display_path(&t.join(s));
        let bin = d("m/bin");
        for p in ["m/bin/gcc.exe", "m/x86_64-w64-mingw32/bin/ld.exe"] {
            assert_eq!(mingw_inner(&t.join(p)).map(|b| qcore::display_path(&b)), Some(bin.clone()), "{p}");
        }
        assert_eq!(mingw_inner(&t.join("ff/gcc.exe")), None);
        assert_eq!(mingw_inner(&t.join("m/bin/make.exe")), None);
        let list = |v: &[&str]| v.iter().map(|s| d(s)).collect::<Vec<_>>().join(";");
        assert_eq!(path_for_gcc(&list(&["organic", "no", "ff", "m/bin"]), &bin), Some(list(&["organic", "no", "m/bin", "ff", "m/bin"])));
        assert_eq!(path_for_gcc(&list(&["no", "m/bin", "ff"]), &bin), None);
        assert_eq!(path_for_gcc(&list(&["no"]), &bin), None);
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn path_lists() {
        assert_eq!(split_path_list(r"C:\a;D:/b"), vec![r"C:\a", "D:/b"]);
        assert_eq!(split_path_list("/usr/bin:/bin;C:/x"), vec!["/usr/bin", "/bin", "C:/x"]);
        assert_eq!(split_path_list("/opt/x:C:/y"), vec!["/opt/x", "C:/y"]);
        assert_eq!(native_path_list("/c/foo:C:/bar"), r"C:\foo;C:\bar");
    }

    #[test]
    fn environment_values() {
        for (v, want) in [
            ("/c/foo", "C:/foo"),
            ("/c/foo bar/x", "C:/foo bar/x"),
            ("/c/foo;C:/z;/d/bar", "C:/foo;C:/z;D:/bar"),
            ("/c/foo:/c/bar", "C:/foo;C:/bar"),
            ("-I/c/foo", "-IC:/foo"),
            ("-O2 -I/c/foo -L/d/x --sysroot=/c/s", "-O2 -IC:/foo -LD:/x --sysroot=C:/s"),
            ("--x=/c/foo", "--x=C:/foo"),
        ] {
            assert_eq!(convert_env(v).as_deref(), Some(want), "{v}");
        }
        for v in ["", "/c", "C:/a", "C:/a:/c/b", "//srv/x", "//c", "/usr/bin", "/usr/bin:/bin", "http://x/c/y", "a /c/foo", "a/b;c/d", "- /x"] {
            assert_eq!(convert_env(v), None, "{v}");
        }
    }

    #[test]
    fn git_folders_without_spaces() {
        let root = std::env::temp_dir().join(format!("qpsh git {}", std::process::id()));
        std::fs::create_dir_all(root.join("usr/bin")).unwrap();
        std::fs::create_dir_all(root.join("cmd")).unwrap();
        std::fs::write(root.join("usr/bin/msys-2.0.dll"), "").unwrap();
        let r = qcore::display_path(&root);
        let list = spaceless_tools(format!("C:/x y/bin;{r}/usr/bin;{r}/cmd;C:/Windows"));
        // (A drive can be without short names.)
        if let Some(s) = qcore::spaceless_path(&format!("{r}/usr/bin")) {
            assert_eq!(list, format!("C:/x y/bin;{s};{r}/cmd;C:/Windows"));
            assert!(!s.contains(' '));
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cmake_with_msvc() {
        let needs = |args: &str, vars: &[(&str, &str)]| {
            let argv: Vec<String> = std::iter::once("cmake").chain(args.split('|')).map(|s| s.to_string()).collect();
            cmake_needs_cl(Path::new("C:/x/cmake.exe"), &argv, |v| vars.iter().find(|(n, _)| *n == v).map(|(_, x)| x.to_string()))
        };
        assert!(needs("-S|.|-B|b|-G|Unix Makefiles", &[]) && needs("..", &[("CC", "")]));
        assert!(!needs("..", &[("CXX", "g++")]) && !needs("..", &[("CMAKE_GENERATOR", "MinGW Makefiles")]));
        for a in ["-G|MinGW Makefiles|..", "-GMSYS Makefiles|..", "--build|b", "-E|echo", "-DCMAKE_C_COMPILER=gcc|..", "-DCMAKE_TOOLCHAIN_FILE=x|.."] {
            assert!(!needs(a, &[]), "{a}");
        }
        assert!(!cmake_needs_cl(Path::new("ninja.exe"), &["ninja".into()], |_| None));
    }

    #[test]
    fn nvcc_has_no_pthread() {
        let argv: Vec<String> = ["nvcc", "a.cu", "-lz", "-pthread"].iter().map(|s| s.to_string()).collect();
        assert_eq!(library_args(Path::new("C:/cuda/bin/nvcc.exe"), &argv, Path::new("C:/"), |_| None), Some(argv[..3].to_vec()));
        assert_eq!(library_args(Path::new("C:/cuda/bin/nvcc.exe"), &argv[..3], Path::new("C:/"), |_| None), None);
    }

    #[test]
    fn unix_library_arguments() {
        let dir = std::env::temp_dir().join(format!("qpsh-libargs-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        for f in ["z.lib", "libpng16.lib"] {
            std::fs::write(dir.join("lib").join(f), "").unwrap();
        }
        let d = qcore::display_path(&dir.join("lib"));
        let run = |exe: &str, args: &str| {
            let argv: Vec<String> = format!("x {args}").split(' ').map(|s| s.to_string()).collect();
            library_args(Path::new(exe), &argv, &dir, |v| (v == "LIBRARY_PATH").then(|| d.clone())).map(|v| v[1..].join(" "))
        };
        assert_eq!(run("C:/x/cl.exe", &format!("a.c -LD -L{d} -lz -lpng16 -lm -link -lz")).unwrap(), format!("a.c -LD {d}/z.lib {d}/libpng16.lib -lm -link -lz"));
        assert_eq!(run("clang-cl.exe", "a.c -Llib -lz -Llib/").unwrap(), format!("a.c -Llib {d}/z.lib"));
        assert_eq!(run("zig.exe", "cc a.c -lz").unwrap(), format!("cc a.c -lz -L{d}"));
        assert_eq!((run("cl.exe", "a.c -link"), run("gcc.exe", "a.c -lz")), (None, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn args() {
        assert_eq!(convert_arg("/c"), None);
        assert_eq!(convert_arg("/c/x").as_deref(), Some("C:/x"));
        assert_eq!(convert_arg("/usr/x"), None);
        assert_eq!(convert_arg("-I/c/x").as_deref(), Some("-IC:/x"));
        assert_eq!(convert_arg("//c").as_deref(), Some("/c"));
        assert_eq!(convert_arg("//srv/share"), None);
        assert_eq!(convert_arg("--prefix=/c/opt").as_deref(), Some("--prefix=C:/opt"));
        assert_eq!(convert_arg("a=/usr/x"), None);
    }
}

/// Executable names on PATH (cached per PATH value).
pub fn path_commands(sh: &Shell) -> Vec<String> {
    static CACHE: std::sync::OnceLock<Mutex<(String, Vec<String>)>> = std::sync::OnceLock::new();
    let path = sh.get("PATH").unwrap_or_default();
    let c = CACHE.get_or_init(|| Mutex::new((String::new(), Vec::new())));
    let mut g = c.lock().unwrap();
    if g.0 == path && !g.1.is_empty() {
        return g.1.clone();
    }
    let exts: Vec<String> = pathext_list(sh).iter().map(|e| e.to_ascii_lowercase()).collect();
    let mut names: Vec<String> = Vec::new();
    for d in split_path_list(&path) {
        let Ok(rd) = std::fs::read_dir(qcore::resolve(&sh.cwd, &d)) else { continue };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let l = n.to_ascii_lowercase();
            if let Some(dot) = l.rfind('.') {
                let ext = &l[dot..];
                if exts.iter().any(|x| x == ext) {
                    names.push(n[..dot].to_string());
                }
            } else if e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                names.push(n);
            }
        }
    }
    names.sort_unstable_by_key(|a| a.to_ascii_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    *g = (path, names.clone());
    names
}
