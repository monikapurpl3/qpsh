//! GNU ld's options for a clang that builds for MSVC. Such a clang links
//! with lld-link, which has other names for them, but a configure script
//! that sees MinGW (from `uname` or config.guess) passes GNU's. Options with
//! an equivalent are translated and those that mean nothing for a Windows
//! program are left out. All others stay as they are and fail, so that a
//! configure script that tries them gets the right answer.

use std::path::{Path, PathBuf};

/// Whether this is a clang (or flang) that builds for MSVC. LLVM's own and
/// conda-forge's do; MSYS2's and llvm-mingw's build for MinGW.
pub fn clang_for_msvc(path: &Path) -> bool {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let base = stem.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.' || c == '-');
    matches!(base, "clang" | "clang++" | "flang" | "flang-new") && !mingw_folder(path)
}

/// A folder of MSYS2, Cygwin, llvm-mingw and the like.
pub fn mingw_folder(path: &Path) -> bool {
    let s = path.to_string_lossy().to_ascii_lowercase();
    ["msys", "mingw", "cygwin", "ucrt64", "clang64", "clangarm64"].iter().any(|d| s.contains(d))
}

enum Is {
    /// The same option under another name.
    Flag(&'static str),
    /// Same, with a value: `--stack N` is `-stack:N`.
    Value(&'static str),
    /// Same, where the value is a file.
    File(&'static str),
    /// Nothing to do for a Windows program, without or with a value.
    Nothing,
    NothingValue,
    Entry,
    Z,
    WholeArchive(bool),
    Unknown,
}

fn meaning(name: &str) -> Is {
    // ld takes long options with one dash as well, -o... excepted.
    let n = name.strip_prefix("--").or_else(|| name.strip_prefix('-')).unwrap_or("");
    match n {
        "image-base" => Is::Value("-base:"),
        "stack" => Is::Value("-stack:"),
        "subsystem" => Is::Value("-subsystem:"),
        "out-implib" => Is::File("-implib:"),
        "Map" => Is::File("-map:"),
        "output-def" => Is::File("-output-def:"),
        "export-all-symbols" => Is::Flag("-export-all-symbols"),
        "exclude-all-symbols" => Is::Flag("-exclude-all-symbols"),
        "nxcompat" => Is::Flag("-nxcompat"),
        "disable-nxcompat" => Is::Flag("-nxcompat:no"),
        "dynamicbase" => Is::Flag("-dynamicbase"),
        "disable-dynamicbase" => Is::Flag("-dynamicbase:no"),
        "high-entropy-va" => Is::Flag("-highentropyva"),
        "disable-high-entropy-va" => Is::Flag("-highentropyva:no"),
        "tsaware" => Is::Flag("-tsaware"),
        "disable-tsaware" => Is::Flag("-tsaware:no"),
        "large-address-aware" => Is::Flag("-largeaddressaware"),
        "disable-large-address-aware" => Is::Flag("-largeaddressaware:no"),
        "gc-sections" => Is::Flag("-opt:ref"),
        "no-gc-sections" => Is::Flag("-opt:noref"),
        "allow-multiple-definition" => Is::Flag("-force:multiple"),
        "no-insert-timestamp" => Is::Flag("-Brepro"),
        "build-id" => Is::Flag("-build-id"),
        "e" | "entry" => Is::Entry,
        "z" => Is::Z,
        "whole-archive" => Is::WholeArchive(true),
        "no-whole-archive" => Is::WholeArchive(false),
        "as-needed" | "no-as-needed" | "start-group" | "end-group" | "(" | ")" | "enable-auto-import" | "enable-auto-image-base"
        | "disable-auto-image-base" | "enable-runtime-pseudo-reloc" | "enable-runtime-pseudo-reloc-v2" | "enable-stdcall-fixup"
        | "kill-at" | "pic-executable" | "no-seh" | "insert-timestamp" | "no-undefined" | "s" | "strip-all" | "S" | "strip-debug"
        | "Bstatic" | "Bdynamic" | "Bsymbolic" | "Bsymbolic-functions" | "O1" | "O2" | "sort-common" => Is::Nothing,
        "rpath" | "rpath-link" | "soname" => Is::NothingValue,
        _ => Is::Unknown,
    }
}

/// The arguments of `clang` for MSVC, or None when they can stay. `list`
/// is that compiler's variable LIB.
pub fn msvc_args(path: &Path, argv: &[String], cwd: &Path, list: impl Fn(&str) -> Option<String>) -> Option<Vec<String>> {
    let pic = |a: &str| matches!(a, "-fPIC" | "-fpic" | "-fPIE" | "-fpie");
    let interesting = |a: &String| a.starts_with("-Wl,") || a.starts_with("-l") || a == "-Xlinker" || pic(a) || a.ends_with(".def");
    if !argv[1..].iter().any(interesting) || !clang_for_msvc(path) {
        return None;
    }
    let other_target = |t: &str| !t.contains("msvc");
    if argv.iter().enumerate().any(|(i, a)| match a.strip_prefix("--target=") {
        Some(t) => other_target(t),
        None => a == "-target" && argv.get(i + 1).is_some_and(|t| other_target(t)),
    }) {
        return None;
    }
    let links = !argv.iter().any(|a| matches!(a.as_str(), "-c" | "-S" | "-E" | "-M" | "-MM" | "-fsyntax-only"));
    let mut out = vec![argv[0].clone()];
    // Options that follow one another belong together: a value can be in an
    // argument of its own (-Wl,--out-implib -Wl,x.lib).
    let mut run: Vec<&str> = Vec::new();
    let mut whole = false;
    let dirs = std::cell::OnceCell::new();
    let mut i = 1;
    while i < argv.len() {
        let a = argv[i].as_str();
        i += 1;
        if pic(a) {
            continue; // always so on Windows; clang stops at it
        }
        if !links {
            out.push(a.to_string());
            continue;
        }
        if let Some(l) = a.strip_prefix("-Wl,") {
            run.extend(l.split(','));
            continue;
        }
        if a == "-Xlinker" && i < argv.len() {
            run.push(&argv[i]);
            i += 1;
            continue;
        }
        flush(&mut run, &mut out, &mut whole);
        match a {
            "-o" | "-L" | "-I" | "-D" | "-x" | "-include" | "-isystem" | "-T" if i < argv.len() => {
                out.extend([a.to_string(), argv[i].clone()]);
                i += 1;
            }
            _ if a.starts_with("-l") => {
                let n = &a[2..];
                let found = find(dirs.get_or_init(|| library_dirs(argv, cwd, &list)), n);
                match found {
                    Some(f) if whole => option(&mut out, format!("-wholearchive:{f}")),
                    Some(f) if !f.ends_with(&format!("/{n}.lib")) => out.push(f),
                    // The C runtime has the functions of -lm; the others are
                    // gcc's own.
                    None if matches!(n, "m" | "gcc" | "gcc_s" | "gcc_eh" | "mingw32" | "mingwex") => {}
                    _ => out.push(a.to_string()),
                }
            }
            _ if a.starts_with('-') => out.push(a.to_string()),
            _ if a.ends_with(".def") => option(&mut out, format!("-def:{}", file(a))),
            _ if whole && (a.ends_with(".a") || a.ends_with(".lib")) => option(&mut out, format!("-wholearchive:{}", file(a))),
            _ => out.push(a.to_string()),
        }
    }
    flush(&mut run, &mut out, &mut whole);
    // Microsoft's linker, which some versions of clang start, doesn't write
    // the .def file (liblzma's makefile waits for it).
    let only_lld = |a: &String| a.starts_with("-output-def:") || a == "-export-all-symbols";
    if out.iter().any(only_lld) && !out.iter().any(|a| a.starts_with("-fuse-ld")) && qcore::is_file(&path.with_file_name("lld-link.exe")) {
        out.insert(1, "-fuse-ld=lld".to_string());
    }
    (out != argv).then_some(out)
}

fn option(out: &mut Vec<String>, o: String) {
    out.extend(["-Xlinker".to_string(), o]);
}

fn file(f: &str) -> String {
    qcore::posix_to_windows(f).unwrap_or_else(|| f.to_string())
}

/// Translate the linker options in `run`.
fn flush(run: &mut Vec<&str>, out: &mut Vec<String>, whole: &mut bool) {
    let mut it = std::mem::take(run).into_iter().peekable();
    while let Some(o) = it.next() {
        let (name, given) = match o.split_once('=') {
            Some((n, v)) if o.starts_with('-') => (n, Some(v)),
            _ => (o, None),
        };
        let is = meaning(name);
        let value = match is {
            Is::Value(_) | Is::File(_) | Is::NothingValue | Is::Entry | Is::Z => match given.or_else(|| it.next()) {
                Some(v) => v,
                None => {
                    option(out, o.to_string());
                    continue;
                }
            },
            _ => "",
        };
        match is {
            Is::Flag(f) => option(out, f.to_string()),
            Is::Value(f) => option(out, format!("{f}{}", value.replace(':', ","))),
            Is::File(f) => option(out, format!("{f}{}", file(value))),
            Is::Nothing | Is::NothingValue => {}
            // The linker picks these by itself, from main or WinMain.
            Is::Entry if matches!(value.trim_start_matches('_'), "mainCRTStartup" | "WinMainCRTStartup" | "DllMainCRTStartup") => {}
            Is::Entry => option(out, format!("-entry:{value}")),
            Is::Z if matches!(value, "now" | "relro" | "defs" | "noexecstack" | "lazy") => {}
            Is::Z if value == "muldefs" => option(out, "-force:multiple".to_string()),
            Is::Z => out.push(format!("-Wl,-z,{value}")),
            Is::WholeArchive(on) => *whole = on,
            Is::Unknown => option(out, o.to_string()),
        }
    }
}

/// The folders of -L, then those in LIB.
pub fn library_dirs(argv: &[String], cwd: &Path, list: &impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let dir = |d: &str| cwd.join(file(d));
    let mut dirs: Vec<PathBuf> = Vec::new();
    for (i, a) in argv.iter().enumerate() {
        match a.strip_prefix("-L") {
            Some("") => dirs.extend(argv.get(i + 1).map(|d| dir(d))),
            Some(d) => dirs.push(dir(d)),
            None => {}
        }
    }
    dirs.extend(super::lookup::split_path_list(&list("LIB").unwrap_or_default()).into_iter().map(PathBuf::from));
    dirs
}

/// The file `-lNAME` stands for: MSVC's names first, then gcc's.
pub fn find(dirs: &[PathBuf], n: &str) -> Option<String> {
    let names = [format!("{n}.lib"), format!("lib{n}.lib"), format!("lib{n}.dll.a"), format!("lib{n}.a")];
    dirs.iter().find_map(|d| names.iter().map(|f| d.join(f)).find(|p| qcore::is_file(p))).map(|p| qcore::display_path(&p))
}

/// The arguments of GNU `windres` when a makefile hands it the dependency
/// options of the compiler for its preprocessor, which is gcc: those of cl,
/// clang-cl and Intel's compilers as gcc spells them (FFmpeg with `--cc=cl`).
pub fn windres_args(path: &Path, argv: &[String]) -> Option<Vec<String>> {
    const FLAG: &str = "--preprocessor-arg";
    let windres = path.file_stem().is_some_and(|s| s.to_string_lossy().to_ascii_lowercase().ends_with("windres"));
    if !windres || !argv.iter().any(|a| a.starts_with(FLAG)) {
        return None;
    }
    // None: gcc has nothing like it.
    let gcc = |a: &str| match a {
        "-showIncludes" | "/showIncludes" => None,
        _ => Some(["MMD", "MD", "MF", "MT"].iter().find_map(|o| a.strip_prefix("-Q")?.strip_prefix(o).map(|v| format!("-{o}{v}"))).unwrap_or(a.to_string())),
    };
    let mut out: Vec<String> = Vec::with_capacity(argv.len());
    let mut args = argv.iter();
    while let Some(a) = args.next() {
        if a == FLAG {
            if let Some(v) = args.next().and_then(|v| gcc(v)) {
                out.extend([a.clone(), v]);
            }
        } else if let Some(v) = a.strip_prefix(FLAG).and_then(|v| v.strip_prefix('=')) {
            out.extend(gcc(v).map(|v| format!("{FLAG}={v}")));
        } else {
            out.push(a.clone());
        }
    }
    Some(out)
}

/// `ld` where that is LLVM's ld.lld: for Windows programs, as every `ld` here.
/// Without `-m` it makes Linux ones, and its `--help`, in which libtool looks
/// for what the linker can do, is about those. And LLVM's windres takes the
/// headers of MinGW unless it's told to take Microsoft's.
pub fn llvm_args(path: &Path, argv: &[String]) -> Option<Vec<String>> {
    if crate::envimport::own_windres(path) {
        // GNU's name for 64-bit Windows, which LLVM takes for MinGW.
        const GNU: &str = "pe-x86-64";
        const TARGET: &str = "x86_64-pc-windows-msvc";
        let mut out = argv.to_vec();
        let mut has = false;
        for i in 1..out.len() {
            let own = out[i].starts_with("-F") || out[i].starts_with("--target");
            if own && out[i].ends_with(GNU) || matches!(&out[i - 1][..], "-F" | "--target") && out[i] == GNU {
                out[i] = out[i].replace(GNU, TARGET);
            }
            has |= own || out[i] == "--version" || out[i] == "--help";
        }
        if !has {
            out.splice(1..1, ["-F".to_string(), TARGET.to_string()]);
        }
        return Some(out);
    }
    let name = argv.first()?.rsplit(['/', '\\']).next()?;
    if !matches!(name, "ld" | "ld.exe") || !path.file_stem()?.eq_ignore_ascii_case("ld.lld") || argv[1..].iter().any(|a| a.starts_with("-m")) {
        return None;
    }
    let mut out = argv.to_vec();
    out.splice(1..1, ["-m".to_string(), "i386pep".to_string()]);
    Some(out)
}

/// `-mno-cygwin` asked the gcc of old Cygwin for a plain Windows program.
/// That is what every compiler here makes, but gcc and clang of today stop
/// at the option, which some configure scripts (Xvid's) still pass.
pub fn without_cygwin(path: &Path, argv: &[String]) -> Option<Vec<String>> {
    let old = |a: &String| a == "-mno-cygwin";
    let stem = path.file_stem()?.to_string_lossy().to_ascii_lowercase();
    let compiler = ["gcc", "g++", "cc", "c++", "clang", "clang++", "cpp", "gfortran"].iter().any(|c| stem == *c || stem.ends_with(&format!("-{c}")));
    (argv.iter().any(old) && compiler).then(|| argv.iter().filter(|a| !old(a)).cloned().collect())
}

/// `-c -o a.o` for Microsoft's compiler, which make's own rules use: with
/// `-c` it would leave the object under another name.
pub fn cl_args(path: &Path, argv: &[String]) -> Option<Vec<String>> {
    let at = argv.iter().position(|a| a == "-o").filter(|i| i + 1 < argv.len())?;
    if !argv.iter().any(|a| a == "-c") || !path.file_stem()?.eq_ignore_ascii_case("cl") {
        return None;
    }
    let mut out = argv.to_vec();
    let name = out.remove(at + 1);
    out[at] = format!("-Fo{}", crate::shell::lookup::convert_arg(&name).unwrap_or(name));
    Some(out)
}

/// libtool takes every compiler whose name starts with `cl` for Microsoft's,
/// clang too, and has it link a DLL with cl's options: `-Fe <dll>` and a file
/// with `-link -EXPORT:<name>` for each function. What a makefile gives with
/// -Wl or -Xlinker comes without it.
pub fn libtool_args(path: &Path, argv: &[String], cwd: &Path) -> Option<Vec<String>> {
    if !argv.iter().any(|a| a.starts_with("-Fe")) || !clang_for_msvc(path) {
        return None;
    }
    let mut out = Vec::new();
    let mut linker = |o: &str| out.extend(["-Xlinker".to_string(), o.to_string()]);
    let mut rest = argv.iter();
    let mut plain = Vec::new();
    while let Some(a) = rest.next() {
        let list = a.strip_prefix('@').filter(|f| f.ends_with(".exp") || f.ends_with(".expsym")).and_then(|f| std::fs::read_to_string(cwd.join(f)).ok());
        if let Some(l) = list {
            for o in l.split_whitespace().filter(|o| *o != "-link") {
                if o.ends_with(".def") { linker(&format!("-DEF:{}", o.replace('\\', "/"))) } else { linker(o) }
            }
        } else if let Some(f) = a.strip_prefix("-Fe") {
            plain.push("-o".to_string());
            plain.extend(if f.is_empty() { rest.next().cloned() } else { Some(f.to_string()) });
        } else if a.starts_with("--") {
            let (name, value) = a.split_once('=').map_or((a.as_str(), None), |(n, v)| (n, Some(v)));
            match meaning(name) {
                Is::Unknown => plain.push(a.clone()),
                Is::Value(_) | Is::File(_) | Is::NothingValue | Is::Entry | Is::Z if value.is_none() => {
                    linker(a);
                    if let Some(v) = rest.next() {
                        linker(v);
                    }
                }
                _ => linker(a),
            }
        } else {
            plain.push(a.clone());
        }
    }
    plain.extend(out);
    Some(plain)
}

/// Microsoft's C++ headers are written for C++14 and later, and cl has no
/// older mode. A clang that uses them stops there at a project's -std=c++11.
pub fn newer_cxx(path: &Path, argv: &[String]) -> Option<Vec<String>> {
    let old = |a: &String| matches!(a.as_str(), "-std=c++11" | "-std=c++0x" | "-std=gnu++11" | "-std=gnu++0x");
    let elsewhere = |a: &String| a == "-target" || a.starts_with("--target=") && !a.ends_with("msvc");
    if !argv.iter().any(old) || argv.iter().any(elsewhere) || !clang_for_msvc(path) {
        return None;
    }
    Some(argv.iter().map(|a| if old(a) { a[..a.len() - 2].to_string() + "14" } else { a.clone() }).collect())
}

/// The C runtime of the libraries that organic built from source: the DLL,
/// as everything it installs. cl and clang take the static one when nothing
/// is said, and a program can't have both. `lib` is $LIB, which has the
/// folder of those libraries in a project that uses any.
pub fn runtime_args(path: &Path, argv: &[String], lib: impl Fn() -> Option<String>) -> Option<Vec<String>> {
    let stem = path.file_stem()?.to_string_lossy().to_ascii_lowercase();
    let cl = matches!(stem.as_str(), "cl" | "clang-cl" | "icx" | "icx-cl");
    let clang = matches!(stem.as_str(), "clang" | "clang++");
    if !cl && !clang || argv.len() < 2 || !lib()?.split(';').any(|p| p.contains("organic") && p.replace('\\', "/").trim_end_matches('/').ends_with("/source/lib")) {
        return None;
    }
    let said = |a: &String| match a.strip_prefix(['-', '/']) {
        Some(o) if cl => matches!(o, "MD" | "MDd" | "MT" | "MTd" | "LD" | "LDd"),
        Some(o) => o.starts_with("fms-runtime-lib") || o == "static" || o == "target" || o.starts_with("-target=") && !o.ends_with("msvc") || o == "cc1",
        None => false,
    };
    if argv.iter().any(said) || clang && mingw_folder(path) {
        return None;
    }
    let mut out = argv.to_vec();
    out.insert(1, if cl { "-MD" } else { "-fms-runtime-lib=dll" }.to_string());
    Some(out)
}

/// Clang's own functions, for what it links with MSVC's libraries: 128-bit
/// division and `__builtin_cpu_supports` are undefined without them. Its
/// driver leaves them out there; Intel's knows their folder, and its own
/// library has only some (`__divti3`, not `__umodti3`). As a default
/// library, the linker takes only what nothing else has.
/// `root` is $CMPLR_ROOT, set by oneAPI's environment.
///
/// `clang` also gets the system libraries that gcc for Windows always links
/// with, which makefiles written for it don't name.
pub fn builtins_args(path: &Path, argv: &[String], root: impl Fn() -> Option<String>) -> Option<Vec<String>> {
    let stem = path.file_stem()?.to_string_lossy().to_ascii_lowercase();
    let llvm = matches!(stem.as_str(), "clang" | "clang++" | "clang-cl");
    let cl = matches!(stem.as_str(), "icx" | "icx-cl" | "clang-cl");
    let linker = matches!(stem.as_str(), "link" | "lld-link");
    if !cl && !linker && !llvm && !matches!(stem.as_str(), "icpx" | "icx-cc") {
        return None;
    }
    // Only to link: a file is given and no option stops before that.
    let opt = |a: &str| a.strip_prefix('-').or_else(|| a.strip_prefix('/').filter(|_| cl || linker)).map(|o| o.to_string());
    let stops = |a: &String| opt(a).is_some_and(|o| matches!(o.as_str(), "c" | "E" | "EP" | "P" | "S" | "M" | "MM" | "Zs" | "fsyntax-only" | "LN" | "lib" | "dump" | "cc1" | "cc1as" | "m32") || o.starts_with("-target=") && !o.ends_with("msvc"));
    let header = |a: &String| a.ends_with("-header") || a.ends_with(".h") || a.ends_with(".hpp");
    let input = |a: &String| a.starts_with('@') || opt(a).is_none();
    if argv.len() < 2 || argv[1..].iter().any(|a| stops(a) || header(a) || a == "-target") || !argv[1..].iter().any(input) {
        return None;
    }
    let root = if llvm { path.parent()?.parent()?.to_path_buf() } else { PathBuf::from(root()?) };
    if llvm && mingw_folder(path) {
        return None;
    }
    let lib = std::fs::read_dir(root.join(r"lib\clang")).ok().into_iter().flatten().flatten().find_map(|e| {
        let f = e.path().join(r"lib\windows\clang_rt.builtins-x86_64.lib");
        qcore::is_file(&f).then(|| format!("-defaultlib:{}", f.display()))
    });
    let system = if matches!(stem.as_str(), "clang" | "clang++") { &["user32", "advapi32", "shell32"][..] } else { &[] };
    let libs: Vec<String> = lib.into_iter().chain(system.iter().map(|l| format!("-defaultlib:{l}"))).collect();
    if libs.is_empty() {
        return None;
    }
    let mut out = argv.to_vec();
    if cl && !argv.iter().any(|a| opt(a).is_some_and(|o| o.eq_ignore_ascii_case("link"))) {
        out.push("-link".into());
    }
    for l in libs {
        if !cl && !linker {
            out.push("-Xlinker".into());
        }
        out.push(l);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_for_llvm() {
        let run = |exe: &str, s: &str| llvm_args(Path::new(exe), &s.split(' ').map(|a| a.to_string()).collect::<Vec<_>>()).map(|v| v.join(" "));
        let lld = "C:/LLVM/bin/ld.lld.exe";
        assert_eq!(run(lld, "ld --help").unwrap(), "ld -m i386pep --help");
        assert_eq!(run(lld, "/usr/bin/ld -v").unwrap(), "/usr/bin/ld -m i386pep -v");
        // Who says what to make, or calls it by its own name, gets that.
        assert_eq!(run(lld, "ld -m elf_x86_64 x.o"), None);
        assert_eq!(run(lld, "ld.lld x.o"), None);
        assert_eq!(run("C:/mingw64/bin/ld.exe", "ld -v"), None);
        let windres = "C:/Users/x/AppData/Local/qpsh/windres-0123abcd/windres.exe";
        assert_eq!(run(windres, "windres -i a.rc -o a.o").unwrap(), "windres -F x86_64-pc-windows-msvc -i a.rc -o a.o");
        assert_eq!(run(windres, "windres --target=pe-x86-64 a.rc a.o").unwrap(), "windres --target=x86_64-pc-windows-msvc a.rc a.o");
        assert_eq!(run(windres, "windres -F pe-x86-64 a.rc a.o").unwrap(), "windres -F x86_64-pc-windows-msvc a.rc a.o");
        assert_eq!(run(windres, "windres --target=pe-i386 a.rc a.o").unwrap(), "windres --target=pe-i386 a.rc a.o");
        assert_eq!(run(windres, "windres --version").unwrap(), "windres --version");
        assert_eq!(run("C:/mingw64/bin/windres.exe", "windres -i a.rc -o a.o"), None);
    }

    #[test]
    fn options_for_clang() {
        let dir = std::env::temp_dir().join(format!("qpsh-libtool-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.dll.exp"), "-link -EXPORT:f\n-link -EXPORT:v,DATA\n").unwrap();
        std::fs::write(dir.join("b.dll.exp"), ".libs\\b.dll.def\n").unwrap();
        std::fs::write(dir.join("c.expsym"), "-EXPORT:g\n").unwrap();
        let split = |s: &str| s.split(' ').map(|a| a.to_string()).collect::<Vec<_>>();
        let run = |exe: &str, s: &str| {
            let argv = split(s);
            libtool_args(Path::new(exe), &argv, &dir).or_else(|| newer_cxx(Path::new(exe), &argv)).map(|v| v.join(" "))
        };
        let clang = "C:/LLVM/bin/clang.exe";
        assert_eq!(run(clang, "clang -Fe.libs/a.dll x.o @a.dll.exp -Wl,-DLL").unwrap(), "clang -o .libs/a.dll x.o -Wl,-DLL -Xlinker -EXPORT:f -Xlinker -EXPORT:v,DATA");
        assert_eq!(run(clang, "clang -Fe b.dll x.o @b.dll.exp --output-def b.def.in --export-all-symbols --target=x").unwrap(), "clang -o b.dll x.o --target=x -Xlinker -DEF:.libs/b.dll.def -Xlinker --output-def -Xlinker b.def.in -Xlinker --export-all-symbols");
        assert_eq!(run(clang, "clang -Fec.dll x.o @c.expsym").unwrap(), "clang -o c.dll x.o -Xlinker -EXPORT:g");
        assert_eq!(run("C:/msys64/clang64/bin/clang.exe", "clang -Fea.dll x.o"), None);
        assert_eq!(run("C:/VS/cl.exe", "cl -Fea.dll x.obj @a.dll.exp"), None);
        assert_eq!(run("C:/LLVM/bin/clang++.exe", "clang++ -std=gnu++11 -c a.cc").unwrap(), "clang++ -std=gnu++14 -c a.cc");
        assert_eq!(run(clang, "clang -std=c++0x -c a.cc").unwrap(), "clang -std=c++14 -c a.cc");
        assert_eq!(run(clang, "clang -std=c++17 -c a.cc"), None);
        assert_eq!(run(clang, "clang --target=x86_64-w64-mingw32 -std=c++11 -c a.cc"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn intel() {
        let dir = std::env::temp_dir().join(format!("qpsh-icx-{}", std::process::id()));
        let lib = dir.join(r"lib\clang\23\lib\windows");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(lib.join("clang_rt.builtins-x86_64.lib"), "").unwrap();
        let run = |exe: &str, s: &str| {
            let argv: Vec<String> = format!("x {s}").split(' ').map(|a| a.to_string()).collect();
            builtins_args(Path::new(exe), &argv, || Some(dir.display().to_string())).map(|v| v[1..].join(" ").replace(&lib.display().to_string(), "D"))
        };
        let l = r"-defaultlib:D\clang_rt.builtins-x86_64.lib";
        assert_eq!(run("C:/i/icx.exe", "-nologo a.obj -Fea.exe"), Some(format!("-nologo a.obj -Fea.exe -link {l}")));
        assert_eq!(run("C:/i/icx.exe", "a.c -link -debug"), Some(format!("a.c -link -debug {l}")));
        let clang = dir.join(r"bin\clang.exe").display().to_string();
        assert_eq!(run(&clang, "a.o -o a.exe"), Some(format!("a.o -o a.exe -Xlinker {l} -Xlinker -defaultlib:user32 -Xlinker -defaultlib:advapi32 -Xlinker -defaultlib:shell32")));
        assert_eq!(run(&clang.replace("clang.exe", "clang-cl.exe"), "a.obj -Fea.exe"), Some(format!("a.obj -Fea.exe -link {l}")));
        for no in ["-c a.c", "-x c-header a.h", "--target=x86_64-w64-mingw32 a.o", "-target x86_64-w64-mingw32 a.o", "--version", "-m32 a.o"] {
            assert_eq!(run(&clang, no), None, "{no}");
        }
        assert_eq!(run("C:/i/icpx.exe", "a.o -o a.exe"), Some(format!("a.o -o a.exe -Xlinker {l}")));
        assert_eq!(run("C:/i/link.exe", "a.obj -out:a.exe"), Some(format!("a.obj -out:a.exe {l}")));
        for a in ["-c a.c", "--version", "-E a.c", "-Zs a.c"] {
            assert_eq!(run("C:/i/icx.exe", a), None);
        }
        assert_eq!(run("C:/i/cl.exe", "a.obj"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn runtime() {
        let run = |exe: &str, args: &str, p: &str| runtime_args(Path::new(exe), &format!("x {args}").split(' ').map(String::from).collect::<Vec<_>>(), || Some(p.to_string())).map(|v| v[1..].join(" "));
        let p = r"C:\p\.organic\source\lib;C:\p\.organic\env\Library\lib";
        assert_eq!(run("C:/v/cl.exe", "-c a.c", p).as_deref(), Some("-MD -c a.c"));
        assert_eq!(run("C:/v/clang.exe", "-c a.c", p).as_deref(), Some("-fms-runtime-lib=dll -c a.c"));
        assert_eq!(run("C:/v/cl.exe", "-c -MTd a.c", p), None);
        assert_eq!(run("C:/v/cl.exe", "-c a.c", r"C:\p\.organic\env\Library\lib"), None);
        assert_eq!(run("C:/v/clang.exe", "--target=x86_64-w64-mingw32 a.c", p), None);
        assert_eq!(run("C:/msys64/clang64/bin/clang.exe", "a.c", p), None);
        assert_eq!(run("C:/v/gcc.exe", "a.c", p), None);
    }

    #[test]
    fn cygwin() {
        let run = |exe: &str| without_cygwin(Path::new(exe), &["x", "-O2", "-mno-cygwin", "a.c"].map(String::from)).map(|v| v.join(" "));
        assert_eq!(run("C:/m/bin/x86_64-w64-mingw32-gcc.exe").as_deref(), Some("x -O2 a.c"));
        assert_eq!(run("C:/l/clang.exe").as_deref(), Some("x -O2 a.c"));
        assert_eq!(run("C:/l/echo.exe"), None);
    }

    #[test]
    fn cl_objects() {
        let run = |s: &str| cl_args(Path::new("C:/x/cl.exe"), &s.split(' ').map(|a| a.to_string()).collect::<Vec<_>>()).map(|v| v.join(" "));
        assert_eq!(run("cl -O2 -c -o a.o a.c").as_deref(), Some("cl -O2 -c -Foa.o a.c"));
        assert_eq!(run("cl a.c -o a.exe"), None);
        assert_eq!(run("cl -c a.c"), None);
    }

    #[test]
    fn windres() {
        let run = |s: &str| windres_args(Path::new("C:/x/bin/x86_64-w64-mingw32-windres.exe"), &s.split(' ').map(|a| a.to_string()).collect::<Vec<_>>()).map(|v| v.join(" "));
        assert_eq!(run("windres -I. --preprocessor-arg -showIncludes -o a.o a.rc").as_deref(), Some("windres -I. -o a.o a.rc"));
        assert_eq!(run("windres --preprocessor-arg -QMMD --preprocessor-arg -QMFa.d --preprocessor-arg=-QMTa.o a.rc").as_deref(), Some("windres --preprocessor-arg -MMD --preprocessor-arg -MFa.d --preprocessor-arg=-MTa.o a.rc"));
        assert_eq!(run("windres --preprocessor-arg -MMD a.rc").as_deref(), Some("windres --preprocessor-arg -MMD a.rc"));
        assert_eq!(run("windres a.rc"), None);
    }

    fn run(exe: &str, args: &str) -> String {
        let argv: Vec<String> = format!("clang {args}").split(' ').map(|s| s.to_string()).collect();
        msvc_args(Path::new(exe), &argv, Path::new("C:/none"), |_| None).map_or("same".to_string(), |v| v[1..].join(" "))
    }

    #[test]
    fn options() {
        let c = "C:/Program Files/LLVM/bin/clang.exe";
        for (args, want) in [
            // FFmpeg's
            ("-Wl,--nxcompat,--dynamicbase -Wl,--high-entropy-va x.o", "-Xlinker -nxcompat -Xlinker -dynamicbase -Xlinker -highentropyva x.o"),
            ("-Wl,--pic-executable,-e,mainCRTStartup -Wl,--image-base,0x140000000 -o a.exe x.o", "-Xlinker -base:0x140000000 -o a.exe x.o"),
            ("-shared -Wl,--out-implib,/c/x/liba.dll.a -Wl,--disable-auto-image-base a.def", "-shared -Xlinker -implib:C:/x/liba.dll.a -Xlinker -def:a.def"),
            ("-Wl,--as-needed -Wl,-z,noexecstack -Wl,-rpath-link=:libx x.o", "x.o"),
            // libtool's
            ("-shared a.o -o a.dll -Wl,--enable-auto-image-base -Xlinker --out-implib -Xlinker a.dll.a", "-shared a.o -o a.dll -Xlinker -implib:a.dll.a"),
            ("-Wl,--whole-archive ./a.a b.lib -Wl,--no-whole-archive c.a", "-Xlinker -wholearchive:./a.a -Xlinker -wholearchive:b.lib c.a"),
            ("-Wl,--out-implib -Wl,x.lib a.o", "-Xlinker -implib:x.lib a.o"),
            ("-Wl,--subsystem,windows:6.0 -Wl,--entry=start a.o", "-Xlinker -subsystem:windows,6.0 -Xlinker -entry:start a.o"),
            // What there's no equivalent for must go on failing.
            ("-Wl,--version-script,x.map a.o", "-Xlinker --version-script -Xlinker x.map a.o"),
            ("-Wl,-z,wxneeded a.o", "same"),
            // lld-link's own
            ("-Wl,-dll -Wl,-implib:x.lib a.o", "-Xlinker -dll -Xlinker -implib:x.lib a.o"),
            ("-fPIC -Wall -c a.c", "-Wall -c a.c"),
            ("-c -Wl,--as-needed a.c", "same"),
            ("a.o -lm -lws2_32", "a.o -lws2_32"),
            ("a.o -o x.def", "same"),
            ("a.o -Wall", "same"),
            ("--target=x86_64-w64-mingw32 -fPIC -lm a.c", "same"),
            ("-target x86_64-pc-windows-msvc -lm a.c", "-target x86_64-pc-windows-msvc a.c"),
        ] {
            assert_eq!(run(c, args), want, "{args}");
        }
        for (exe, yes) in [("C:/x/clang++.exe", true), ("C:/x/clang-21.exe", true), ("C:/x/clang-cl.exe", false), ("C:/x/clang-tidy.exe", false), ("C:/x/gcc.exe", false), ("C:/msys64/clang64/bin/clang.exe", false), ("C:/x/flang-new.exe", true)] {
            assert_eq!(clang_for_msvc(Path::new(exe)), yes, "{exe}");
        }
    }

    #[test]
    fn libraries() {
        let dir = std::env::temp_dir().join(format!("qpsh-gnuld-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        for f in ["a.lib", "liba.a", "libb.a", "libm.a"] {
            std::fs::write(dir.join("lib").join(f), "").unwrap();
        }
        let d = qcore::display_path(&dir.join("lib"));
        let argv: Vec<String> = "clang x.o -L lib -la -lb -lnone -lm -Wl,--whole-archive -la".split(' ').map(|s| s.to_string()).collect();
        let v = msvc_args(Path::new("C:/x/clang.exe"), &argv, &dir, |_| None).unwrap();
        // An option that only LLVM's linker has.
        std::fs::write(dir.join("lld-link.exe"), "").unwrap();
        let def = |more: &str| run(&qcore::display_path(&dir.join("clang.exe")), &format!("a.o -Wl,--output-def,a.def{more}"));
        assert_eq!(def(""), "-fuse-ld=lld a.o -Xlinker -output-def:a.def");
        assert_eq!(def(" -fuse-ld=link"), "a.o -Xlinker -output-def:a.def -fuse-ld=link");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(v.join(" "), format!("clang x.o -L lib -la {d}/libb.a -lnone {d}/libm.a -Xlinker -wholearchive:{d}/a.lib"));
    }
}
