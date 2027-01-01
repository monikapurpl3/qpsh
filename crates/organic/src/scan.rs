//! `organic scan`: read a project's build files (CMake, Meson, autoconf,
//! hand-written configure scripts, makefiles), list the libraries it can
//! use, say which are already available and what `organic add` would
//! install for the others (a conda-forge package, else a vcpkg port, else
//! what [`crate::sources`] finds). Where the project itself says where a
//! library's source is (FetchContent, ExternalProject, CPM, Meson's wraps),
//! that counts too.
//!
//! This reads the files, it doesn't run them: it finds `find_package`,
//! `pkg_check_modules`, `dependency()`, `PKG_CHECK_MODULES`, `AC_CHECK_LIB`,
//! pkg-config calls and `-l` flags, and works out from where they appear
//! whether a library is required or behind an option.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// A pkg-config module.
    Pkg,
    /// A CMake package (find_package).
    Cmake,
    /// A library to link (-lfoo, find_library, AC_CHECK_LIB).
    Lib,
    /// A header to include.
    Header,
}

#[derive(Clone, Debug)]
pub struct Want {
    pub kind: Kind,
    /// Names the build accepts for it (alternatives).
    pub names: Vec<String>,
    /// Some(true): the build fails without it; Some(false): optional.
    pub required: Option<bool>,
    /// The switch that turns it on (`--enable-libx264`, `-Dglib=enabled`,
    /// `CURL_USE_LIBPSL`).
    pub option: Option<String>,
    /// How the build asks for it, for the report.
    pub asked: String,
    pub file: String,
    pub line: usize,
}

/// Build files found and what they ask for.
pub struct Scan {
    pub files: Vec<PathBuf>,
    pub wants: Vec<Want>,
    /// Programs the build looks for (find_package(Perl) ...), not libraries.
    pub tools: Vec<String>,
    /// Libraries whose source the build files name: (name, `[source]` spec).
    pub declared: Vec<(String, String)>,
    /// The oldest version it takes of what it asks for: (name, version).
    pub least: Vec<(String, String)>,
}

impl Scan {
    /// The version that a library of one of these names has to have.
    pub fn least_of(&self, names: &[String]) -> Option<&str> {
        use crate::sources::norm;
        self.least.iter().filter(|(n, _)| names.iter().any(|m| norm(m) == norm(n))).map(|(_, v)| v.as_str()).max_by(|a, b| crate::conda::Version::parse(a).cmp(&crate::conda::Version::parse(b)))
    }
}

