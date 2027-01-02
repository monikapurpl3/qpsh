//! Import environments set up by Windows batch files — MSVC (`vcvarsall`),
//! Intel oneAPI (`setvars.bat`), or any `.bat` — into the running shell.
//!
//! Running vcvarsall takes seconds, so results are cached per (batch file,
//! its mtime, arguments, relevant input variables) under
//! `%LOCALAPPDATA%\qpsh\envcache`. A cached import takes microseconds.

use crate::shell::exec::Shell;
use std::collections::HashMap;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

/// Serialises imports (parallel make recipes) and remembers results.
fn mem_cache() -> &'static Mutex<HashMap<u64, Vec<(String, Option<String>)>>> {
    static C: OnceLock<Mutex<HashMap<u64, Vec<(String, Option<String>)>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

const NO_CWD: &str = "NoDefaultCurrentDirectoryInExePath";

const MARKER: &str = "::QPSH-ENV-BEGIN::";

/// Variables whose values feed into the batch scripts' results.
const KEY_VARS: &[&str] = &["PATH", "INCLUDE", "LIB", "LIBPATH", "CPATH", "ONEAPI_ROOT", "VSCMD_ARG_TGT_ARCH", "SETVARS_COMPLETED", "CMAKE_PREFIX_PATH", "PKG_CONFIG_PATH"];

fn fnv(data: &[u8], mut h: u64) -> u64 {
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    let d = PathBuf::from(base).join("qpsh").join("envcache");
    std::fs::create_dir_all(&d).ok()?;
    Some(d)
}

fn mtime(p: &Path) -> u64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn upper_env(env: &[(String, String)]) -> HashMap<String, (String, String)> {
    env.iter().map(|(k, v)| (k.to_ascii_uppercase(), (k.clone(), v.clone()))).collect()
}

/// What a batch file gets of the shell's environment: not the variables with several
/// lines, which can't be read back from what `set` prints (configure exports one that is
/// a newline, and would find it empty).
fn batch_env(sh: &mut Shell) -> Vec<(String, String)> {
    sh.native_env_pairs().iter().filter(|(_, v)| !v.contains(['\n', '\r'])).cloned().collect()
}

/// Run `bat args` through cmd and return the resulting full environment.
fn run_bat(sh: &mut Shell, env: &[(String, String)], bat: &Path, args: &[String]) -> Result<Vec<(String, String)>, String> {
    let comspec = sh.get("ComSpec").or_else(|| sh.get("COMSPEC")).unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".into());
    let mut inner = String::new();
    inner.push_str("call \"");
    inner.push_str(&bat.to_string_lossy().replace('/', "\\"));
    inner.push('"');
    for a in args {
        inner.push(' ');
        crate::sys::quote_cmd_arg(&mut inner, a);
    }
    inner.push_str(" >nul 2>&1 & echo ");
    inner.push_str(MARKER);
    inner.push_str(" & set");
    let mut cmd = std::process::Command::new(&comspec);
    cmd.raw_arg(format!("/u /d /s /c \"{inner}\""));
    cmd.env_clear();
    for (k, v) in env.iter() {
        cmd.env(k, v);
    }
    // Intel's setvars.bat calls the vars.bat of each directory it goes to,
    // which cmd doesn't find with this set.
    cmd.env_remove(NO_CWD);
    cmd.current_dir(&sh.cwd);
    cmd.stdin(std::process::Stdio::null());
    cmd.stderr(std::process::Stdio::inherit());
    let out = cmd.output().map_err(|e| format!("cannot run cmd: {e}"))?;
    // /u: internal commands write UTF-16LE to pipes.
    let wide: Vec<u16> = out.stdout.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let text = String::from_utf16_lossy(&wide);
    let pos = text.find(MARKER).ok_or_else(|| "batch file produced no environment".to_string())?;
    let mut res = Vec::new();
    for line in text[pos + MARKER.len()..].lines() {
        let line = line.trim_end_matches('\r');
        if let Some(eq) = line[1.min(line.len())..].find('=') {
            let eq = eq + 1.min(line.len());
            let (k, v) = (&line[..eq], &line[eq + 1..]);
            if !k.is_empty() && !k.starts_with('=') {
                res.push((k.to_string(), v.to_string()));
            }
        }
    }
    Ok(res)
}

/// Compute the delta between the input and output environments.
fn delta(before: &[(String, String)], after: &[(String, String)]) -> Vec<(String, Option<String>)> {
    let b = upper_env(before);
    let a = upper_env(after);
    let mut d = Vec::new();
    for (ku, (k, v)) in &a {
        match b.get(ku) {
            Some((_, bv)) if bv == v => {}
            _ => d.push((if ku == "PATH" { "PATH".to_string() } else { k.clone() }, Some(v.clone()))),
        }
    }
    for (ku, (k, _)) in &b {
        if !a.contains_key(ku) && ku != "PWD" && ku != "SHLVL" && ku != "_" && !ku.eq_ignore_ascii_case(NO_CWD) {
            d.push((k.clone(), None));
        }
    }
    d.sort();
    d
}

fn apply(sh: &mut Shell, d: &[(String, Option<String>)]) {
    for (k, v) in d {
        match v {
            Some(v) => {
                let val = if k == "PATH" { crate::shell::lookup::shell_path_list(v) } else { v.clone() };
                if k == "PATH" {
                    // What the toolchain adds; what the script had put in
                    // front keeps its place before the built-in tools.
                    let had = crate::shell::lookup::split_path_list(&sh.get_str("PATH"));
                    let new = crate::shell::lookup::split_path_list(&val);
                    crate::shell::lookup::add_quiet_dirs(new.iter().filter(|d| !had.contains(d)).map(|d| d.as_str()));
                }
                let _ = sh.set_exported(k, val);
            }
            None => {
                let _ = sh.unset(k);
            }
        }
    }
    crate::shell::lookup::clear_cache();
}

fn serialize(d: &[(String, Option<String>)]) -> String {
    let mut s = String::new();
    for (k, v) in d {
        match v {
            Some(v) => s.push_str(&format!("+{k}={v}\n")),
            None => s.push_str(&format!("-{k}\n")),
        }
    }
    s
}

fn deserialize(s: &str) -> Vec<(String, Option<String>)> {
    let mut d = Vec::new();
    for line in s.lines() {
        if let Some(r) = line.strip_prefix('+') {
            if let Some((k, v)) = r.split_once('=') {
                d.push((k.to_string(), Some(v.to_string())));
            }
        } else if let Some(k) = line.strip_prefix('-') {
            d.push((k.to_string(), None));
        }
    }
    d
}

/// Import the environment produced by `bat args`. Returns exit status.
pub fn import(sh: &mut Shell, bat: &Path, args: &[String], quiet: bool, refresh: bool) -> i32 {
    if !bat.is_file() {
        sh.error(format!("{}: No such file", qcore::display_path(bat)));
        return 1;
    }
    let env = batch_env(sh);
    let up = upper_env(&env);
    let mut h = fnv(bat.to_string_lossy().to_ascii_lowercase().as_bytes(), 0xcbf29ce484222325);
    // (0.2.0's results could have variables of the script that ran then.)
    h = fnv(b"2", h);
    h = fnv(&mtime(bat).to_le_bytes(), h);
    for a in args {
        h = fnv(a.as_bytes(), h);
        h = fnv(b"\0", h);
    }
    for k in KEY_VARS {
        if let Some((_, v)) = up.get(*k) {
            h = fnv(k.as_bytes(), h);
            h = fnv(v.as_bytes(), h);
        }
        h = fnv(b"\x01", h);
    }
    // Hold the lock for the whole import: concurrent callers wait, then
    // hit the memory cache.
    let mut mem = mem_cache().lock().unwrap_or_else(|e| e.into_inner());
    if !refresh {
        if let Some(d) = mem.get(&h) {
            let d = d.clone();
            drop(mem);
            apply(sh, &d);
            return 0;
        }
    }
    let cache = cache_dir().map(|d| d.join(format!("{h:016x}.env")));
    if !refresh {
        if let Some(c) = &cache {
            if let Ok(s) = std::fs::read_to_string(c) {
                let d = deserialize(&s);
                if !d.is_empty() {
                    mem.insert(h, d.clone());
                    drop(mem);
                    apply(sh, &d);
                    return 0;
                }
            }
        }
    }
    if !quiet {
        let _ = writeln!(sh.stderr(), "qpsh: importing environment from {} (cached afterwards)", qcore::display_path(bat));
    }
    let after = match run_bat(sh, &env, bat, args) {
        Ok(a) => a,
        Err(e) => {
            sh.error(e);
            return 1;
        }
    };
    let d = delta(&env, &after);
    if d.is_empty() {
        sh.error(format!("{}: no environment changes (did it fail?)", qcore::display_path(bat)));
        return 1;
    }
    if let Some(c) = &cache {
        let _ = std::fs::write(c, serialize(&d));
    }
    mem.insert(h, d.clone());
    drop(mem);
    apply(sh, &d);
    0
}

/// Programs organic gets from conda-forge when nothing provides them
/// (command, conda package), if the user agrees.
pub const PROVIDED_TOOLS: &[(&str, &str)] = &[("perl", "perl")];