/// `foo >= 1.2`, `foo>=1.2` and Meson's `'foo', version: '>= 1.2'`.
fn least_versions(t: &str, out: &mut Vec<(String, String)>) {
    for (i, _) in t.match_indices(">=") {
        let line = t[..i].rfind('\n').map_or(0, |n| n + 1);
        let before = t[line..i].trim_end_matches([' ', '\t', '\'', '"', '[']);
        // `dependency('foo', required: false, version: '>= 1.2')`, on one line or several.
        let call = before.trim_end().strip_suffix("version:").and_then(|_| {
            let from = t[..line].rmatch_indices('\n').nth(5).map_or(0, |(n, _)| n);
            let call = &t[from..i];
            let args = &call[call.rfind("dependency(")? + "dependency(".len()..];
            args.trim_start().strip_prefix(['\'', '"'])?.split(['\'', '"']).next()
        });
        let before = call.unwrap_or(before);
        let name = before.rsplit(|c: char| !(c.is_ascii_alphanumeric() || "-_.+".contains(c))).next().unwrap_or("");
        let after = t[i + 2..].trim_start_matches([' ', '\t']);
        let version = &after[..after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.')).unwrap_or(after.len())];
        if name.starts_with(|c: char| c.is_ascii_alphabetic()) && version.starts_with(|c: char| c.is_ascii_digit()) {
            out.push((name.to_string(), version.to_string()));
        }
    }
}

/// `1.2` of `1.2`, `1.2...3` and `${oldest}`, which `set(oldest 1.2)` gave.
fn cmake_version(w: &str, set: &HashMap<String, Option<String>>) -> Option<String> {
    let w = w.split("...").next()?;
    let w = match w.strip_prefix("${").and_then(|v| v.strip_suffix('}')) {
        Some(v) => set.get(v)?.as_deref()?,
        None => w,
    };
    (w.starts_with(|c: char| c.is_ascii_digit()) && w.bytes().all(|c| c.is_ascii_digit() || c == b'.')).then(|| w.to_string())
}

// ------------------------------------------------------------ files

fn skip_dir(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with('.')
        || matches!(n.as_str(), "node_modules" | "subprojects" | "third_party" | "thirdparty" | "3rdparty" | "vendor" | "external" | "extern" | "deps")
        || n == "build"
        || n.starts_with("build-")
        || n.starts_with("build_")
        || n.starts_with("cmake-build")
        || n == "vcpkg_installed"
}

/// Build files under `root` (a few levels deep, vendored code and build
/// directories left out).
pub fn build_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                // (A copy of vcpkg has thousands of libraries' files.)
                if depth < 6 && !skip_dir(&name) && !path.join(".vcpkg-root").exists() {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            let l = name.to_ascii_lowercase();
            let wanted = matches!(l.as_str(), "cmakelists.txt" | "meson.build" | "configure.ac" | "configure.in" | "makefile" | "gnumakefile")
                || l.ends_with(".cmake")
                || l.ends_with(".mk")
                || (l == "configure" && depth == 0);
            if wanted {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

pub fn scan(root: &Path) -> Scan {
    let mut files = build_files(root);
    // A generated configure script repeats configure.ac.
    if files.iter().any(|f| f.parent() == Some(root) && matches!(f.file_name().and_then(|n| n.to_str()), Some("configure.ac" | "configure.in"))) {
        files.retain(|f| !(f.parent() == Some(root) && f.file_name().is_some_and(|n| n == "configure")));
    }
    // With CMake, Meson or configure at the top, makefiles are examples,
    // contrib code or generated: they don't say what the build needs.
    let primary = ["CMakeLists.txt", "meson.build", "configure.ac", "configure.in", "configure"].iter().any(|n| root.join(n).is_file());
    if primary {
        files.retain(|f| {
            let l = f.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            !(l == "makefile" || l == "gnumakefile" || l.ends_with(".mk"))
        });
    }
    let mut s = Scan { files: Vec::new(), wants: Vec::new(), tools: Vec::new(), declared: wraps(&root.join("subprojects")), least: Vec::new() };
    // CMake Find modules shipped with the project say which pkg-config
    // modules and libraries stand behind find_package(Name).
    let mut find_modules: HashMap<String, Vec<String>> = HashMap::new();
    // Those that look for a program, a feature of the compiler or a part of Windows.
    let mut not_libraries: HashSet<String> = HashSet::new();
    let mut cmake_options: HashSet<String> = HashSet::new();
    // Versions in variables; None for one that is set to several.
    let mut cmake_set: HashMap<String, Option<String>> = HashMap::new();
    let mut texts: Vec<(PathBuf, String)> = Vec::new();
    for f in &files {
        let Ok(b) = std::fs::read(f) else { continue };
        let t = String::from_utf8_lossy(&b).replace("\r\n", "\n");
        let l = f.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if l == "cmakelists.txt" || l.ends_with(".cmake") {
            for c in cmake_commands(&t) {
                if c.name == "option" || c.name == "cmake_dependent_option" {
                    if let Some(o) = c.args.first() {
                        cmake_options.insert(o.clone());
                    }
                }
                if let ("set", [name, value, ..]) = (c.name.as_str(), &c.args[..]) {
                    if let Some(v) = cmake_version(value, &HashMap::new()) {
                        cmake_set.entry(name.clone()).and_modify(|old| *old = old.take().filter(|o| *o == v)).or_insert(Some(v));
                    }
                }
            }
            if let Some(m) = l.strip_prefix("find").and_then(|m| m.strip_suffix(".cmake")) {
                let mut names = Vec::new();
                // Does it look for a library at all, and for one that isn't part of Windows?
                let (mut looks, mut ours) = (0, 0);
                let mut conds: Vec<Vec<String>> = Vec::new();
                for c in cmake_commands(&t) {
                    match c.name.as_str() {
                        "if" => conds.push(c.args.clone()),
                        "endif" => {
                            conds.pop();
                        }
                        _ => {}
                    }
                    if conds.iter().any(|cd| not_for_windows(cd)) {
                        continue;
                    }
                    match c.name.as_str() {
                        "pkg_check_modules" | "pkg_search_module" => {
                            looks += 1;
                            ours += 1;
                            names.extend(pkg_modules(&c.args));
                        }
                        "find_library" => {
                            looks += 1;
                            let any = find_library_names(&c.args);
                            // `NAMES pcsclite WinSCard`: on Windows it's the second.
                            if !any.iter().any(|n| windows_system_lib(n)) {
                                ours += 1;
                                names.extend(any);
                            }
                        }
                        "find_path" => {
                            looks += 1;
                            ours += !c.args.iter().skip(1).any(|a| system_header(a)) as usize;
                        }
                        "find_package" if c.args.first().is_some_and(|a| !a.eq_ignore_ascii_case("pkgconfig")) => {
                            looks += 1;
                            ours += 1;
                        }
                        _ => {}
                    }
                }
                if looks == 0 || ours == 0 {
                    not_libraries.insert(m.to_string());
                }
                find_modules.insert(m.to_string(), names);
                continue;
            }
        }
        texts.push((f.clone(), t));
    }
    let find_modules = FindModules { names: find_modules, not_libraries };
    for (f, t) in &texts {
        let rel = f.strip_prefix(root).unwrap_or(f).to_string_lossy().replace('\\', "/");
        let l = f.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        least_versions(t, &mut s.least);
        let before = s.wants.len() + s.tools.len();
        if l == "cmakelists.txt" || l.ends_with(".cmake") {
            scan_cmake(&rel, t, &find_modules, &cmake_options, &cmake_set, &mut s);
        } else if l == "meson.build" {
            scan_meson(&rel, t, &mut s);
        } else if l == "configure.ac" || l == "configure.in" {
            scan_autoconf(&rel, t, &mut s);
        } else if l == "configure" {
            scan_configure(&rel, t, &mut s);
        } else {
            scan_makefile(&rel, t, &mut s);
        }
        if s.wants.len() + s.tools.len() > before {
            s.files.push(f.clone());
        }
    }
    if let Ok(t) = std::fs::read_to_string(root.join("vcpkg.json")) {
        let names = vcpkg_manifest(&t);
        if !names.is_empty() {
            s.files.push(root.join("vcpkg.json"));
        }
        s.wants.extend(names.into_iter().map(|n| want(Kind::Pkg, vec![n], Some(true), None, "vcpkg.json".into(), "vcpkg.json", 1)));
    }
    s.tools.sort();
    s.tools.dedup();
    s.declared.sort();
    s.declared.dedup_by(|a, b| a.0 == b.0);
    s
}

/// What a project's vcpkg.json asks for on Windows.
pub fn vcpkg_manifest(t: &str) -> Vec<String> {
    let Ok(j) = crate::value::parse_json(t) else { return Vec::new() };
    let here = |platform: &str| {
        // `!windows`, `linux | osx`, `windows & !arm`...
        platform.split('|').any(|any| {
            any.split(['&', ',']).all(|p| {
                let p = p.trim().trim_matches(['(', ')', ' ']);
                match p.strip_prefix('!') {
                    Some(p) => !matches!(p.trim(), "windows" | "x64" | "native"),
                    None => matches!(p, "" | "windows" | "x64" | "native" | "mingw" | "static" | "staticcrt"),
                }
            })
        })
    };
    let deps = j.get("dependencies").map(|d| d.arr()).unwrap_or_default();
    deps.iter()
        .filter(|d| here(d.s("platform")))
        .filter_map(|d| d.str().map(|s| s.to_string()).or_else(|| Some(d.s("name").to_string())))
        // (Helpers for vcpkg's own builds.)
        .filter(|n| !n.is_empty() && !n.starts_with("vcpkg-"))
        .collect()
}

fn want(kind: Kind, names: Vec<String>, required: Option<bool>, option: Option<String>, asked: String, file: &str, line: usize) -> Want {
    Want { kind, names, required, option, asked, file: file.to_string(), line }
}

/// A module name from a pkg-config requirement (`aom >= 2.0.0`).
fn module_of(spec: &str) -> Option<String> {
    let m = spec.split(|c: char| c.is_whitespace() || c == '<' || c == '>' || c == '=' || c == '!').next()?.trim();
    let ok = !m.is_empty() && !m.contains('$') && !m.contains('@') && m.chars().all(|c| c.is_ascii_alphanumeric() || "-_.+".contains(c));
    ok.then(|| m.to_string())
}

/// pkg-config modules in a list of words (`foo >= 1.0 bar`).
fn modules_in(words: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut skip_next = false;
    for w in words {
        if skip_next {
            skip_next = false;
            continue;
        }
        if matches!(w.as_str(), ">=" | "<=" | "=" | ">" | "<" | "!=") {
            skip_next = true;
            continue;
        }
        if w.starts_with('-') || w.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }
        if let Some(m) = module_of(w) {
            out.push(m);
        }
    }
    out
}

// ------------------------------------------------------------ CMake

struct Cmd {
    name: String,
    args: Vec<String>,
    line: usize,
}

/// CMake commands: `name(args)` with comments, quotes and nested parens.
fn cmake_commands(t: &str) -> Vec<Cmd> {
    let b = t.as_bytes();
    let mut out = Vec::new();
    let (mut i, mut line) = (0usize, 1usize);
    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if c == b'#' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'"' {
            i += 1;
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' {
                    i += 1;
                }
                if i < b.len() && b[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            i += 1;
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let name = t[st..i].to_ascii_lowercase();
            let mut j = i;
            while j < b.len() && (b[j] == b' ' || b[j] == b'\t') {
                j += 1;
            }
            if j < b.len() && b[j] == b'(' && (st == 0 || !(b[st - 1].is_ascii_alphanumeric() || b[st - 1] == b'_' || b[st - 1] == b'$' || b[st - 1] == b'{')) {
                let start_line = line;
                let mut args = Vec::new();
                let mut cur = String::new();
                let mut depth = 0;
                j += 1;
                while j < b.len() {
                    let d = b[j];
                    match d {
                        b'\n' => {
                            line += 1;
                            if !cur.is_empty() {
                                args.push(std::mem::take(&mut cur));
                            }
                        }
                        b'#' => {
                            while j < b.len() && b[j] != b'\n' {
                                j += 1;
                            }
                            continue;
                        }
                        b'"' => {
                            j += 1;
                            let s0 = j;
                            while j < b.len() && b[j] != b'"' {
                                if b[j] == b'\\' {
                                    j += 1;
                                }
                                if j < b.len() && b[j] == b'\n' {
                                    line += 1;
                                }
                                j += 1;
                            }
                            cur.push_str(&t[s0..j.min(b.len())]);
                        }
                        b'(' => {
                            depth += 1;
                            cur.push('(');
                        }
                        b')' => {
                            if depth == 0 {
                                break;
                            }
                            depth -= 1;
                            cur.push(')');
                        }
                        b' ' | b'\t' | b'\r' => {
                            if !cur.is_empty() {
                                args.push(std::mem::take(&mut cur));
                            }
                        }
                        _ => {
                            let ch = t[j..].chars().next().unwrap_or(' ');
                            cur.push(ch);
                            j += ch.len_utf8();
                            continue;
                        }
                    }
                    j += 1;
                }
                if !cur.is_empty() {
                    args.push(cur);
                }
                out.push(Cmd { name, args, line: start_line });
                i = j + 1;
            }
            continue;
        }
        i += t[i..].chars().next().map_or(1, |c| c.len_utf8());
    }
    out
}

const CMAKE_KW: &[&str] = &["REQUIRED", "QUIET", "IMPORTED_TARGET", "GLOBAL", "NO_CMAKE_PATH", "NO_CMAKE_ENVIRONMENT_PATH", "STATIC"];

fn pkg_modules(args: &[String]) -> Vec<String> {
    let rest: Vec<String> = args.iter().skip(1).filter(|a| !CMAKE_KW.contains(&a.as_str())).cloned().collect();
    modules_in(&rest)
}

/// Apple's frameworks (find_library(... "CoreFoundation")): not on Windows.
fn apple_framework(n: &str) -> bool {
    n.ends_with(".framework")
        || matches!(
            n,
            "CoreFoundation" | "CoreServices" | "Security" | "SystemConfiguration" | "Foundation" | "Cocoa" | "AppKit" | "IOKit" | "CFNetwork" | "CoreGraphics" | "CoreText" | "CoreVideo" | "CoreMedia" | "AudioToolbox" | "AudioUnit" | "CoreAudio" | "AVFoundation" | "Metal" | "MetalKit" | "QuartzCore" | "VideoToolbox" | "Carbon" | "ApplicationServices" | "Kerberos" | "GSS" | "UIKit" | "CoreMIDI" | "OpenAL.framework" | "ImageIO" | "Accelerate" | "LDAP" | "WebKit" | "CoreBluetooth" | "CoreLocation" | "ForceFeedback" | "GameController" | "CoreHaptics"
        )
}

fn find_library_names(args: &[String]) -> Vec<String> {
    const STOP: &[&str] = &["HINTS", "PATHS", "PATH_SUFFIXES", "DOC", "NO_DEFAULT_PATH", "NAMES_PER_DIR", "REQUIRED", "NO_CACHE", "ENV", "NO_SYSTEM_ENVIRONMENT_PATH", "NO_CMAKE_SYSTEM_PATH", "VALIDATOR", "REGISTRY_VIEW"];
    let mut names = Vec::new();
    if args.get(1).is_some_and(|a| a == "NAMES") {
        for a in &args[2..] {
            if STOP.contains(&a.as_str()) {
                break;
            }
            names.push(a.clone());
        }
    } else if let Some(n) = args.get(1) {
        names.push(n.clone());
    }
    names.into_iter().filter(|n| !n.contains('$') && !n.is_empty() && !apple_framework(n)).collect()
}

/// CMake packages that are programs or part of the system and compiler.
fn cmake_tool(name: &str) -> Option<bool> {
    let l = name.to_ascii_lowercase();
    let tool = matches!(
        l.as_str(),
        "perl" | "python" | "python2" | "python3" | "pythoninterp" | "pythonlibs" | "git" | "doxygen" | "sphinx" | "bison" | "flex" | "gettext" | "java" | "ruby" | "unixcommands" | "subversion" | "hg" | "patch" | "wget" | "latex" | "ninja" | "nasm" | "yasm" | "groff" | "asciidoc" | "pandoc" | "cygwin" | "msys" | "rst2man" | "help2man" | "valgrind" | "clangformat" | "clang-format" | "cppcheck"
    );
    let system = matches!(l.as_str(), "threads" | "openmp" | "opengl" | "pkgconfig" | "cuda" | "cudatoolkit" | "mpi" | "x11" | "wayland" | "jni" | "cups" | "backtrace" | "atomic" | "dl" | "m" | "rt" | "packagehandlestandardargs" | "selectlibraryconfigurations" | "checkfunctionexists" | "cmakepackageconfighelpers");
    if tool {
        Some(true)
    } else if system {
        Some(false)
    } else {
        None
    }
}

/// Conditions that exclude Windows (Apple-only, Unix-only code).
fn not_for_windows(cond: &[String]) -> bool {
    let c = cond.join(" ");
    let neg_win = c.contains("NOT WIN32") || c.contains("NOT MSVC") || c.contains("NOT WINDOWS");
    let unix_only = cond.iter().any(|w| matches!(w.as_str(), "APPLE" | "IOS" | "ANDROID" | "CYGWIN" | "MSYS" | "HAIKU" | "AMIGA" | "LINUX" | "BSD")) && !c.contains("NOT APPLE") && !c.contains("WIN32");
    let unix = cond.first().is_some_and(|w| w == "UNIX") && !c.contains("WIN32");
    neg_win || unix_only || unix || c.contains("Darwin") || c.contains("\"Linux\"") || c.contains(" Linux")
}

/// The CMake Find modules that a project has itself, by their names in lower case.
#[derive(Default)]
struct FindModules {
    /// What stands behind them: pkg-config modules and libraries.
    names: HashMap<String, Vec<String>>,
    not_libraries: HashSet<String>,
}

fn scan_cmake(file: &str, t: &str, find_modules: &FindModules, options: &HashSet<String>, set: &HashMap<String, Option<String>>, s: &mut Scan) {
    // The stack of enclosing if() conditions.
    let mut conds: Vec<Vec<String>> = Vec::new();
    let mut functions = 0usize;
    for c in cmake_commands(t) {
        match c.name.as_str() {
            "if" => conds.push(c.args.clone()),
            "elseif" => {
                if let Some(top) = conds.last_mut() {
                    *top = c.args.clone();
                }
            }
            "else" => {
                if let Some(top) = conds.last_mut() {
                    let mut neg = vec!["NOT".to_string()];
                    neg.extend(top.iter().cloned());
                    *top = neg;
                }
            }
            "endif" => {
                conds.pop();
            }
            "function" | "macro" => functions += 1,
            "endfunction" | "endmacro" => functions = functions.saturating_sub(1),
            _ => {}
        }
        if conds.iter().any(|cd| not_for_windows(cd)) {
            continue;
        }
        // The option behind the innermost condition that names one.
        let option = conds.iter().rev().find_map(|cd| {
            cd.iter().enumerate().find(|(i, w)| (options.contains(*w) || looks_like_option(w)) && !(*i > 0 && cd[i - 1] == "NOT")).map(|(_, w)| w.clone())
        });
        let conditional = !conds.is_empty() || functions > 0;
        s.declared.extend(declared(&c));
        match c.name.as_str() {
            "find_package" => {
                let Some(name) = c.args.first().cloned() else { continue };
                if name.contains('$') || name.is_empty() {
                    continue;
                }
                match cmake_tool(&name) {
                    Some(true) => {
                        s.tools.push(name);
                        continue;
                    }
                    Some(false) => continue,
                    None => {}
                }
                if let Some(v) = c.args.get(1).and_then(|a| cmake_version(a, set)) {
                    s.least.push((name.clone(), v));
                }
                let req = c.args.iter().any(|a| a == "REQUIRED");
                let required = Some(req && !conditional);
                let mut names = vec![name.clone()];
                if find_modules.not_libraries.contains(&name.to_ascii_lowercase()) {
                    continue;
                }
                if let Some(extra) = find_modules.names.get(&name.to_ascii_lowercase()) {
                    names.extend(extra.iter().cloned());
                }
                s.wants.push(want(Kind::Cmake, names, required, option, format!("find_package({name})"), file, c.line));
            }
            "pkg_check_modules" | "pkg_search_module" => {
                let mods = pkg_modules(&c.args);
                let req = c.args.iter().any(|a| a == "REQUIRED");
                if c.name == "pkg_search_module" {
                    if !mods.is_empty() {
                        s.wants.push(want(Kind::Pkg, mods.clone(), Some(req && !conditional), option, format!("pkg_search_module({})", mods.join(" ")), file, c.line));
                    }
                } else {
                    for m in mods {
                        s.wants.push(want(Kind::Pkg, vec![m.clone()], Some(req && !conditional), option.clone(), format!("pkg_check_modules({m})"), file, c.line));
                    }
                }
            }
            "find_library" => {
                let names = find_library_names(&c.args);
                if names.is_empty() || names.iter().any(|n| windows_system_lib(n)) {
                    continue;
                }
                let req = c.args.iter().any(|a| a == "REQUIRED");
                s.wants.push(want(Kind::Lib, names.clone(), Some(req && !conditional), option, format!("find_library({})", names[0]), file, c.line));
            }
            "check_library_exists" => {
                if let Some(l) = c.args.first().filter(|l| !l.contains('$') && !system_lib(l)) {
                    s.wants.push(want(Kind::Lib, vec![l.clone()], Some(false), option, format!("check_library_exists({l})"), file, c.line));
                }
            }
            _ => {}
        }
    }
}

/// The options a CMakeLists.txt has (`option`, `cmake_dependent_option`).
pub fn cmake_options(t: &str) -> Vec<String> {
    let mut v: Vec<String> = cmake_commands(t).into_iter().filter(|c| c.name == "option" || c.name == "cmake_dependent_option").filter_map(|c| c.args.into_iter().next()).filter(|o| !o.contains('$')).collect();
    v.sort();
    v.dedup();
    v
}

/// The options in a meson.options file, with their types.
pub fn meson_options(t: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (i, _) in t.match_indices("option(") {
        let Some((args, _)) = balanced(t, i + 6, b"'") else { continue };
        let Some(name) = args.split('\'').nth(1) else { continue };
        let kind = args.split("type").nth(1).and_then(|k| k.split('\'').nth(1)).unwrap_or("");
        out.push((name.to_string(), kind.to_string()));
    }
    out
}

/// Where a CMake command that gets a library's source has it from, as a
/// `[source]` spec: FetchContent_Declare, ExternalProject_Add, CPM.
fn declared(c: &Cmd) -> Option<(String, String)> {
    let mut a: Vec<&str> = c.args.iter().map(|s| s.as_str()).collect();
    let short = c.name == "cpmaddpackage" && a.len() == 1;
    // CPMAddPackage("gh:fmtlib/fmt#10.2.1"), ("gh:nlohmann/json@3.11.3")
    if short || c.name == "cpmaddpackage" && a.first() == Some(&"URI") {
        let uri = if short { a[0] } else { a.get(1)? };
        let (host, rest) = uri.split_once(':')?;
        let host = match host {
            "gh" => "github.com",
            "gl" => "gitlab.com",
            "bb" => "bitbucket.org",
            _ => return None,
        };
        let (repo, tag) = match (rest.split_once('#'), rest.split_once('@')) {
            (Some((r, t)), _) => (r.split('@').next()?, t.to_string()),
            (None, Some((r, v))) => (r, format!("v{v}")),
            _ => return None,
        };
        return spec_of(repo.rsplit('/').next()?, &format!("https://{host}/{repo}.git"), &tag, "");
    }
    if !matches!(c.name.as_str(), "cpmaddpackage" | "fetchcontent_declare" | "externalproject_add") {
        return None;
    }
    let name = if c.name == "cpmaddpackage" { a.iter().position(|w| *w == "NAME").and_then(|i| a.get(i + 1).copied())? } else { a.remove(0) };
    let get = |k: &str| a.iter().position(|w| *w == k).and_then(|i| a.get(i + 1)).map(|v| v.to_string());
    let hash = get("URL_HASH").and_then(|h| h.strip_prefix("SHA256=").map(|h| h.to_string())).unwrap_or_default();
    let tag = get("GIT_TAG").or_else(|| get("VERSION").map(|v| format!("v{v}"))).unwrap_or_default();
    if let Some(url) = get("URL") {
        return spec_of(name, &url, "", &hash);
    }
    let repo = get("GIT_REPOSITORY").or_else(|| Some(format!("https://github.com/{}.git", get("GITHUB_REPOSITORY")?))).or_else(|| Some(format!("https://gitlab.com/{}.git", get("GITLAB_REPOSITORY")?)))?;
    spec_of(name, &repo, &tag, "")
}

fn spec_of(name: &str, url: &str, tag: &str, sha256: &str) -> Option<(String, String)> {
    use crate::source::Spec;
    if [name, url, tag].iter().any(|s| s.contains('$')) || name.is_empty() {
        return None;
    }
    let is_commit = tag.len() == 40 && tag.bytes().all(|c| c.is_ascii_hexdigit());
    let text = match (tag, sha256) {
        ("", "") => url.to_string(),
        ("", h) => format!("{url}#sha256={h}"),
        (t, _) if is_commit => format!("{url}{}#commit={t}", if url.ends_with(".git") { "" } else { ".git" }),
        (t, _) => format!("{}@{t}", url.trim_end_matches('/')),
    };
    Some((name.to_ascii_lowercase(), Spec::parse(&text).ok()?.text()))
}

/// Meson's subprojects/*.wrap files.
fn wraps(dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let file = e.file_name().to_string_lossy().into_owned();
        let Some(name) = file.strip_suffix(".wrap") else { continue };
        let t = std::fs::read_to_string(e.path()).unwrap_or_default();
        out.extend(wrap(name, &t));
    }
    out
}

fn wrap(name: &str, t: &str) -> Option<(String, String)> {
    let get = |k: &str| t.lines().filter_map(|l| l.split_once('=')).find(|(n, _)| n.trim() == k).map(|(_, v)| v.trim().to_string()).unwrap_or_default();
    if !get("source_url").is_empty() {
        return spec_of(name, &get("source_url"), "", &get("source_hash"));
    }
    let revision = get("revision");
    spec_of(name, &get("url"), if revision.eq_ignore_ascii_case("head") { "" } else { &revision }, "")
}

fn looks_like_option(w: &str) -> bool {
    let prefixes = ["ENABLE_", "USE_", "WITH_", "BUILD_WITH_", "HAVE_OPT_"];
    w.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') && (prefixes.iter().any(|p| w.starts_with(p)) || w.contains("_USE_") || w.contains("_ENABLE_") || w.contains("_WITH_"))
}

// ------------------------------------------------------------ Meson

/// The text inside the parentheses that start at `open` (balanced, with
/// quotes), and the index after the closing parenthesis.
fn balanced(t: &str, open: usize, quotes: &[u8]) -> Option<(String, usize)> {
    let b = t.as_bytes();
    let mut depth = 0i32;
    let mut i = open;
    let mut q: Option<u8> = None;
    while i < b.len() {
        let c = b[i];
        if let Some(qc) = q {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == qc {
                q = None;
            }
        } else if quotes.contains(&c) {
            q = Some(c);
        } else if c == b'(' || c == b'[' {
            depth += 1;
        } else if c == b')' || c == b']' {
            depth -= 1;
            if depth == 0 {
                return Some((t[open + 1..i].to_string(), i + 1));
            }
        } else if c == b'#' && quotes.contains(&b'\'') {
            // Meson comment.
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    None
}

/// Split at top-level commas.
fn split_args(s: &str, quotes: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0;
    let mut q: Option<char> = None;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(qc) = q {
            cur.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            } else if c == qc {
                q = None;
            }
            continue;
        }
        match c {
            c if c.is_ascii() && quotes.contains(&(c as u8)) => {
                q = Some(c);
                cur.push(c);
            }
            '(' | '[' => {
                depth += 1;
                cur.push(c);
            }
            ')' | ']' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => out.push(std::mem::take(&mut cur).trim().to_string()),
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

fn meson_str(a: &str) -> Option<String> {
    let a = a.trim();
    (a.len() >= 2 && a.starts_with('\'') && a.ends_with('\'')).then(|| a[1..a.len() - 1].to_string())
}

fn scan_meson(file: &str, t: &str, s: &mut Scan) {
    // name = get_option('x'): options behind variables.
    let mut opt_vars: HashMap<String, String> = HashMap::new();
    for l in t.lines() {
        if let Some((k, v)) = l.split_once('=') {
            let k = k.trim();
            if k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                if let Some(o) = v.trim().strip_prefix("get_option(").and_then(|r| r.split(')').next()).and_then(meson_str) {
                    opt_vars.insert(k.to_string(), o);
                }
            }
        }
    }
    let line_of = |i: usize| t[..i].bytes().filter(|&b| b == b'\n').count() + 1;
    // Lines inside if blocks.
    let mut depth_at: Vec<usize> = Vec::new();
    let mut d = 0usize;
    for l in t.lines() {
        let w = l.trim_start();
        let first = w.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').next().unwrap_or("");
        if first == "endif" {
            d = d.saturating_sub(1);
        }
        depth_at.push(d);
        if first == "if" {
            d += 1;
        }
    }
    for (pat, lib) in [("dependency(", false), (".find_library(", true)] {
        let mut from = 0;
        while let Some(k) = t[from..].find(pat) {
            let at = from + k;
            from = at + pat.len();
            if !lib && at > 0 && t.as_bytes()[at - 1].is_ascii_alphanumeric() || !lib && at > 0 && t.as_bytes()[at - 1] == b'_' {
                continue;
            }
            // Skip comments.
            let ls = t[..at].rfind('\n').map_or(0, |p| p + 1);
            if t[ls..at].contains('#') {
                continue;
            }
            let open = at + pat.len() - 1;
            let Some((inner, _)) = balanced(t, open, b"'") else { continue };
            let args = split_args(&inner, b"'");
            let mut names = Vec::new();
            let mut required: Option<bool> = Some(true);
            let mut option = None;
            for a in &args {
                if let Some(n) = meson_str(a) {
                    names.push(n);
                    continue;
                }
                if let Some((k, v)) = a.split_once(':') {
                    if k.trim() == "required" {
                        let v = v.trim();
                        if v == "true" {
                            required = Some(true);
                        } else if v == "false" {
                            required = Some(false);
                        } else if let Some(o) = v.strip_prefix("get_option(").and_then(|r| r.strip_suffix(')')).and_then(meson_str) {
                            required = Some(false);
                            option = Some(format!("-D{o}=enabled"));
                        } else if let Some(o) = opt_vars.get(v) {
                            required = Some(false);
                            option = Some(format!("-D{o}=enabled"));
                        } else {
                            required = Some(false);
                        }
                    }
                }
            }
            let line = line_of(at);
            if depth_at.get(line - 1).copied().unwrap_or(0) > 0 && required == Some(true) {
                required = Some(false);
            }
            names.retain(|n| !n.is_empty() && !matches!(n.as_str(), "threads" | "dl" | "m" | "openmp" | "appleframeworks" | "gl" | "libdl" | "rt" | "intl-or-not") && !n.contains('@'));
            if names.is_empty() {
                continue;
            }
            if lib {
                if names.iter().any(|n| system_lib(n) || windows_system_lib(n)) {
                    continue;
                }
                s.wants.push(want(Kind::Lib, names.clone(), required, option, format!("find_library('{}')", names[0]), file, line));
            } else {
                s.wants.push(want(Kind::Pkg, names.clone(), required, option, format!("dependency('{}')", names[0]), file, line));
            }
        }
    }
}

// ------------------------------------------------------------ autoconf

/// m4 macro calls `NAME(args)`: arguments split at top-level commas, outer
/// [quotes] removed.
fn m4_calls<'a>(t: &'a str, names: &'a [&'a str]) -> Vec<(&'a str, Vec<String>, usize, usize)> {
    let mut out = Vec::new();
    for name in names {
        let pat = format!("{name}(");
        let mut from = 0;
        while let Some(k) = t[from..].find(&pat) {
            let at = from + k;
            from = at + pat.len();
            if at > 0 && (t.as_bytes()[at - 1].is_ascii_alphanumeric() || t.as_bytes()[at - 1] == b'_') {
                continue;
            }
            let ls = t[..at].rfind('\n').map_or(0, |p| p + 1);
            let prefix = &t[ls..at];
            if prefix.trim_start().starts_with("dnl") || prefix.contains('#') {
                continue;
            }
            let Some((inner, _)) = balanced_m4(t, at + pat.len() - 1) else { continue };
            let args = split_m4(&inner);
            let line = t[..at].bytes().filter(|&b| b == b'\n').count() + 1;
            let indent = prefix.len() - prefix.trim_start().len();
            out.push((*name, args, line, indent));
        }
    }
    out
}