/// Packages already fetched (or tried) by this process.
static PROVISIONED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Ask the user, on the terminal whatever a command's input and output are.
/// None: nobody is there to ask. (A program without a window can have a
/// console too: what counts is where qpsh itself was started.)
fn ask(question: &str) -> Option<bool> {
    use std::io::{IsTerminal, Read};
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return None;
    }
    let open = |n: &str| std::fs::OpenOptions::new().read(true).write(true).open(n).ok();
    let (mut input, mut output) = (open("CONIN$")?, open("CONOUT$")?);
    write!(output, "{question} [y/N] ").ok()?;
    let mut line = Vec::new();
    let mut b = [0u8; 256];
    while let Ok(n @ 1..) = input.read(&mut b) {
        line.extend_from_slice(&b[..n]);
        if line.contains(&b'\n') {
            break;
        }
    }
    Some(!qcore::interrupted() && matches!(String::from_utf8_lossy(&line).trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// Get a missing tool from conda-forge into organic's global environment, if
/// the user says so (once per process; parallel jobs wait for the first).
/// Returns true if `tool` now resolves in `sh`.
pub fn provision(sh: &mut Shell, tool: &str) -> bool {
    let Some(&(_, pkg)) = PROVIDED_TOOLS.iter().find(|(c, _)| *c == tool) else { return false };
    let auto = sh.get("QPSH_AUTO_PERL");
    if auto.as_deref() == Some("0") {
        return false;
    }
    let mut done = PROVISIONED.lock().unwrap_or_else(|e| e.into_inner());
    if !done.iter().any(|p| p == pkg) {
        done.push(pkg.to_string());
        let yes = auto.as_deref() == Some("1") || match ask(&format!("qpsh: {tool} is needed here and isn't installed. Get it from conda-forge, for all your projects?")) {
            Some(yes) => yes,
            None => {
                let _ = writeln!(sh.stderr(), "qpsh: {tool} is needed here and isn't installed: `organic add -g {pkg}` gets it from conda-forge");
                false
            }
        };
        if !yes {
            return false;
        }
        let Some((f, canon)) = crate::applets::find("organic") else { return false };
        let argv: Vec<String> = ["organic", "add", "-g", pkg].iter().map(|s| s.to_string()).collect();
        if crate::host::run_applet(sh, f, canon, &argv) != 0 {
            return false;
        }
    }
    drop(done);
    organic_refresh(sh);
    // (`resolve` would come here again.)
    !matches!(crate::shell::lookup::resolve_inner(sh, tool), crate::shell::lookup::Resolved::NotFound)
}

static VS_FAILED: AtomicBool = AtomicBool::new(false);
static ONEAPI_FAILED: AtomicBool = AtomicBool::new(false);
static NOTED_VS: AtomicBool = AtomicBool::new(false);
static NOTED_ONEAPI: AtomicBool = AtomicBool::new(false);
static NOTED_LLVM: AtomicBool = AtomicBool::new(false);

/// GNU's `windres` where there is only LLVM's `llvm-rc`: that is both, and goes
/// by the name of its file. It gets a copy with the other name.
pub fn windres(rc: &Path) -> Option<PathBuf> {
    let m = std::fs::metadata(rc).ok()?;
    let id = format!("{} {} {:?}", rc.display(), m.len(), m.modified().ok());
    let id = &qcore::hash::hex(&qcore::hash::sha256(id.as_bytes()))[..8];
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("qpsh").join(format!("windres-{id}"));
    let exe = dir.join("windres.exe");
    if !exe.is_file() {
        let part = dir.join(format!("part-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok()?;
        // Of two that do this at a time, one is enough.
        if std::fs::copy(rc, &part).and_then(|_| std::fs::rename(&part, &exe)).is_err() {
            let _ = std::fs::remove_file(&part);
        }
    }
    exe.is_file().then_some(exe)
}

/// Is this the copy that [`windres`] makes?
pub fn own_windres(p: &Path) -> bool {
    let named = |p: Option<&Path>, n: &str| p.and_then(|p| p.file_name()).is_some_and(|f| f.to_string_lossy().starts_with(n));
    named(Some(p), "windres.") && named(p.parent(), "windres-") && named(p.parent().and_then(|p| p.parent()), "qpsh")
}

/// LLVM's installer doesn't add it to PATH unless told to, and Visual
/// Studio's clang never is: add the folder that has `tool`, at the end. Also
/// for `ar`, `nm`, `ld`... that LLVM has under other names. (Not for `gcc` and
/// `gfortran`: that there is none may be what a script wants to know.)
fn find_llvm(sh: &mut Shell, tool: &str) -> bool {
    let own = tool.starts_with("llvm-") || matches!(tool, "clang" | "clang++" | "clang-cl" | "clang-cpp" | "lld-link" | "ld.lld" | "clang-format" | "clang-tidy");
    let names = if own { &[tool][..] } else { crate::shell::lookup::fallbacks(tool) };
    if names.is_empty() || matches!(tool, "gcc" | "g++" | "gfortran" | "f77" | "f95" | "fc") {
        return false;
    }
    // (Git Bash has it in capitals.)
    let pf = sh.get("ProgramFiles").or_else(|| sh.get("PROGRAMFILES")).unwrap_or_else(|| r"C:\Program Files".into());
    let mut dirs = vec![Path::new(&pf).join(r"LLVM\bin")];
    dirs.extend(vs_roots(sh).iter().map(|r| r.join(r"VC\Tools\Llvm\x64\bin")));
    let Some((dir, tool)) = dirs.iter().find_map(|d| Some((d, names.iter().find(|n| d.join(format!("{n}.exe")).is_file())?))) else { return false };
    if matches!(names, ["clang" | "clang++", _, ..]) && organic::toolchain::wrong_substitute(&sh.cwd, &family_env(sh), &dir.join(format!("{tool}.exe"))) {
        return false;
    }
    let dir = dir.to_string_lossy().replace('\\', "/");
    let path = sh.get_str("PATH");
    if crate::shell::lookup::split_path_list(&path).iter().any(|d| d.replace('\\', "/").eq_ignore_ascii_case(&dir)) {
        return false;
    }
    apply(sh, &[("PATH".to_string(), Some(if path.is_empty() { dir.clone() } else { format!("{path};{dir}") }))]);
    if !NOTED_LLVM.swap(true, Ordering::Relaxed) {
        let _ = writeln!(sh.stderr(), "qpsh: using '{tool}' from {dir} (set QPSH_AUTO_ENV=0 to disable)");
    }
    true
}

/// The variables that say which compilers are used, for organic.
pub fn family_env(sh: &Shell) -> Vec<(String, String)> {
    organic::toolchain::COMPILERS.iter().chain(&["PATH", organic::toolchain::VAR]).filter_map(|&k| Some((k.to_string(), sh.get(k)?))).collect()
}

/// Is this a command that isn't on PATH but may be found when it's run
/// ([`auto_import`])? Only by its name.
pub fn may_find(name: &str) -> bool {
    let n = name.strip_suffix(".exe").unwrap_or(name);
    !crate::shell::lookup::fallbacks(n).is_empty()
        || n.starts_with("llvm-")
        || PROVIDED_TOOLS.iter().any(|(c, _)| *c == n)
        || matches!(n, "cl" | "link" | "lib" | "nmake" | "rc" | "mt" | "ml" | "ml64" | "dumpbin" | "editbin" | "midl" | "cvtres" | "undname" | "msbuild" | "clang" | "clang++" | "clang-cl" | "clang-cpp" | "lld-link" | "ld.lld" | "clang-format" | "clang-tidy" | "icx" | "icpx" | "ifx" | "ifort" | "icx-cl" | "dpcpp")
}

/// Load a toolchain environment on demand. `path` is where the command
/// was found (None = not found). Returns true if the environment changed,
/// in which case the caller should resolve the command again.
pub fn auto_import(sh: &mut Shell, name: &str, path: Option<&Path>) -> bool {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).to_ascii_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base).to_string();
    if path.is_none() && PROVIDED_TOOLS.iter().any(|(c, _)| *c == base) {
        return provision(sh, &base);
    }
    if sh.get("QPSH_AUTO_ENV").as_deref() == Some("0") {
        return false;
    }
    // The MSVC environment is loaded when vcvars' marker is missing (LIB
    // alone may hold organic's prefix directories).
    let lib_unset = sh.get("VCToolsInstallDir").is_none_or(|v| v.trim().is_empty());
    let msvc_tool = matches!(base.as_str(), "cl" | "link" | "lib" | "nmake" | "rc" | "mt" | "ml" | "ml64" | "dumpbin" | "editbin" | "midl" | "cvtres" | "undname" | "msbuild");
    // Build tools that look for the compiler on PATH themselves (CMake's
    // Makefile and Ninja generators, Meson, Ninja running cl).
    // nvcc only works with cl, and jom is an nmake with several jobs.
    // Qt's qmake asks cl for its version, if this Qt is for cl.
    let qt = matches!(base.as_str(), "qmake" | "qmake6") && lib_unset && path.is_some_and(crate::dlls::is_msvc);
    let build_tool = matches!(base.as_str(), "cmake" | "meson" | "ninja" | "nvcc" | "jom") && path.is_some() || qt;
    // These find the compiler without any environment, but clang-cl and
    // lld-link take INCLUDE and LIB for a complete one when they are set:
    // with only organic's folders there, the C runtime would be missing.
    let reads_include = matches!(base.as_str(), "cargo" | "rustc") && path.is_some() && sh.get("INCLUDE").is_some_and(|v| !v.trim().is_empty());
    // They get the environment of the compiler they will use: with CC=icx
    // Intel's, and none for gcc.
    let finds_compiler = (build_tool || reads_include) && (qt || matches!(base.as_str(), "nvcc" | "jom") || !organic::family_from(&sh.cwd, &family_env(sh)).0.mingw());
    let is_intel = |b: &str| matches!(b, "icx" | "icpx" | "ifx" | "ifort" | "icx-cl" | "dpcpp");
    if build_tool {
        let named = ["CC", "CXX", "FC"].iter().filter_map(|k| sh.get(k)).find_map(|v| v.split_whitespace().map(|w| w.trim_end_matches(".exe")).find(|w| is_intel(w)).map(|w| w.to_string()));
        if let Some(cc) = named.filter(|cc| crate::shell::lookup::find_in_path(sh, cc).is_none()) {
            return auto_import(sh, &cc, None);
        }
    }
    if path.is_none() && find_llvm(sh, &base) {
        return true;
    }
    // (Its preprocessor is clang.)
    let windres = base == "windres" && path.is_some_and(own_windres);
    let clang_native = windres || matches!(base.as_str(), "clang" | "clang++" | "clang-cl" | "lld-link" | "cc" | "c++" | "flang" | "flang-new" | "gfortran" | "f77" | "f95" | "fc")
        && path.is_some_and(|p| {
            let s = p.to_string_lossy().to_ascii_lowercase();
            !crate::shell::gnuld::mingw_folder(p)
                && (s.contains("clang") || s.contains("flang") || base.starts_with("clang") || base == "lld-link")
        });
    let intel = is_intel(&base) && path.is_none();
    // An MSVC or Windows SDK tool run by its full path (FFmpeg's mslink:
    // "$(dirname cl)/link"; CMake's rc and mt) still needs LIB/INCLUDE; a
    // tool of the same name elsewhere doesn't.
    let in_vs = path.is_some_and(|p| {
        let s = p.to_string_lossy().to_ascii_lowercase().replace('/', "\\");
        s.contains("\\microsoft visual studio\\") || s.contains("\\vc\\tools\\msvc\\") || s.contains("\\windows kits\\")
    });
    let msvc = msvc_tool && (path.is_none() || in_vs);
    // What Intel's compiler made needs its libraries: once it has run here, its
    // environment, which has Microsoft's in it, is the one for `link` as well.
    let intel = intel || (msvc && lib_unset && NOTED_ONEAPI.load(Ordering::Relaxed));
    if !intel && (msvc || clang_native || finds_compiler) && lib_unset && !VS_FAILED.load(Ordering::Relaxed) {
        let st = vsenv(sh, &["-q".to_string()]);
        if st != 0 {
            VS_FAILED.store(true, Ordering::Relaxed);
            return false;
        }
        if !NOTED_VS.swap(true, Ordering::Relaxed) {
            let _ = writeln!(sh.stderr(), "qpsh: loaded the MSVC x64 environment for '{base}' (set QPSH_AUTO_ENV=0 to disable)");
        }
        return true;
    }
    if intel && !ONEAPI_FAILED.load(Ordering::Relaxed) {
        let st = oneapi(sh, &["-q".to_string()]);
        if st != 0 {
            ONEAPI_FAILED.store(true, Ordering::Relaxed);
            return false;
        }
        if !NOTED_ONEAPI.swap(true, Ordering::Relaxed) {
            let _ = writeln!(sh.stderr(), "qpsh: loaded the Intel oneAPI environment for '{base}' (set QPSH_AUTO_ENV=0 to disable)");
        }
        return true;
    }
    false
}

/// Does this start CMake or Meson to configure a new build? They look for a
/// compiler then, and stay with it later.
fn configures(argv: &[String]) -> bool {
    let name = |a: &String| a.rsplit(['/', '\\']).next().unwrap_or(a).trim_end_matches(".exe").split(['@', '=', '>', '<', '~']).next().unwrap_or("").to_ascii_lowercase();
    let runner = argv.first().is_some_and(|a| matches!(name(a).as_str(), "uv" | "uvx" | "pipx"));
    let Some(at) = argv.iter().position(|a| matches!(name(a).as_str(), "cmake" | "meson")).filter(|&i| i == 0 || runner) else { return false };
    let args = &argv[at + 1..];
    if name(&argv[at]) == "meson" {
        return args.first().is_some_and(|a| a == "setup");
    }
    !args.is_empty() && !args.iter().any(|a| matches!(a.as_str(), "--build" | "--install" | "--open" | "--workflow" | "-E" | "-P" | "-N" | "--version" | "--help"))
}

/// CMake and Meson take the gcc on PATH when no compiler is named, and here
/// too: Microsoft's environment would make them take cl. Not when the
/// project has libraries of organic's (for cl unless its organic.toml says
/// something else), nor in a build folder that is there already.
pub fn keeps_gcc(sh: &mut Shell, argv: &[String]) -> bool {
    if !configures(argv) || ["CC", "CXX", "FC", "VCToolsInstallDir", "CMAKE_TOOLCHAIN_FILE", organic::toolchain::VAR].iter().any(|k| sh.get(k).is_some_and(|v| !v.is_empty())) {
        return false;
    }
    let made = |d: &str| {
        let d = qcore::resolve(&sh.cwd, d);
        qcore::is_file(&d.join("CMakeCache.txt")) || d.join("meson-info").is_dir()
    };
    if organic::prefix::project_root(&sh.cwd).is_some() || made(".") || argv[1..].iter().any(|a| made(a.strip_prefix("-B").unwrap_or(a))) {
        return false;
    }
    ["gcc", "g++"].iter().all(|c| crate::shell::lookup::find_in_path(sh, c).is_some())
}

/// How many of the first arguments may name a build tool: `python meson.py`, or
/// `uv tool run --quiet --from meson meson`, which is what organic's builds use.
fn tool_args(argv: &[String]) -> usize {
    let first = argv.first().map(|a| a.rsplit(['/', '\\']).next().unwrap_or(a).to_ascii_lowercase()).unwrap_or_default();
    if matches!(first.trim_end_matches(".exe"), "uv" | "uvx") { 12 } else { 3 }
}

/// Meson with LLVM's clang for Microsoft's libraries, and no word on the linker:
/// is LLVM's there? Meson makes thin archives with llvm-ar, and Microsoft's
/// linker, which some versions of clang start, can't read them.
pub fn meson_wants_lld(sh: &mut Shell, argv: &[String]) -> bool {
    let meson = |a: &String| a.rsplit(['/', '\\']).next().unwrap_or(a).to_ascii_lowercase().starts_with("meson");
    if !argv.iter().take(tool_args(argv)).any(meson) || !configures(argv) || ["CC_LD", "CXX_LD"].iter().any(|k| sh.get(k).is_some_and(|v| !v.is_empty())) {
        return false;
    }
    let Some(cc) = sh.get("CC").filter(|c| !c.contains(' ')) else { return false };
    let stem = cc.rsplit(['/', '\\']).next().unwrap_or(&cc).to_ascii_lowercase();
    if stem.trim_end_matches(".exe") != "clang" || organic::toolchain::of_compiler(&cc, &family_env(sh)) != Some(organic::Family::Msvc) {
        return false;
    }
    crate::shell::lookup::find_in_path(sh, &cc).is_some_and(|p| qcore::is_file(&p.with_file_name("lld-link.exe")))
}

/// PATH for a build tool that will look for a pkg-config itself, if there is none
/// on it: a qpsh.exe that isn't installed has no such file next to it. It gets a
/// link to this program under that name, in a folder of its own at the end. Strawberry
/// Perl's pkg-config.bat counts as none (it finds no libraries of anyone else, and Meson
/// refuses it): the folder comes first then.
pub fn path_with_pkg_config(sh: &mut Shell, argv: &[String]) -> Option<String> {
    let tool = |a: &String| {
        let b = a.rsplit(['/', '\\']).next().unwrap_or(a).to_ascii_lowercase();
        matches!(b.trim_end_matches(".exe"), "cmake" | "ninja") || b.starts_with("meson")
    };
    if !argv.iter().take(tool_args(argv)).any(tool) || sh.get("PKG_CONFIG").is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let found = ["pkg-config", "pkgconf"].iter().find_map(|n| crate::shell::lookup::find_in_path(sh, n));
    let perls = found.as_ref().is_some_and(|p| !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) && qcore::is_file(&p.with_file_name("perl.exe")));
    if found.is_some() && !perls {
        return None;
    }
    let me = std::env::current_exe().ok()?;
    let dir = if !perls && qcore::is_file(&me.with_file_name("pkg-config.exe")) { me.parent()?.to_path_buf() } else { organic::bin_dir() };
    let file = dir.join("pkg-config.exe");
    let of = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.len(), m.modified().ok()));
    if of(&file).is_none_or(|f| Some(f) != of(&me)) && !file.parent().is_some_and(|d| me.parent() == Some(d)) {
        std::fs::create_dir_all(&dir).ok()?;
        let part = dir.join(format!("pkg-config.{}", std::process::id()));
        std::fs::hard_link(&me, &part).or_else(|_| std::fs::copy(&me, &part).map(|_| ())).ok()?;
        // (One that runs stays: it does as well.)
        if std::fs::rename(&part, &file).is_err() {
            let _ = std::fs::remove_file(&part);
        }
    }
    let (path, dir) = (sh.get_str("PATH"), qcore::display_path(&dir));
    qcore::is_file(&file).then(|| if perls { format!("{dir};{path}") } else { format!("{};{dir}", path.trim_end_matches(';')) })
}