fn balanced_m4(t: &str, open: usize) -> Option<(String, usize)> {
    let b = t.as_bytes();
    let (mut depth, mut quote) = (0i32, 0i32);
    let mut i = open;
    while i < b.len() {
        match b[i] {
            b'[' => quote += 1,
            b']' => quote -= 1,
            b'(' if quote == 0 => depth += 1,
            b')' if quote == 0 => {
                depth -= 1;
                if depth == 0 {
                    return Some((t[open + 1..i].to_string(), i + 1));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_m4(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut cur, mut depth, mut quote) = (String::new(), 0i32, 0i32);
    for c in s.chars() {
        match c {
            '[' => {
                quote += 1;
                if quote > 1 {
                    cur.push(c);
                }
                continue;
            }
            ']' => {
                quote -= 1;
                if quote > 0 {
                    cur.push(c);
                }
                continue;
            }
            '(' if quote == 0 => depth += 1,
            ')' if quote == 0 => depth -= 1,
            ',' if quote == 0 && depth == 0 => {
                out.push(std::mem::take(&mut cur).trim().to_string());
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    out.push(cur.trim().to_string());
    out
}

fn scan_autoconf(file: &str, t: &str, s: &mut Scan) {
    let names = ["PKG_CHECK_MODULES", "PKG_CHECK_MODULES_STATIC", "PKG_CHECK_EXISTS", "AC_CHECK_LIB", "AC_SEARCH_LIBS", "AC_CHECK_HEADER", "AC_CHECK_HEADERS"];
    for (name, args, line, indent) in m4_calls(t, &names) {
        let words = |a: &str| a.split_whitespace().map(|w| w.to_string()).collect::<Vec<_>>();
        match name {
            "PKG_CHECK_MODULES" | "PKG_CHECK_MODULES_STATIC" | "PKG_CHECK_EXISTS" => {
                let list = if name == "PKG_CHECK_EXISTS" { args.first() } else { args.get(1) };
                let Some(list) = list else { continue };
                // No action-if-not-found: configure stops without it.
                let not_found = if name == "PKG_CHECK_EXISTS" { args.get(2) } else { args.get(3) };
                let required = name != "PKG_CHECK_EXISTS" && not_found.is_none_or(|a| a.trim().is_empty()) && indent == 0;
                for m in modules_in(&words(list)) {
                    s.wants.push(want(Kind::Pkg, vec![m.clone()], Some(required), None, format!("PKG_CHECK_MODULES({m})"), file, line));
                }
            }
            "AC_CHECK_LIB" => {
                if let Some(l) = args.first().map(|a| a.trim().to_string()).filter(|l| module_of(l).is_some() && !system_lib(l)) {
                    s.wants.push(want(Kind::Lib, vec![l.clone()], Some(false), None, format!("AC_CHECK_LIB({l})"), file, line));
                }
            }
            "AC_SEARCH_LIBS" => {
                if let Some(ls) = args.get(1) {
                    let libs: Vec<String> = words(ls).into_iter().filter(|l| module_of(l).is_some() && !system_lib(l)).collect();
                    if !libs.is_empty() {
                        s.wants.push(want(Kind::Lib, libs.clone(), Some(false), None, format!("AC_SEARCH_LIBS({})", libs.join(" ")), file, line));
                    }
                }
            }
            _ => {
                if let Some(hs) = args.first() {
                    for h in words(hs) {
                        if !system_header(&h) && !h.contains('$') {
                            s.wants.push(want(Kind::Header, vec![h.clone()], Some(false), None, format!("AC_CHECK_HEADER({h})"), file, line));
                        }
                    }
                }
            }
        }
    }
}

// ------------------------------------------------------------ configure scripts

/// Shell words of a line (quotes removed; stops at a comment).
fn shell_words(l: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut q: Option<char> = None;
    let mut started = false;
    for c in l.chars() {
        if let Some(qc) = q {
            if c == qc {
                q = None;
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                q = Some(c);
                started = true;
            }
            '#' if !started && cur.is_empty() => break,
            c if c.is_whitespace() || c == ';' => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            _ => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

/// `pkg-config`, `$PKG_CONFIG`, `${PKGCONFIG}`, `$(PKG_CONFIG)`, also
/// inside `(...)` or backquotes.
fn is_pkgconfig_cmd(w: &str) -> bool {
    let w = w.trim_start_matches(['`', '(']).trim_end_matches(['`', ')']);
    let w = w.strip_prefix("$(").or_else(|| w.strip_prefix("${")).or_else(|| w.strip_prefix('$')).unwrap_or(w);
    let w = w.trim_end_matches(['}', ')']);
    matches!(w, "pkg-config" | "pkgconf" | "PKG_CONFIG" | "PKGCONFIG") || w.ends_with("/pkg-config") || w.ends_with("-pkg-config")
}

/// pkg-config modules named on a line that runs pkg-config (perhaps
/// several times).
fn pkgconfig_modules(words: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = words[from..].iter().position(|w| is_pkgconfig_cmd(w)).map(|i| from + i) {
        let end = words[i + 1..].iter().position(|w| is_pkgconfig_cmd(w)).map_or(words.len(), |e| i + 1 + e);
        out.extend(pkgconfig_call(&words[i + 1..end]));
        from = end;
    }
    out
}

/// The modules of one pkg-config call (the words after the command).
fn pkgconfig_call(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut saw_query = false;
    for w in args {
        let w = w.trim_end_matches(['`', ')']);
        if w.starts_with("--") {
            saw_query |= matches!(w.split('=').next(), Some("--exists" | "--libs" | "--cflags" | "--modversion" | "--atleast-version" | "--print-errors" | "--static" | "--libs-only-l" | "--libs-only-L" | "--cflags-only-I" | "--variable"));
            continue;
        }
        if w.is_empty() || w.starts_with('-') || w.contains('$') || matches!(w, "||" | "&&" | ">" | "<" | ">=" | "<=" | "=" | "2>&1" | "|") || w.starts_with('>') || w.starts_with('2') {
            if w.contains('$') || w.starts_with('|') || w.starts_with('&') {
                break;
            }
            continue;
        }
        if w.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }
        if let Some(m) = module_of(w) {
            out.push(m);
        }
    }
    if saw_query { out } else { Vec::new() }
}

fn scan_configure(file: &str, t: &str, s: &mut Scan) {
    let lines: Vec<&str> = t.lines().collect();
    // Shell functions that wrap `pkg-config --exists $1` (x264's pkg_check).
    let mut wrappers: HashSet<String> = HashSet::new();
    let mut cur_fn: Option<String> = None;
    for l in &lines {
        let tl = l.trim();
        if let Some(name) = tl.strip_suffix("() {").or_else(|| tl.strip_suffix("(){")) {
            if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                cur_fn = Some(name.to_string());
            }
        } else if *l == "}" {
            cur_fn = None;
        } else if let Some(f) = &cur_fn {
            if (tl.contains("--exists $1") || tl.contains("--exists \"$1\"")) && !f.contains("pkg_config") {
                wrappers.insert(f.clone());
            }
        }
    }
    let ffmpeg_style = t.contains("require_pkg_config()") || t.contains("check_pkg_config()");
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let tl = line.trim_start();
        // FFmpeg: `enabled libx264 && require_pkg_config libx264 x264 ...`,
        // possibly continued over several lines.
        if ffmpeg_style && tl.starts_with("enabled ") && tl.contains("&&") {
            let opt = tl.split_whitespace().nth(1).unwrap_or("").to_string();
            let mut stmt = tl.to_string();
            let mut j = i;
            while j + 1 < lines.len() && j < i + 6 {
                let e = lines[j].trim_end();
                if e.ends_with("||") || e.ends_with("&&") || e.ends_with('{') || e.ends_with('\\') {
                    j += 1;
                    stmt.push(' ');
                    stmt.push_str(lines[j].trim());
                } else {
                    break;
                }
            }
            if !opt.is_empty() && opt.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                let option = Some(format!("--enable-{}", opt.replace('_', "-")));
                let w = shell_words(&stmt);
                let mut k = 0;
                let mut found = false;
                while k < w.len() {
                    match w[k].as_str() {
                        "require_pkg_config" | "check_pkg_config" | "require_pkg_config_cpp" | "check_pkg_config_cpp" | "check_pkg_config_header_only" => {
                            if let Some(m) = w.get(k + 2).and_then(|spec| module_of(spec)) {
                                s.wants.push(want(Kind::Pkg, vec![m.clone()], Some(false), option.clone(), format!("pkg-config {m}"), file, i + 1));
                                found = true;
                            }
                            k += 3;
                        }
                        "require" | "check_lib" | "require_cpp" | "check_lib_cpp" if !found => {
                            let libs: Vec<String> = w[k + 1..]
                                .iter()
                                .take_while(|x| !matches!(x.as_str(), "&&" | "||" | "}" | "{"))
                                .flat_map(|x| x.split_whitespace().map(|y| y.to_string()).collect::<Vec<_>>())
                                .filter_map(|x| x.strip_prefix("-l").and_then(module_of))
                                .filter(|l| !system_lib(l))
                                .collect();
                            if !libs.is_empty() {
                                s.wants.push(want(Kind::Lib, libs.clone(), Some(false), option.clone(), format!("-l{}", libs.join(" -l")), file, i + 1));
                                found = true;
                            }
                            k += 1;
                        }
                        "require_headers" | "check_headers" if !found => {
                            if let Some(hs) = w.get(k + 1) {
                                for h in hs.split_whitespace().filter(|h| !system_header(h)) {
                                    s.wants.push(want(Kind::Header, vec![h.to_string()], Some(false), option.clone(), format!("#include <{h}>"), file, i + 1));
                                    found = true;
                                }
                            }
                            k += 2;
                        }
                        _ => k += 1,
                    }
                }
            }
            i = j + 1;
            continue;
        }
        let w = shell_words(tl);
        if let Some(f) = w.iter().position(|x| wrappers.contains(x)) {
            if let Some(list) = w.get(f + 1) {
                let mods = modules_in(&list.split_whitespace().map(|x| x.to_string()).collect::<Vec<_>>());
                for m in mods {
                    s.wants.push(want(Kind::Pkg, vec![m.clone()], Some(false), None, format!("pkg-config {m}"), file, i + 1));
                }
            }
        } else if !ffmpeg_style {
            for m in pkgconfig_modules(&w) {
                s.wants.push(want(Kind::Pkg, vec![m.clone()], Some(false), None, format!("pkg-config {m}"), file, i + 1));
            }
            // Generated configure: AC_CHECK_LIB tries LIBS="-lfoo $LIBS".
            if let Some(rest) = tl.strip_prefix("LIBS=\"-l") {
                let l: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || "-_.+".contains(*c)).collect();
                if !l.is_empty() && !system_lib(&l) {
                    s.wants.push(want(Kind::Lib, vec![l.clone()], Some(false), None, format!("-l{l}"), file, i + 1));
                }
            }
        }
        i += 1;
    }
}

// ------------------------------------------------------------ makefiles

fn scan_makefile(file: &str, t: &str, s: &mut Scan) {
    let mut cond = 0usize;
    let mut joined = String::new();
    for (n, raw) in t.lines().enumerate() {
        let l = raw.split(" #").next().unwrap_or(raw);
        if let Some(c) = l.strip_suffix('\\') {
            joined.push_str(c);
            joined.push(' ');
            continue;
        }
        joined.push_str(l);
        let line = std::mem::take(&mut joined);
        let tl = line.trim_start();
        if tl.starts_with('#') {
            continue;
        }
        let first = tl.split_whitespace().next().unwrap_or("");
        match first {
            "ifeq" | "ifneq" | "ifdef" | "ifndef" => {
                cond += 1;
                continue;
            }
            "endif" => {
                cond = cond.saturating_sub(1);
                continue;
            }
            _ => {}
        }
        let required = Some(cond == 0);
        let words = shell_words(&tl.replace("$(shell", " ").replace('(', " ( ").replace(')', " ) "));
        for m in pkgconfig_modules(&words) {
            s.wants.push(want(Kind::Pkg, vec![m.clone()], required, None, format!("pkg-config {m}"), file, n + 1));
        }
        // -lfoo in link flags.
        let var = tl.split(['=', ':', '+', '?']).next().unwrap_or("").trim().to_ascii_uppercase();
        let linky = raw.starts_with('\t') || var.contains("LIB") || var.contains("LDFLAGS") || var.contains("LDADD");
        if linky {
            for w in &words {
                if let Some(l) = w.strip_prefix("-l").and_then(module_of) {
                    if !system_lib(&l) && !windows_system_lib(&l) {
                        s.wants.push(want(Kind::Lib, vec![l.clone()], required, None, format!("-l{l}"), file, n + 1));
                    }
                }
            }
        }
    }
}

// ------------------------------------------------------------ system names

/// Libraries of the C runtime and compiler (Unix names).
fn system_lib(l: &str) -> bool {
    matches!(l.to_ascii_lowercase().as_str(), "c" | "m" | "dl" | "rt" | "pthread" | "pthreads" | "stdc++" | "c++" | "gcc" | "gcc_s" | "util" | "resolv" | "nsl" | "socket" | "atomic" | "execinfo" | "posix4" | "network" | "root" | "be" | "bsd" | "kvm" | "proc" | "procstat" | "mvec" | "quadmath" | "gomp" | "omp" | "iomp5")
}

/// Libraries and pkg-config modules that exist only on Unix systems
/// (Linux, BSD, macOS): a Windows build doesn't use them.
pub fn unix_only(n: &str) -> bool {
    let l = n.to_ascii_lowercase();
    let l = l.strip_prefix("lib").unwrap_or(&l);
    l.starts_with("xcb") || l.starts_with("x11") || l.starts_with("wayland") || l.starts_with("mmal") || l.starts_with("native_media") || l.starts_with("native_window") || l.starts_with("systemd")
        || matches!(
            l,
            "xft" | "xpm" | "xt" | "xmu" | "xaw" | "xaw7" | "xss" | "xtst" | "xcomposite" | "xdamage" | "xxf86vm" | "xau" | "xdmcp" | "ice" | "sm" | "alsa" | "asound" | "pulse" | "pulse-simple" | "drm" | "v4l2" | "v4l1" | "v4lconvert" | "xext" | "xv" | "xfixes" | "xrandr" | "xrender" | "xinerama" | "xcursor" | "xi" | "xkbcommon" | "xshmfence" | "vdpau" | "udev" | "cap" | "acl" | "attr" | "richacl" | "selinux" | "bsd" | "gnu" | "regex" | "md" | "bcm_host" | "vcos" | "sndio" | "rockchip_mpp" | "iec61883" | "raw1394" | "avc1394" | "rom1394" | "dc1394-2" | "dc1394" | "cdio_paranoia" | "cdio_cdda" | "icucore" | "execinfo" | "kvm" | "procstat" | "util" | "watt" | "gbm" | "va-drm" | "va-x11" | "pipewire-0.3" | "libpipewire-0.3" | "dbus-1" | "gio-unix-2.0" | "inotify" | "uring" | "smbclient"
        )
}

/// Libraries that come with Windows (the SDK's import libraries).
fn windows_system_lib(l: &str) -> bool {
    let l = l.to_ascii_lowercase();
    let l = l.trim_end_matches(".lib");
    matches!(
        l,
        "dwrite" | "d2d1" | "usp10" | "gdiplus" | "dsound" | "mf" | "mfreadwrite" | "ksuser" | "dxva2" | "evr" | "uxtheme" | "windowscodecs" | "kernel32" | "user32" | "gdi32" | "advapi32" | "shell32" | "ole32" | "oleaut32" | "uuid" | "ws2_32" | "wsock32" | "winmm" | "comdlg32" | "comctl32" | "crypt32" | "bcrypt" | "ncrypt" | "secur32" | "iphlpapi" | "psapi" | "dbghelp" | "shlwapi" | "version" | "winspool" | "userenv" | "ntdll" | "dwmapi" | "d3d9" | "d3d11" | "d3d12" | "dxgi" | "dxguid" | "d3dcompiler" | "mfplat" | "mfuuid" | "strmiids" | "opengl32" | "glu32" | "setupapi" | "hid" | "imm32" | "normaliz" | "wldap32" | "rpcrt4" | "mswsock" | "netapi32" | "mpr" | "wininet" | "winhttp" | "urlmon" | "vfw32" | "avrt" | "propsys" | "runtimeobject" | "synchronization" | "pathcch" | "mincore" | "onecore" | "ucrt" | "msvcrt" | "vcruntime" | "legacy_stdio_definitions" | "winscard" | "windowsapp" | "shcore" | "xaudio2"
    )
}

/// Headers of the C/C++ standard library, POSIX and Windows.
fn system_header(h: &str) -> bool {
    let h = h.to_ascii_lowercase();
    if h.starts_with("sys/") || h.starts_with("netinet/") || h.starts_with("arpa/") || h.starts_with("net/") || h.starts_with("linux/") || h.starts_with("mach/") || h.starts_with("machine/") || h.starts_with("bits/") || h.starts_with("asm/") {
        return true;
    }
    const STD: &[&str] = &[
        "winscard.h", "assert.h", "complex.h", "ctype.h", "errno.h", "fenv.h", "float.h", "inttypes.h", "iso646.h", "limits.h", "locale.h", "math.h", "setjmp.h", "signal.h", "stdalign.h", "stdarg.h", "stdatomic.h", "stdbool.h", "stddef.h", "stdint.h", "stdio.h", "stdlib.h", "stdnoreturn.h", "string.h", "tgmath.h", "threads.h", "time.h", "uchar.h", "wchar.h", "wctype.h", "memory.h", "strings.h", "unistd.h", "fcntl.h", "dirent.h", "dlfcn.h", "pthread.h", "poll.h", "pwd.h", "grp.h", "termios.h", "sched.h", "semaphore.h", "spawn.h", "syslog.h", "utime.h", "netdb.h", "ifaddrs.h", "langinfo.h", "libgen.h", "fnmatch.h", "glob.h", "regex.h", "search.h", "malloc.h", "alloca.h", "io.h", "direct.h", "process.h", "conio.h", "windows.h", "winsock2.h", "ws2tcpip.h", "wincrypt.h", "bcrypt.h", "shlobj.h", "intrin.h", "immintrin.h", "emmintrin.h", "xmmintrin.h", "arm_neon.h", "cpuid.h", "x86intrin.h", "endian.h", "byteswap.h", "features.h", "getopt.h", "iconv.h", "libintl.h", "locale.h", "nl_types.h", "utmp.h", "utmpx.h", "paths.h", "err.h", "sysexits.h", "ucontext.h", "execinfo.h", "valgrind/valgrind.h", "linux/fs.h", "mntent.h", "attr/xattr.h", "acl/libacl.h", "copyfile.h", "membership.h", "wincon.h", "winioctl.h", "objbase.h", "tchar.h", "share.h", "crtdbg.h",
    ];
    STD.contains(&h.as_str())
}

// ------------------------------------------------------------ resolving

/// Irregular names: what a CMake package, pkg-config module or library is
/// called as a conda-forge package / vcpkg port.
fn alias(n: &str) -> Option<(&'static str, &'static str)> {
    Some(match n {
        "zlib" | "z" => ("zlib", "zlib"),
        "png" | "libpng" | "png16" | "libpng16" => ("libpng", "libpng"),
        "jpeg" | "libjpeg" | "turbojpeg" | "libturbojpeg" => ("libjpeg-turbo", "libjpeg-turbo"),
        "tiff" | "libtiff-4" | "libtiff" => ("libtiff", "tiff"),
        "gif" | "giflib" => ("giflib", "giflib"),
        "webp" | "libwebp" | "libwebpmux" | "libwebpdemux" | "webpmux" | "webpdemux" | "libsharpyuv" => ("libwebp", "libwebp"),
        "freetype" | "freetype2" => ("freetype", "freetype"),
        "openssl" | "libssl" | "libcrypto" | "ssl" | "crypto" => ("openssl", "openssl"),
        "curl" | "libcurl" => ("libcurl", "curl"),
        "libxml2" | "libxml-2.0" | "xml2" => ("libxml2", "libxml2"),
        "libxslt" | "xslt" | "libexslt" => ("libxslt", "libxslt"),
        "bzip2" | "bz2" | "bzlib" => ("bzip2", "bzip2"),
        "liblzma" | "lzma" => ("liblzma-devel", "liblzma"),
        "zstd" | "libzstd" => ("zstd", "zstd"),
        "lz4" | "liblz4" | "lz4-c" => ("lz4-c", "lz4"),
        "iconv" | "libiconv" => ("libiconv", "libiconv"),
        "intl" | "libintl" => ("libintl-devel", "gettext"),
        "sqlite3" | "sqlite" => ("libsqlite", "sqlite3"),
        "postgresql" | "pq" | "libpq" => ("libpq", "libpq"),
        "protobuf" | "libprotobuf" => ("libprotobuf", "protobuf"),
        "absl" | "abseil" | "libabseil" => ("libabseil", "abseil"),
        "eigen3" | "eigen" => ("eigen", "eigen3"),
        "glfw3" | "glfw" => ("glfw", "glfw3"),
        "openal" | "openal-soft" => ("openal-soft", "openal-soft"),
        "mp3lame" | "libmp3lame" | "lame" => ("lame", "mp3lame"),
        "opus" | "libopus" => ("libopus", "opus"),
        "ogg" | "libogg" => ("libogg", "libogg"),
        "vorbis" | "vorbisenc" | "vorbisfile" | "libvorbis" => ("libvorbis", "libvorbis"),
        "flac" | "libflac" => ("libflac", "libflac"),
        "sndfile" | "libsndfile" => ("libsndfile", "libsndfile"),
        "fftw3" | "fftw3f" | "fftw" => ("fftw", "fftw3"),
        "cares" | "c-ares" | "libcares" => ("c-ares", "c-ares"),
        "lzo2" | "lzo" => ("lzo", "lzo"),
        "icu" | "icu-uc" | "icu-i18n" | "icu-io" | "icuuc" | "icui18n" => ("icu", "icu"),
        "glib" | "glib-2.0" | "gobject-2.0" | "gio-2.0" | "gmodule-2.0" | "gthread-2.0" | "gio-unix-2.0" | "gio-windows-2.0" => ("glib", "glib"),
        "gtk+-3.0" | "gtk3" => ("gtk3", "gtk3"),
        "cairo" | "cairo-ft" | "cairo-gobject" | "cairo-win32" => ("cairo", "cairo"),
        "harfbuzz" | "harfbuzz-subset" | "harfbuzz-icu" | "harfbuzz-gobject" => ("harfbuzz", "harfbuzz"),
        "pango" | "pangocairo" | "pangoft2" => ("pango", "pango"),
        "nghttp2" | "libnghttp2" => ("libnghttp2", "nghttp2"),
        "nghttp3" | "libnghttp3" => ("libnghttp3", "nghttp3"),
        "libpsl" | "psl" => ("libpsl", "libpsl"),
        "libidn2" | "idn2" => ("libidn2", "libidn2"),
        "ssh2" | "libssh2" => ("libssh2", "libssh2"),
        "libssh" | "ssh" => ("libssh", "libssh"),
        "brotli" | "libbrotlidec" | "libbrotlienc" | "libbrotlicommon" | "brotlidec" | "brotlienc" => ("brotli", "brotli"),
        "expat" | "libexpat" => ("expat", "expat"),
        "x264" => ("x264", "x264"),
        "x265" => ("x265", "x265"),
        "dav1d" | "libdav1d" => ("dav1d", "dav1d"),
        "aom" | "libaom" => ("aom", "aom"),
        "vpx" | "libvpx" => ("libvpx", "libvpx"),
        "fdk-aac" | "fdk_aac" | "libfdk_aac" | "libfdk-aac" => ("fdk-aac", "fdk-aac"),
        "svtav1enc" | "svt-av1" => ("svt-av1", "svt-av1"),
        "theora" | "theoradec" | "theoraenc" | "libtheora" => ("libtheora", "libtheora"),
        "speex" | "libspeex" => ("speex", "speex"),
        "openjp2" | "libopenjp2" | "openjpeg" => ("openjpeg", "openjpeg"),
        "lcms2" | "lcms" | "little-cms2" | "little-cms" => ("lcms2", "lcms2"),
        "ass" | "libass" => ("libass", "libass"),
        "fribidi" => ("fribidi", "fribidi"),
        "fontconfig" => ("fontconfig", "fontconfig"),
        "graphite2" => ("graphite2", "graphite2"),
        "srt" | "libsrt" | "haisrt" => ("libsrt", "libsrt"),
        "zimg" => ("zimg", "zimg"),
        "soxr" => ("soxr", "soxr"),
        "openexr" => ("openexr", "openexr"),
        "boost" => ("libboost-devel", "boost"),
        "gtest" | "gmock" | "googletest" => ("gtest", "gtest"),
        "nlohmann_json" => ("nlohmann_json", "nlohmann-json"),
        "sdl2" => ("sdl2", "sdl2"),
        "sdl3" => ("sdl3", "sdl3"),
        "libarchive" | "archive" => ("libarchive", "libarchive"),
        "libb2" | "b2" => ("libb2", "libb2"),
        "mbedtls" | "mbedcrypto" | "mbedx509" => ("mbedtls", "mbedtls"),
        "gmp" => ("gmp", "gmp"),
        "mpfr" => ("mpfr", "mpfr"),
        "pcre2" | "libpcre2-8" | "pcre2-8" => ("pcre2", "pcre2"),
        "pcre" | "libpcre" => ("pcre", "pcre"),
        "yaml" | "libyaml" | "yaml-0.1" => ("yaml", "libyaml"),
        "uv" | "libuv" => ("libuv", "libuv"),
        "usb-1.0" | "libusb-1.0" | "libusb" => ("libusb", "libusb"),
        "libavcodec" | "libavformat" | "libavutil" | "libavfilter" | "libavdevice" | "libswscale" | "libswresample" | "libpostproc" | "avcodec" | "avformat" | "avutil" | "swscale" | "swresample" | "ffmpeg" => ("ffmpeg", "ffmpeg"),
        "libzmq" | "zmq" | "zeromq" => ("zeromq", "zeromq"),
        "jack" | "jack2" => ("jack2", "jack2"),
        "libtls" | "tls" | "libressl" => ("libressl", "libressl"),
        "charset" | "libcharset" => ("libiconv", "libiconv"),
        "pcre2posix" | "pcre2-posix" | "libpcre2-posix" => ("pcre2", "pcre2"),
        "pcreposix" | "libpcreposix" => ("pcre", "pcre"),
        "bsdxml" => ("expat", "expat"),
        "qt5" => ("qt-main", "qt5-base"),
        "libtorrent-rasterbar" | "libtorrentrasterbar" => ("libtorrent-rasterbar", "libtorrent"),
        "whisper" | "whisper-cpp" | "whisper.cpp" => ("whisper.cpp", "whisper-cpp"),
        _ => return None,
    })
}

/// conda-forge's name for a library or tool known by another (`flac`,
/// `sqlite3`, `bison`), if it is among `names`.
pub fn conda_name(n: &str, names: &[String]) -> Option<String> {
    let found = match n.to_ascii_lowercase().as_str() {
        // Only the port for Windows: `install::usual_name` has the rest.
        "bison" | "flex" => "winflexbison",
        n => alias(n)?.0,
    };
    (found != n && names.binary_search_by(|x| x.as_str().cmp(found)).is_ok()).then(|| found.to_string())
}

/// vcpkg's name for a conda-forge library.
pub fn vcpkg_name(conda: &str) -> String {
    let n = conda.to_ascii_lowercase();
    let base = n.strip_suffix("-devel").or_else(|| n.strip_suffix("-dev")).unwrap_or(&n);
    let short = base.strip_prefix("lib").unwrap_or(base);
    [&n[..], base, short].iter().find_map(|k| alias(k)).map(|(_, v)| v.to_string()).unwrap_or_else(|| base.to_string())
}

/// Do a library's own name (of its CMake package or pkg-config module) and the
/// name that somebody asks for mean the same?
pub fn same_library(own: &str, asked: &str) -> bool {
    use crate::sources::norm;
    let (o, a) = (own.to_ascii_lowercase(), asked.to_ascii_lowercase());
    let known = |n: &str| alias(n).is_some_and(|(c, v)| c == a || v == a);
    norm(&o) == norm(&a) || known(&o) || candidates(&o).iter().take(3).any(|c| *c == a || *c == a.trim_end_matches("-main").trim_end_matches("-devel").trim_end_matches("-dev"))
}

/// Names to try for `n` as a package, most likely first.
fn candidates(n: &str) -> Vec<String> {
    let n = n.to_ascii_lowercase();
    let n = n.trim_end_matches(".h").to_string();
    let mut v: Vec<String> = Vec::new();
    let mut push = |s: String| {
        if !s.is_empty() && !v.contains(&s) {
            v.push(s);
        }
    };
    push(n.clone());
    // The libraries of something big (qt6-main).
    push(format!("{n}-main"));
    let base = n.strip_prefix("lib").unwrap_or(&n).to_string();
    push(format!("lib{base}"));
    push(base.clone());
    // Versions in names: glib-2.0, libtiff-4, lilv-0, freetype2.
    let unver = n.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.').trim_end_matches(['-', '_']).to_string();
    if unver.len() >= 4 && unver != n {
        let ub = unver.strip_prefix("lib").unwrap_or(&unver).to_string();
        push(unver.clone());
        push(format!("lib{ub}"));
        push(ub);
    }
    push(n.replace('_', "-"));
    // A sub-library (ngtcp2_crypto_ossl, opencv_core): its project.
    if let Some((head, _)) = n.split_once('_') {
        if head.len() >= 3 {
            push(head.to_string());
        }
    }
    v
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    CondaForge,
    Vcpkg,
    /// Neither has it: where it is, and its `[source]` spec.
    Elsewhere(crate::sources::Place, String),
}

/// conda-forge names a want could resolve to (to look up before resolving).
pub fn conda_candidates(wants: &[Want], conda: &[String]) -> Vec<String> {
    let mut out: HashSet<String> = HashSet::new();
    for w in wants {
        for k in want_keys(w) {
            let k = k.to_ascii_lowercase();
            if let Some((c, _)) = alias(&k) {
                out.insert(c.to_string());
            }
            for c in candidates(&k) {
                if conda.binary_search(&c).is_ok() {
                    out.insert(c);
                }
            }
        }
    }
    let mut v: Vec<String> = out.into_iter().collect();
    v.sort();
    v
}

/// Of these conda-forge packages, the Python ones (noarch: python, or
/// builds per Python version): never what a C/C++ build means.
pub fn python_packages(chan: &crate::conda::Channel, names: &[String]) -> HashSet<String> {
    let work = std::sync::Mutex::new(names.to_vec());
    let found = std::sync::Mutex::new(HashSet::new());
    std::thread::scope(|sc| {
        for _ in 0..8 {
            sc.spawn(|| loop {
                let Some(n) = work.lock().unwrap().pop() else { break };
                if let Ok(rs) = chan.records(&n) {
                    if let Some(r) = rs.first() {
                        let b = r.build.as_bytes();
                        let py_build = b.starts_with(b"py") && b.get(2).is_some_and(|c| c.is_ascii_digit() || *c == b'_' || *c == b'h');
                        // Every build of it for some Python (boost).
                        let needs_python = rs.iter().all(|r| r.depends.iter().any(|d| d == "python" || d.starts_with("python ") || d.starts_with("python_abi")));
                        if r.noarch == "python" || py_build || needs_python {
                            found.lock().unwrap().insert(n);
                        }
                    }
                }
            });
        }
    });
    found.into_inner().unwrap()
}

fn want_keys(w: &Want) -> Vec<String> {
    match w.kind {
        Kind::Header => {
            // lame/lame.h -> lame; zlib.h -> zlib.
            let h = &w.names[0];
            let dir = h.split('/').next().filter(|_| h.contains('/')).unwrap_or(h);
            vec![dir.trim_end_matches(".h").to_string()]
        }
        _ => w.names.clone(),
    }
}

/// The package `organic add` should install for a want: for each name the
/// build accepts, in order, a conda-forge package (not a Python one), else
/// a vcpkg port.
pub fn resolve(w: &Want, conda: &[String], vcpkg: &[String], python: &HashSet<String>) -> Option<(String, Source)> {
    let in_conda = |c: &str| conda.binary_search(&c.to_string()).is_ok() && !python.contains(c);
    let in_vcpkg = |c: &str| vcpkg.binary_search(&c.to_string()).is_ok();
    for k in want_keys(w) {
        let k = k.to_ascii_lowercase();
        if let Some((c, p)) = alias(&k) {
            if in_conda(c) {
                return Some((c.to_string(), Source::CondaForge));
            }
            if in_vcpkg(p) {
                return Some((p.to_string(), Source::Vcpkg));
            }
        }
        let cands = candidates(&k);
        if let Some(c) = cands.iter().find(|c| in_conda(c)) {
            return Some((c.clone(), Source::CondaForge));
        }
        if let Some(c) = cands.iter().find(|c| in_vcpkg(c)) {
            return Some((c.clone(), Source::Vcpkg));
        }
    }
    None
}

/// The package for a library known by this name to somebody else (Homebrew's
/// `jpeg-turbo`, `openssl@3`).
pub fn resolve_name(n: &str, conda: &[String], vcpkg: &[String], python: &dyn Fn(&[String]) -> HashSet<String>) -> Option<(String, Source)> {
    let w = want(Kind::Lib, vec![n.split('@').next().unwrap_or(n).to_string()], None, None, String::new(), "", 0);
    let python = python(&conda_candidates(std::slice::from_ref(&w), conda));
    resolve(&w, conda, vcpkg, &python)
}

/// Names to look for elsewhere.
pub fn other_names(names: &[String]) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for c in names.iter().flat_map(|n| candidates(n)) {
        if !v.contains(&c) {
            v.push(c);
        }
    }
    v
}

/// The places that have the version asked for before the others.
pub fn new_enough(found: Vec<crate::sources::Found>, least: Option<&str>) -> Vec<crate::sources::Found> {
    let Some(least) = least.map(crate::conda::Version::parse) else { return found };
    let (mut new, old): (Vec<_>, Vec<_>) = found.into_iter().partition(|f| crate::conda::Version::parse(f.version.trim_start_matches('v')).cmp(&least).is_ge());
    new.extend(old);
    new
}

/// Look for the libraries that neither conda-forge nor vcpkg has: in what
/// the project says itself, then in the other indexes. Returns the indexes
/// that couldn't be read.
pub fn look_elsewhere(rows: &mut Vec<Row>, scan: &Scan) -> Vec<String> {
    use crate::sources::{norm, Indexes, Place};
    let mut open: Vec<&mut Row> = rows.iter_mut().filter(|r| r.have.is_none() && r.source.is_none()).collect();
    for r in open.iter_mut() {
        let names = other_names(&r.names);
        if let Some((_, spec)) = scan.declared.iter().find(|(n, _)| names.iter().any(|m| norm(m) == norm(n))) {
            r.source = Some(Source::Elsewhere(Place::Project, spec.clone()));
        }
    }
    open.retain(|r| r.source.is_none());
    if open.is_empty() {
        return Vec::new();
    }
    let ix = Indexes::load();
    let work = std::sync::Mutex::new(open);
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| loop {
                let Some(r) = work.lock().unwrap().pop() else { break };
                let names = other_names(&r.names);
                if let Some(f) = new_enough(ix.find(&names, false), scan.least_of(&names)).into_iter().next() {
                    r.name = f.name;
                    r.source = Some(Source::Elsewhere(f.place, f.spec));
                }
            });
        }
    });
    // Two modules of one library (opencore-amrnb and -amrwb).
    let mut i = 1;
    while i < rows.len() {
        match rows[..i].iter().position(|r| r.name == rows[i].name && r.source == rows[i].source) {
            Some(first) => {
                let r = rows.remove(i);
                rows[first].required |= r.required;
                rows[first].asked.extend(r.asked);
                rows[first].options.extend(r.options);
            }
            None => i += 1,
        }
    }
    rows.sort_by(|a, b| (!a.required, &a.name).cmp(&(!b.required, &b.name)));
    ix.failed.iter().map(|(p, e)| format!("{}: {e}", p.name())).collect()
}