struct Opts {
    quiet: bool,
    refresh: bool,
    rest: Vec<String>,
}

fn parse_opts(args: &[String]) -> Opts {
    let mut o = Opts { quiet: false, refresh: false, rest: Vec::new() };
    for a in args {
        match a.as_str() {
            "-q" | "--quiet" => o.quiet = true,
            "-r" | "--refresh" => o.refresh = true,
            _ => o.rest.push(a.clone()),
        }
    }
    o
}

/// Installation paths from the Visual Studio installer's instance records
/// (`ProgramData\Microsoft\VisualStudio\Packages\_Instances\*\state.json`).
pub fn vs_instance_records(program_data: &Path) -> Vec<PathBuf> {
    let dir = program_data.join(r"Microsoft\VisualStudio\Packages\_Instances");
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(&dir) else { return out };
    for e in rd.flatten() {
        let Ok(json) = std::fs::read_to_string(e.path().join("state.json")) else { continue };
        let Some(i) = json.find("\"installationPath\"") else { continue };
        let rest = &json[i + 18..];
        let Some(q) = rest.find('"') else { continue };
        let mut val = String::new();
        let mut esc = false;
        for c in rest[q + 1..].chars() {
            match (esc, c) {
                (true, c) => {
                    val.push(c);
                    esc = false;
                }
                (false, '\\') => esc = true,
                (false, '"') => break,
                (false, c) => val.push(c),
            }
        }
        let p = PathBuf::from(val);
        if p.is_dir() {
            out.push(p);
        }
    }
    out
}