// ------------------------------------------------------------ what's here

/// What the library prefixes already provide.
#[derive(Default)]
pub struct Have {
    /// pkg-config module -> version.
    pub modules: HashMap<String, String>,
    /// Installed packages (conda-forge names, vcpkg ports).
    pub packages: HashSet<String>,
    /// Import libraries (`zlib`, `libpng16`...), lowercase, no extension.
    pub libs: HashSet<String>,
    /// CMake package config directories, lowercase.
    pub cmake: HashSet<String>,
}

pub fn have(cwd: &Path, env: &[(String, String)]) -> Have {
    let mut h = Have::default();
    let popts = crate::pc::ParseOpts { define_prefix: true, prefix_var: "prefix", globals: &[], sysroot: "" };
    for d in crate::pc::search_path(cwd, env, &[], false) {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if let Some(m) = n.strip_suffix(".pc") {
                if h.modules.contains_key(m) {
                    continue;
                }
                let v = crate::pc::parse(&e.path(), m, &popts).map(|(pc, _)| pc.version().to_string()).unwrap_or_default();
                h.modules.insert(m.to_string(), v);
            }
        }
    }
    for p in crate::prefix::detect(cwd, env) {
        if let crate::Kind::Installed { lib, .. } = &p.kind {
            h.cmake.extend(crate::onpc::names_in(&p.root, lib).into_iter().map(|(n, _)| n.to_ascii_lowercase()));
        }
        let lib = p.lib_dirs().into_iter().next().unwrap_or(p.root.join("lib"));
        if let Ok(rd) = std::fs::read_dir(&lib) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_ascii_lowercase();
                if let Some(s) = n.strip_suffix(".lib") {
                    h.libs.insert(s.to_string());
                }
            }
        }
        for d in [lib.join("cmake"), p.root.join("share"), p.root.join("cmake")] {
            if let Ok(rd) = std::fs::read_dir(&d) {
                for e in rd.flatten() {
                    h.cmake.insert(e.file_name().to_string_lossy().to_ascii_lowercase());
                }
            }
        }
        if p.kind == crate::Kind::Source {
            h.packages.extend(crate::source::installed(&p.root).into_iter().map(|(n, _)| n));
        }
        // conda-meta/<name>-<version>-<build>.json; vcpkg/info/<port>_<ver>_<triplet>.list
        if let Some(env_dir) = p.root.parent() {
            if let Ok(rd) = std::fs::read_dir(env_dir.join("conda-meta")) {
                for e in rd.flatten() {
                    let n = e.file_name().to_string_lossy().into_owned();
                    if let Some(stem) = n.strip_suffix(".json") {
                        let parts: Vec<&str> = stem.rsplitn(3, '-').collect();
                        if parts.len() == 3 {
                            h.packages.insert(parts[2].to_string());
                        }
                    }
                }
            }
            if let Ok(rd) = std::fs::read_dir(env_dir.join("vcpkg").join("info")) {
                for e in rd.flatten() {
                    let n = e.file_name().to_string_lossy().into_owned();
                    if let Some(port) = n.split('_').next() {
                        h.packages.insert(port.to_string());
                    }
                }
            }
        }
    }
    h
}

/// Is the want already satisfied? Some(version or "") if so.
pub fn status(w: &Want, resolved: Option<&str>, h: &Have) -> Option<String> {
    for n in &w.names {
        if let Some(v) = h.modules.get(n).or_else(|| h.modules.get(&n.to_ascii_lowercase())) {
            return Some(v.clone());
        }
    }
    // The package's own pkg-config module gives a version.
    if let Some(v) = resolved.and_then(|r| h.modules.get(r).or_else(|| h.modules.get(&format!("lib{r}")))) {
        if !v.is_empty() {
            return Some(v.clone());
        }
    }
    if let Some(r) = resolved {
        if h.packages.contains(r) {
            return Some(String::new());
        }
    }
    match w.kind {
        Kind::Cmake => {
            let n = w.names[0].to_ascii_lowercase();
            if h.cmake.contains(&n) {
                return Some(String::new());
            }
            if let Some((c, p)) = alias(&n) {
                if h.packages.contains(c) || h.packages.contains(p) {
                    return Some(String::new());
                }
                if let Some(v) = h.modules.get(c).or_else(|| h.modules.get(&format!("lib{n}"))) {
                    return Some(v.clone());
                }
            }
        }
        Kind::Lib => {
            for n in &w.names {
                let l = n.to_ascii_lowercase();
                if h.libs.contains(&l) || h.libs.contains(&format!("lib{l}")) {
                    return Some(String::new());
                }
            }
        }
        _ => {}
    }
    None
}