/// Every installed Visual Studio instance root, newest version first.
fn vs_roots(sh: &Shell) -> Vec<PathBuf> {
    let mut roots: Vec<(String, PathBuf)> = Vec::new();
    // The installer's instance records (what vswhere itself reads; vswhere
    // is not used: it is unreliable). They cover any install location.
    let pdata = sh.get("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
    let pf86 = sh.get("ProgramFiles(x86)").unwrap_or_else(|| r"C:\Program Files (x86)".into());
    for p in vs_instance_records(Path::new(&pdata)) {
        if !roots.iter().any(|(_, r)| r == &p) {
            roots.push((String::new(), p));
        }
    }
    // Fallback scan: <ProgramFiles>\Microsoft Visual Studio\<ver>\<edition>.
    let pf = sh.get("ProgramFiles").unwrap_or_else(|| r"C:\Program Files".into());
    for base in [pf, pf86] {
        let dir = Path::new(&base).join("Microsoft Visual Studio");
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for ver in rd.flatten() {
                if let Ok(rd2) = std::fs::read_dir(ver.path()) {
                    for ed in rd2.flatten() {
                        let p = ed.path();
                        if p.join(r"VC\Auxiliary\Build\vcvarsall.bat").is_file() && !roots.iter().any(|(_, r)| r == &p) {
                            roots.push((String::new(), p));
                        }
                    }
                }
            }
        }
    }
    for (k, p) in roots.iter_mut() {
        // Sort key: version directory name (e.g. "18", "2022") then edition.
        let ver = p.parent().and_then(|v| v.file_name()).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let n: u32 = ver.parse().unwrap_or(0);
        // Map year-style names onto major versions so 18 > 2022 (=17).
        let major = match n {
            2017 => 15,
            2019 => 16,
            2022 => 17,
            x => x,
        };
        let ed = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let rank = match ed.as_str() {
            "Enterprise" => 4,
            "Professional" => 3,
            "Community" => 2,
            "BuildTools" => 1,
            _ => 0,
        };
        *k = format!("{major:04}{rank}");
    }
    roots.sort_by(|a, b| b.0.cmp(&a.0));
    roots.into_iter().map(|(_, p)| p).filter(|p| p.join(r"VC\Auxiliary\Build\vcvarsall.bat").is_file()).collect()
}