// ------------------------------------------------------------ vcpkg ports

/// The names of vcpkg's ports: a classic checkout's ports/ directory, else
/// the registry's versions/baseline.json (downloaded once a week).
pub fn vcpkg_ports(env: &[(String, String)]) -> Vec<String> {
    let get = |k: &str| env.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone());
    if let Some(r) = get("VCPKG_ROOT") {
        if let Ok(rd) = std::fs::read_dir(Path::new(&r).join("ports")) {
            let mut v: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            v.sort();
            if !v.is_empty() {
                return v;
            }
        }
    }
    let cache = crate::conda::cache_root().join("vcpkg-ports.txt");
    let fresh = std::fs::metadata(&cache).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() < 7 * 86400);
    if fresh {
        if let Ok(t) = std::fs::read_to_string(&cache) {
            return t.lines().map(|l| l.to_string()).collect();
        }
    }
    let url = "https://raw.githubusercontent.com/microsoft/vcpkg/master/versions/baseline.json";
    let Ok(data) = crate::net::fetch(url) else {
        // Offline: an older list is better than none.
        return std::fs::read_to_string(&cache).map(|t| t.lines().map(|l| l.to_string()).collect()).unwrap_or_default();
    };
    let Ok(v) = crate::value::parse_json(&String::from_utf8_lossy(&data)) else { return Vec::new() };
    let mut names: Vec<String> = v.get("default").map(|d| d.obj().iter().map(|(k, _)| k.clone()).collect()).unwrap_or_default();
    names.sort();
    let _ = std::fs::create_dir_all(crate::conda::cache_root());
    let _ = std::fs::write(&cache, names.join("\n"));
    names
}

// ------------------------------------------------------------ report

/// Unix-only libraries the scan found (not shown as missing).
pub fn unix_only_names(s: &Scan) -> Vec<String> {
    let mut v: Vec<String> = s.wants.iter().filter(|w| w.names.iter().all(|n| unix_only(n))).map(|w| w.names[0].clone()).collect();
    v.sort();
    v.dedup();
    v
}

pub struct Row {
    pub name: String,
    /// What the build calls it.
    pub names: Vec<String>,
    pub source: Option<Source>,
    pub required: bool,
    pub options: Vec<String>,
    pub asked: Vec<String>,
    pub have: Option<String>,
}