/// `vsenv [-q] [-r] [arch] [vcvarsall args...]` — import the MSVC environment.
pub fn vsenv(sh: &mut Shell, args: &[String]) -> i32 {
    let o = parse_opts(args);
    if o.rest.iter().any(|a| a == "-h" || a == "--help") {
        let _ = writeln!(
            sh.stdout(),
            "usage: vsenv [-q] [-r] [ARCH] [ARGS...]\n  Import the Visual Studio developer environment (vcvarsall.bat).\n  ARCH: x64 (default), x86, arm64, x64_x86, x64_arm64...\n  -q quiet, -r re-run instead of using the cache.\n  VSINSTALLDIR selects an instance; otherwise the newest is used."
        );
        return 0;
    }
    let root = match sh.get("QPSH_VSINSTALLDIR").map(PathBuf::from).or_else(|| vs_roots(sh).into_iter().next()) {
        Some(r) => r,
        None => {
            sh.error("vsenv: no Visual Studio installation with C++ tools found");
            return 1;
        }
    };
    let bat = root.join(r"VC\Auxiliary\Build\vcvarsall.bat");
    let mut rest = o.rest;
    if rest.is_empty() {
        rest.push("x64".into());
    }
    import(sh, &bat, &rest, o.quiet, o.refresh)
}

/// `oneapi [-q] [-r] [setvars args...]` — import Intel oneAPI.
pub fn oneapi(sh: &mut Shell, args: &[String]) -> i32 {
    let o = parse_opts(args);
    let root = sh
        .get("ONEAPI_ROOT")
        .map(PathBuf::from)
        .filter(|p| p.join("setvars.bat").is_file())
        .or_else(|| {
            let pf86 = sh.get("ProgramFiles(x86)").unwrap_or_else(|| r"C:\Program Files (x86)".into());
            let p = Path::new(&pf86).join(r"Intel\oneAPI");
            p.join("setvars.bat").is_file().then_some(p)
        });
    let root = match root {
        Some(r) => r,
        None => {
            sh.error("oneapi: Intel oneAPI (setvars.bat) not found; set ONEAPI_ROOT");
            return 1;
        }
    };
    let mut rest = o.rest;
    if !rest.iter().any(|a| a == "--force") {
        rest.push("--force".into());
    }
    import(sh, &root.join("setvars.bat"), &rest, o.quiet, o.refresh)
}

/// `batenv FILE.bat [args...]` — import whatever a batch file sets.
pub fn batenv(sh: &mut Shell, file: &str, args: &[String]) -> i32 {
    let o = parse_opts(args);
    let p = qcore::resolve(&sh.cwd, file);
    import(sh, &p, &o.rest, o.quiet, o.refresh)
}