/// One row per library: wants that resolve to the same package (or have
/// the same name) are merged.
pub fn rows(s: &Scan, conda: &[String], vcpkg: &[String], python: &HashSet<String>, h: &Have) -> Vec<Row> {
    let mut by: BTreeMap<String, Row> = BTreeMap::new();
    for w in &s.wants {
        if w.names.iter().all(|n| unix_only(n)) {
            continue;
        }
        let r = resolve(w, conda, vcpkg, python);
        let st = status(w, r.as_ref().map(|(n, _)| n.as_str()), h);
        // A header no package matches is most likely a system header.
        if w.kind == Kind::Header && r.is_none() && st.is_none() {
            continue;
        }
        let key = r.as_ref().map(|(n, _)| n.clone()).unwrap_or_else(|| w.names[0].to_ascii_lowercase());
        let row = by.entry(key.clone()).or_insert_with(|| Row { name: key, names: want_keys(w), source: r.as_ref().map(|(_, s)| s.clone()), required: false, options: Vec::new(), asked: Vec::new(), have: None });
        row.required |= w.required == Some(true);
        if let Some(o) = &w.option {
            if !row.options.contains(o) {
                row.options.push(o.clone());
            }
        }
        if !row.asked.contains(&w.asked) {
            row.asked.push(w.asked.clone());
        }
        if st.is_some() && row.have.as_deref().is_none_or(|v| v.is_empty()) {
            row.have = st;
        }
    }
    let mut v: Vec<Row> = by.into_values().collect();
    v.sort_by(|a, b| (!a.required, &a.name).cmp(&(!b.required, &b.name)));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty() -> Scan {
        Scan { files: Vec::new(), wants: Vec::new(), tools: Vec::new(), declared: Vec::new(), least: Vec::new() }
    }

    fn find<'a>(s: &'a Scan, name: &str) -> Option<&'a Want> {
        s.wants.iter().find(|w| w.names[0] == name)
    }

    #[test]
    fn oldest_versions() {
        let mut v = Vec::new();
        least_versions("require_pkg_config libsvtjpegxs \"SvtJpegxs >= 0.10.0\" x.h\npkg_check_modules(F REQUIRED fdk-aac>=2.0)\ndependency('glib-2.0', version: '>= 2.40')\ndependency('cairo', required: false,\n  version: ['>= 1.10'])\nif(A VERSION_GREATER 3)\ntest $# >= 1\n", &mut v);
        let v: Vec<String> = v.iter().map(|(n, v)| format!("{n} {v}")).collect();
        assert_eq!(v, ["SvtJpegxs 0.10.0", "fdk-aac 2.0", "glib-2.0 2.40", "cairo 1.10"]);
        let s = Scan { least: vec![("SvtJpegxs".into(), "0.10.0".into()), ("svt-jpegxs".into(), "0.9".into())], ..empty() };
        assert_eq!(s.least_of(&["libsvtjpegxs".into()]), Some("0.10.0"));
    }

    #[test]
    fn cmake() {
        let t = r#"
option(WITH_X "x" OFF)
find_package(ZLIB 1.2 REQUIRED)
if(WITH_X)
  find_package(X REQUIRED)
endif()
if(APPLE)
  find_library(CF NAMES CoreFoundation)
endif()
if(NOT WIN32)
  find_package(Unixy REQUIRED)
endif()
find_package(Perl)
find_package(Threads)
pkg_check_modules(FDK REQUIRED IMPORTED_TARGET fdk-aac>=2.0) # comment
find_library(LZO_LIBRARY NAMES lzo2 liblzo2 PATHS /opt)
find_package(Bar CONFIG)
"#;
        let mut s = empty();
        let opts: HashSet<String> = ["WITH_X".to_string()].into_iter().collect();
        scan_cmake("CMakeLists.txt", t, &FindModules::default(), &opts, &HashMap::new(), &mut s);
        assert_eq!(find(&s, "ZLIB").unwrap().required, Some(true));
        let x = find(&s, "X").unwrap();
        assert_eq!((x.required, x.option.as_deref()), (Some(false), Some("WITH_X")));
        assert!(find(&s, "CoreFoundation").is_none() && find(&s, "Unixy").is_none() && find(&s, "Threads").is_none());
        assert_eq!(s.tools, vec!["Perl"]);
        let f = find(&s, "fdk-aac").unwrap();
        assert_eq!((f.kind, f.required), (Kind::Pkg, Some(true)));
        assert_eq!(find(&s, "lzo2").unwrap().names, vec!["lzo2", "liblzo2"]);
        assert_eq!(find(&s, "Bar").unwrap().required, Some(false));
    }

    #[test]
    fn sources_in_build_files() {
        let sum = "ab".repeat(32);
        let commit = "cd".repeat(20);
        let t = format!(r#"
include(FetchContent)
FetchContent_Declare(googletest URL https://github.com/google/googletest/archive/v1.15.2.zip URL_HASH SHA256={sum})
FetchContent_Declare(
  Catch2
  GIT_REPOSITORY https://github.com/catchorg/Catch2.git
  GIT_TAG        v3.4.0 # or later
)
FetchContent_Declare(pinned GIT_REPOSITORY https://example.org/pinned GIT_TAG {commit})
FetchContent_Declare(variable URL ${{URL}})
FetchContent_Declare(local SOURCE_DIR ../x)
ExternalProject_Add(ep URL http://example.org/ep.tgz)
CPMAddPackage("gh:fmtlib/fmt#10.2.1")
CPMAddPackage("gh:nlohmann/json@3.11.3")
CPMAddPackage(NAME cxxopts GITHUB_REPOSITORY jarro2783/cxxopts VERSION 2.2.1 OPTIONS "A YES")
"#);
        let mut s = empty();
        scan_cmake("CMakeLists.txt", &t, &FindModules::default(), &HashSet::new(), &HashMap::new(), &mut s);
        let got: Vec<(&str, &str)> = s.declared.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        assert_eq!(got, [
            ("googletest", &format!("https://github.com/google/googletest/archive/v1.15.2.zip#sha256={sum}")[..]),
            ("catch2", "https://github.com/catchorg/Catch2.git@v3.4.0"),
            ("pinned", &format!("https://example.org/pinned.git#commit={commit}")),
            ("fmt", "https://github.com/fmtlib/fmt.git@10.2.1"),
            ("json", "https://github.com/nlohmann/json.git@v3.11.3"),
            ("cxxopts", "https://github.com/jarro2783/cxxopts.git@v2.2.1"),
        ]);
        let w = format!("[wrap-file]\ndirectory = x-1.0\nsource_url = https://example.org/x-1.0.tar.xz\nsource_filename = x-1.0.tar.xz\nsource_hash = {sum}\n\n[provide]\nx = x_dep\n");
        assert_eq!(wrap("x", &w), Some(("x".into(), format!("https://example.org/x-1.0.tar.xz#sha256={sum}"))));
        assert_eq!(wrap("y", "[wrap-git]\nurl = https://example.org/y.git\nrevision = head\ndepth = 1\n"), Some(("y".into(), "https://example.org/y.git".into())));
        assert_eq!(cmake_options("option(A \"a\" ON)\nif(A)\ncmake_dependent_option(B b ON A OFF)\nendif()"), ["A", "B"]);
        assert_eq!(meson_options("option('tests', type : 'boolean', value : true)\noption('demos', type: 'feature',\n  description: 'x (y)')"), [("tests".to_string(), "boolean".to_string()), ("demos".to_string(), "feature".to_string())]);
    }

    #[test]
    fn meson() {
        let t = r#"
zlib_dep = dependency('zlib')
glib_dep = dependency('glib-2.0', version: '>= 2.0', required: get_option('glib'))
png_opt = get_option('png')
png_dep = dependency('libpng', required: png_opt)
# dependency('commented')
if host_machine.system() == 'windows'
  w = dependency('wonly')
endif
t = dependency('threads')
lib = cc.find_library('m', required: false)
cairo = dependency('cairo', 'cairo-win32', required: false)
"#;
        let mut s = empty();
        scan_meson("meson.build", t, &mut s);
        assert_eq!(find(&s, "zlib").unwrap().required, Some(true));
        assert_eq!(find(&s, "glib-2.0").unwrap().option.as_deref(), Some("-Dglib=enabled"));
        assert_eq!(find(&s, "libpng").unwrap().option.as_deref(), Some("-Dpng=enabled"));
        assert_eq!(find(&s, "wonly").unwrap().required, Some(false));
        assert!(find(&s, "commented").is_none() && find(&s, "threads").is_none() && find(&s, "m").is_none());
        assert_eq!(find(&s, "cairo").unwrap().names, vec!["cairo", "cairo-win32"]);
    }

    #[test]
    fn autoconf() {
        let t = r#"
PKG_CHECK_MODULES([FOO], [libfoo >= 1.0 bar])
PKG_CHECK_MODULES([BAZ], [baz], [have_baz=yes], [have_baz=no])
dnl PKG_CHECK_MODULES([NOPE], [nope])
AC_CHECK_LIB([z], [inflate])
AC_CHECK_LIB(m, sin)
AC_SEARCH_LIBS([lzma_code], [lzma liblzma])
AC_CHECK_HEADERS([stdio.h lame/lame.h])
"#;
        let mut s = empty();
        scan_autoconf("configure.ac", t, &mut s);
        assert_eq!(find(&s, "libfoo").unwrap().required, Some(true));
        assert_eq!(find(&s, "bar").unwrap().required, Some(true));
        assert_eq!(find(&s, "baz").unwrap().required, Some(false));
        assert!(find(&s, "nope").is_none() && find(&s, "m").is_none() && find(&s, "stdio.h").is_none());
        assert_eq!(find(&s, "z").unwrap().kind, Kind::Lib);
        assert_eq!(find(&s, "lzma").unwrap().names, vec!["lzma", "liblzma"]);
        assert_eq!(find(&s, "lame/lame.h").unwrap().kind, Kind::Header);
    }

    #[test]
    fn configure_scripts() {
        // FFmpeg's style.
        let t = r#"
require_pkg_config(){
    :
}
enabled libx264           && require_pkg_config libx264 x264 "stdint.h x264.h" x264_encoder_encode
enabled libfdk_aac        && { check_pkg_config libfdk_aac fdk-aac "fdk-aac/aacenc_lib.h" aacEncOpen ||
                               { require libfdk_aac fdk-aac/aacenc_lib.h aacEncOpen -lfdk-aac &&
                                 warn "using libfdk without pkg-config"; } }
enabled libxavs           && require libxavs "stdint.h xavs.h" xavs_encoder_encode "-lxavs $pthreads_extralibs"
enabled frei0r            && require_headers "frei0r.h"
"#;
        let mut s = empty();
        scan_configure("configure", t, &mut s);
        let x = find(&s, "x264").unwrap();
        assert_eq!((x.option.as_deref(), x.required), (Some("--enable-libx264"), Some(false)));
        assert_eq!(find(&s, "fdk-aac").unwrap().option.as_deref(), Some("--enable-libfdk-aac"));
        assert_eq!(find(&s, "xavs").unwrap().names, vec!["xavs"]);
        assert_eq!(find(&s, "frei0r.h").unwrap().kind, Kind::Header);
        // x264's wrapper around pkg-config.
        let t = "pkg_check() {\n    pkg_cmd=\"$PKGCONFIG --exists $1\"\n}\nif pkg_check 'libswscale libavutil' ; then\n  :\nfi\n";
        let mut s = empty();
        scan_configure("configure", t, &mut s);
        assert!(find(&s, "libswscale").is_some() && find(&s, "libavutil").is_some());
        // Generated configure scripts.
        let t = "  if test -n \"$PKG_CONFIG\" && \\\n    { { $as_echo \"$as_me:${as_lineno-$LINENO}: \\$PKG_CONFIG --exists --print-errors \\\"libpng\\\"\"; } >&5\n  ($PKG_CONFIG --exists --print-errors \"libpng\") 2>&5\nLIBS=\"-lbz2  $LIBS\"\n";
        let mut s = empty();
        scan_configure("configure", t, &mut s);
        assert!(find(&s, "libpng").is_some(), "{:?}", s.wants);
        assert!(find(&s, "bz2").is_some());
    }

    #[test]
    fn makefiles() {
        let t = "CFLAGS += $(shell pkg-config --cflags gtk+-3.0)\nLDLIBS = -lm -lpng -lz -lws2_32\nifeq ($(WITH_X),1)\nLDLIBS += -lfoo\nendif\nall:\n\t$(CC) -o x x.c `pkg-config --libs sdl2`\n";
        let mut s = empty();
        scan_makefile("Makefile", t, &mut s);
        assert_eq!(find(&s, "gtk+-3.0").unwrap().required, Some(true));
        assert!(find(&s, "png").is_some() && find(&s, "z").is_some() && find(&s, "sdl2").is_some());
        assert!(find(&s, "m").is_none() && find(&s, "ws2_32").is_none());
        assert_eq!(find(&s, "foo").unwrap().required, Some(false));
    }

    /// `find_package(Name 1.2)`, also with the version in a variable of another file.
    #[test]
    fn versions_for_cmake() {
        let d = std::env::temp_dir().join(format!("organic-scan-versions-{}", std::process::id()));
        std::fs::create_dir_all(d.join("cmake")).unwrap();
        std::fs::write(d.join("CMakeLists.txt"), "set(minA 1.76)\nset(minB 3.0.2)\nset(twice 1)\nset(twice 2)\nset(text abc)\ninclude(cmake/Check.cmake)\n").unwrap();
        std::fs::write(d.join("cmake/Check.cmake"), "find_package(Aa ${minA} REQUIRED)\nfind_package(Bb ${minB}...4)\nfind_package(Cc 1.2...<2 CONFIG)\nfind_package(Dd ${twice})\nfind_package(Ee ${text})\nfind_package(Ff REQUIRED)\nif(APPLE)\n  find_package(Gg 9)\nendif()\nfind_package(Editbin REQUIRED)\nfind_package(Cards)\nfind_package(Hh)\n").unwrap();
        // One finds a program, one a part of Windows, one a library.
        std::fs::write(d.join("cmake/FindEditbin.cmake"), "find_program(E editbin.exe)\n").unwrap();
        std::fs::write(d.join("cmake/FindCards.cmake"), "find_path(I winscard.h HINTS /usr)\nfind_library(L NAMES pcsclite WinSCard HINTS x)\n").unwrap();
        std::fs::write(d.join("cmake/FindHh.cmake"), "find_path(I hh.h)\nfind_library(C crypt32)\nfind_library(L NAMES hh libhh)\n").unwrap();
        let s = scan(&d);
        let _ = std::fs::remove_dir_all(&d);
        let least: Vec<String> = s.least.iter().map(|(n, v)| format!("{n} {v}")).collect();
        assert_eq!(least, ["Aa 1.76", "Bb 3.0.2", "Cc 1.2"]);
        let names: Vec<&str> = s.wants.iter().map(|w| w.names[0].as_str()).collect();
        assert_eq!(names, ["Aa", "Bb", "Cc", "Dd", "Ee", "Ff", "Hh"]);
    }

    /// What a project says in vcpkg.json, but not what is in a copy of vcpkg.
    #[test]
    fn manifests_and_copies_of_vcpkg() {
        let d = std::env::temp_dir().join(format!("organic-scan-vcpkg-{}", std::process::id()));
        std::fs::create_dir_all(d.join("vcpkg/ports/x")).unwrap();
        std::fs::write(d.join("vcpkg/.vcpkg-root"), "").unwrap();
        std::fs::write(d.join("vcpkg/ports/x/CMakeLists.txt"), "find_package(NoSuch REQUIRED)").unwrap();
        std::fs::write(d.join("CMakeLists.txt"), "find_package(Qt6 REQUIRED COMPONENTS Core)\nfind_package(ZLIB REQUIRED)").unwrap();
        std::fs::write(d.join("vcpkg.json"), r#"{"dependencies": ["soxr", {"name": "lilv", "platform": "!windows"}, {"name": "wxwidgets", "features": []}, {"name": "a", "platform": "linux | osx"}, {"name": "b", "platform": "windows & !uwp"}, {"name": "vcpkg-cmake", "host": true}]}"#).unwrap();
        let s = scan(&d);
        let names: Vec<&str> = s.wants.iter().map(|w| w.names[0].as_str()).collect();
        assert_eq!(names, ["Qt6", "ZLIB", "soxr", "wxwidgets", "b"]);
        let conda = ["qt-main", "qt6-main", "soxr", "zlib"].map(String::from);
        let r = |n: &str| resolve(&want(Kind::Cmake, vec![n.into()], None, None, String::new(), "", 0), &conda, &["libtorrent".into(), "qtbase".into()], &HashSet::new()).map(|x| x.0);
        assert_eq!([r("Qt6"), r("Qt5"), r("LibtorrentRasterbar")], [Some("qt6-main".into()), Some("qt-main".into()), Some("libtorrent".into())]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn resolving() {
        let mut conda: Vec<String> = ["glib", "libpng", "lz4", "lz4-c", "zlib", "ldap", "libiconv"].iter().map(|s| s.to_string()).collect();
        conda.sort();
        let vcpkg: Vec<String> = ["fdk-aac", "mp3lame", "ngtcp2", "wolfssl"].iter().map(|s| s.to_string()).collect();
        let py: HashSet<String> = ["lz4", "ldap"].iter().map(|s| s.to_string()).collect();
        let w = |kind, n: &[&str]| want(kind, n.iter().map(|s| s.to_string()).collect(), None, None, String::new(), "", 0);
        let r = |x: &Want| resolve(x, &conda, &vcpkg, &py);
        assert_eq!(r(&w(Kind::Cmake, &["PNG"])), Some(("libpng".into(), Source::CondaForge)));
        assert_eq!(r(&w(Kind::Pkg, &["glib-2.0"])), Some(("glib".into(), Source::CondaForge)));
        assert_eq!(r(&w(Kind::Lib, &["lz4"])), Some(("lz4-c".into(), Source::CondaForge)));
        assert_eq!(r(&w(Kind::Pkg, &["fdk-aac"])), Some(("fdk-aac".into(), Source::Vcpkg)));
        assert_eq!(r(&w(Kind::Header, &["lame/lame.h"])), Some(("mp3lame".into(), Source::Vcpkg)));
        assert_eq!(r(&w(Kind::Lib, &["ngtcp2_crypto_ossl"])), Some(("ngtcp2".into(), Source::Vcpkg)));
        assert_eq!(r(&w(Kind::Lib, &["charset"])), Some(("libiconv".into(), Source::CondaForge)));
        // A Python package of the same name is not the library.
        assert_eq!(r(&w(Kind::Cmake, &["LDAP"])), None);
        // The first name the build accepts is tried everywhere first.
        assert_eq!(r(&w(Kind::Cmake, &["WolfSSL", "zlib"])), Some(("wolfssl".into(), Source::Vcpkg)));
        let named = |n: &str| resolve_name(n, &conda, &vcpkg, &|_| py.clone());
        assert_eq!((named("fdk-aac"), named("libpng@1"), named("nobody")), (Some(("fdk-aac".into(), Source::Vcpkg)), Some(("libpng".into(), Source::CondaForge)), None));
        assert_eq!(r(&w(Kind::Lib, &["nobodyhasthis"])), None);
        assert!(unix_only("alsa") && unix_only("libdrm") && unix_only("xcb-shm") && !unix_only("zlib"));
    }

    #[test]
    fn names_elsewhere() {
        for (conda, vcpkg) in [("libabseil", "abseil"), ("lz4-c", "lz4"), ("libboost-devel", "boost"), ("liblzma-devel", "liblzma"), ("libtiff", "tiff"), ("fmt", "fmt"), ("tbb-devel", "tbb"), ("libprotobuf", "protobuf"), ("opencv", "opencv")] {
            assert_eq!(vcpkg_name(conda), vcpkg, "{conda}");
        }
        let names: Vec<String> = ["libflac", "libsqlite", "winflexbison", "zlib"].iter().map(|s| s.to_string()).collect();
        assert_eq!((conda_name("FLAC", &names).as_deref(), conda_name("zlib", &names), conda_name("curl", &names)), (Some("libflac"), None, None));
        assert_eq!((conda_name("bison", &names).as_deref(), conda_name("bison", &[])), (Some("winflexbison"), None));
    }
}