/// organic: apply the library prefixes of the current directory (vcpkg,
/// conda, pixi, ORGANIC_PREFIX) to PATH, INCLUDE, LIB, PKG_CONFIG_PATH and
/// CMAKE_PREFIX_PATH, undoing what the previous directory added. Called at
/// startup and after every directory change; cheap when nothing changed.
pub fn organic_refresh(sh: &mut Shell) {
    sh.organic_stale = false;
    sh.organic_gen = organic::generation();
    let off = sh.get("ORGANIC_AUTO").as_deref() == Some("0");
    // Only the variables detection reads (building the whole environment
    // on every cd costs more than the lookups).
    let env: Vec<(String, String)> = organic::DETECT_VARS.iter().filter_map(|&k| sh.get(k).map(|v| (k.to_string(), v))).collect();
    let act = if off { std::sync::Arc::new((Vec::new(), organic::entries(&[]), Vec::new())) } else { organic::activation(&sh.cwd, &env) };
    let (prefixes, wanted) = (&act.0, act.1.clone());
    let key: String = wanted.iter().map(|(v, e)| format!("{v}={}", e.join(";"))).collect::<Vec<_>>().join("|");
    // Said on entering it at a prompt; by scripts once, whatever shells
    // and subshells they start.
    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let blocked = act.2.first().map(|p| p.source.clone()).unwrap_or_default();
    if blocked != sh.organic_blocked {
        let prompt = sh.interactive && sh.subshell == 0;
        let first = || {
            let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
            let new = !said.contains(&blocked) && sh.get("ORGANIC_BLOCKED").as_deref() != Some(&blocked);
            said.push(blocked.clone());
            new
        };
        if !blocked.is_empty() && (first() || prompt) {
            let (on, off) = if prompt { ("\x1b[2m", "\x1b[0m") } else { ("", "") };
            let labels: Vec<String> = act.2.iter().map(|p| p.label()).collect();
            let _ = writeln!(sh.stderr(), "{on}organic: not using {} in {blocked}: {}{off}", labels.join(", "), organic::UNTRUSTED);
            let _ = sh.set_exported("ORGANIC_BLOCKED", blocked.clone());
        }
        sh.organic_blocked = blocked;
    }
    if key == sh.organic_key {
        return;
    }
    let mut path_changed = false;
    for (var, added) in std::mem::take(&mut sh.organic_added) {
        if let Some(cur) = sh.get(&var) {
            let v = organic::remove(&cur, &added);
            if v.is_empty() {
                let _ = sh.unset(&var);
            } else {
                let _ = sh.set_exported(&var, v);
            }
        }
        path_changed |= var == "PATH";
    }
    for (var, add) in wanted {
        if add.is_empty() {
            continue;
        }
        let add: Vec<String> = if var == "PATH" { add.iter().map(|e| e.replace('\\', "/")).collect() } else { add };
        if var == "PATH" {
            crate::shell::lookup::add_quiet_dirs(add.iter().map(|d| d.as_str()));
        }
        let cur = sh.get(var);
        let (v, added) = organic::prepend(cur.as_deref(), &add);
        // Without anything new, another compiler's libraries may have gone.
        if added.is_empty() && cur.is_some_and(|c| organic::split_list(&c).len() == organic::split_list(&v).len()) {
            continue;
        }
        let _ = sh.set_exported(var, v);
        path_changed |= var == "PATH";
        if !added.is_empty() {
            sh.organic_added.push((var.to_string(), added));
        }
    }
    let was_active = !sh.organic_key.is_empty();
    sh.organic_key = key;
    if path_changed {
        crate::shell::lookup::clear_cache();
    }
    if sh.interactive && sh.subshell == 0 {
        let labels: Vec<String> = prefixes.iter().map(|p| p.label()).collect();
        let msg = if labels.is_empty() {
            if was_active { "organic: left the project's library prefixes".to_string() } else { return }
        } else {
            format!("organic: using {}", labels.join(", "))
        };
        let _ = writeln!(sh.stderr(), "\x1b[2m{msg}\x1b[0m");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_build_folder() {
        let c = |s: &str| configures(&s.split(' ').map(str::to_string).collect::<Vec<_>>());
        for s in ["cmake -G Ninja -B b", "C:/x/cmake.exe ..", "meson setup b", "uvx meson setup b", "uvx meson@1.9 setup b --prefix=/x"] {
            assert!(c(s), "{s}");
        }
        for s in ["cmake --build b", "cmake -E copy a b", "cmake -P x.cmake", "cmake", "meson compile -C b", "uvx ruff cmake", "ninja", "echo cmake .."] {
            assert!(!c(s), "{s}");
        }
    }
}
