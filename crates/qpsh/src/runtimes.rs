//! Why a linker may have failed: an object file or static library says inside
//! for which C runtime it was made, or that gcc made it. One that doesn't go
//! with the program is named, with what gives a fitting one.

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Made {
    /// For the C runtime as a DLL (`cl -MD`).
    Dll,
    /// With the C runtime in the program (`cl -MT`, which is also without an option).
    Static,
    /// By gcc.
    Gnu,
}

/// `/DEFAULTLIB:"MSVCRT"` from cl, `/DEFAULTLIB:libcmt.lib` from clang and
/// `RuntimeLibrary=MT_StaticRelease` in C++. None for a DLL's import library, and
/// for one with parts of both kinds.
fn made(data: &[u8]) -> Option<Made> {
    let (mut dll, mut fixed) = (false, false);
    for key in [&b"DEFAULTLIB:"[..], b"RuntimeLibrary="] {
        let mut at = 0;
        while let Some(i) = find(&data[at..], key) {
            at += i + key.len();
            let word: String = data[at..].iter().take(8).map(|b| b.to_ascii_lowercase() as char).filter(|c| *c != '"').collect();
            dll |= word.starts_with("msvcrt") || word.starts_with("md");
            fixed |= word.starts_with("libcmt") || word.starts_with("mt");
        }
    }
    match (dll, fixed) {
        (true, false) => Some(Made::Dll),
        (false, true) => Some(Made::Static),
        (false, false) if find(data, b"GCC: (").is_some() => Some(Made::Gnu),
        _ => None,
    }
}

fn find(data: &[u8], what: &[u8]) -> Option<usize> {
    let mut at = 0;
    while let Some(i) = data[at..].iter().position(|b| *b == what[0]) {
        at += i;
        if data[at..].starts_with(what) {
            return Some(at);
        }
        at += 1;
    }
    None
}

fn made_file(p: &Path) -> Option<Made> {
    // (Not the huge ones: this is for a hint.)
    std::fs::metadata(p).ok().filter(|m| m.is_file() && m.len() < 64 << 20)?;
    made(&std::fs::read(p).ok()?)
}

/// The words of `@file`, which long commands are in.
fn words_of(t: &str) -> Vec<String> {
    let (mut out, mut word, mut quoted) = (Vec::new(), String::new(), false);
    for c in t.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
            }
            c => word.push(c),
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

/// For a build tool: the command that lists what it would still do, without
/// doing it, and the folder for that.
pub fn dry_run(path: &Path, argv: &[String], cwd: &Path) -> Option<(Vec<String>, PathBuf)> {
    let tool = path.file_stem()?.to_string_lossy().to_ascii_lowercase();
    let after = |o: &str| argv.iter().position(|a| a == o).and_then(|i| argv.get(i + 1)).map(|d| qcore::resolve(cwd, d));
    let with = |more: &[&str]| argv.iter().cloned().chain(more.iter().map(|m| m.to_string())).collect::<Vec<_>>();
    let ninja = |dir: PathBuf| {
        // (A list of a huge project would take longer than the hint is worth.)
        std::fs::metadata(dir.join("build.ninja")).ok().filter(|m| m.len() < 32 << 20)?;
        Some((["ninja", "-n", "-v"].map(String::from).to_vec(), dir))
    };
    match tool.as_str() {
        "ninja" if !argv.iter().any(|a| a.starts_with("-t") || a == "-n") => ninja(after("-C").unwrap_or(cwd.to_path_buf())),
        "meson" if argv.get(1).is_some_and(|a| a == "compile") => ninja(after("-C").unwrap_or(cwd.to_path_buf())),
        "cmake" => {
            let dir = after("--build")?;
            ninja(dir.clone()).or_else(|| {
                let cache = std::fs::read_to_string(dir.join("CMakeCache.txt")).ok()?;
                cache.contains("CMAKE_GENERATOR:INTERNAL=NMake").then(|| (["nmake", "-nologo", "-n"].map(String::from).to_vec(), dir))
            })
        }
        "nmake" | "jom" => Some((with(&["-n"]), cwd.to_path_buf())),
        // Another GNU make than ours.
        "make" | "gmake" | "mingw32-make" => Some((with(&["-n"]), cwd.to_path_buf())),
        _ => None,
    }
}

/// The commands in a line of a dry run: `[3/7] cmd.exe /C "cd . && link.exe ..."`.
pub fn commands(line: &str) -> Vec<Vec<String>> {
    let mut l = line.trim();
    if let Some((n, rest)) = l.strip_prefix('[').and_then(|r| r.split_once("] ")) {
        if n.bytes().all(|b| b.is_ascii_digit() || b == b'/') {
            l = rest;
        }
    }
    if let Some(i) = l.find(" /C \"").filter(|i| l[..*i].trim_matches('"').to_ascii_lowercase().ends_with("cmd.exe")) {
        l = l[i + 5..].trim_end().trim_end_matches('"');
    }
    l.split(" && ").map(|c| {
        let w = words_of(c);
        // cmake -E vs_link_exe ... -- link.exe ...
        match w.iter().position(|a| a == "--") {
            Some(i) => w[i + 1..].to_vec(),
            None => w,
        }
    }).filter(|c| !c.is_empty()).collect()
}

/// What to say after this command, a linker's or a compiler's, has failed.
/// `lib`: $LIB.
pub fn hint(argv: &[String], cwd: &Path, lib: &str) -> Option<String> {
    let name = |a: &String| a.rsplit(['/', '\\']).next().unwrap_or(a).to_ascii_lowercase().trim_end_matches(".exe").to_string();
    // (Also behind ccache and the like.)
    let at = argv.iter().take(2).position(|a| matches!(name(a).as_str(), "cl" | "link" | "lld-link" | "clang-cl" | "clang" | "clang++" | "icx" | "icx-cl" | "gcc" | "g++" | "cc" | "c++" | "ld") || name(a).ends_with("-gcc") || name(a).ends_with("-g++"))?;
    let tool = name(&argv[at]);
    let gnu = tool.ends_with("gcc") || tool.ends_with("g++") || tool == "ld";
    let mut args = Vec::new();
    for a in &argv[at + 1..] {
        match a.strip_prefix('@') {
            Some(f) => args.extend(words_of(&crate::shell::exec::decode_script(std::fs::read(qcore::resolve(cwd, f)).ok()?))),
            None => args.push(a.clone()),
        }
    }
    if args.iter().any(|a| matches!(a.as_str(), "-c" | "/c" | "-E" | "-S" | "-P" | "/P" | "-EP" | "/EP" | "--version" | "-v")) {
        return None;
    }
    let low = |a: &str| a.to_ascii_lowercase();
    let ends = |a: &str, all: &[&str]| all.iter().any(|e| low(a).ends_with(e));
    let mut dirs: Vec<PathBuf> = vec![cwd.to_path_buf()];
    let (mut objects, mut libs, mut sources) = (Vec::new(), Vec::new(), false);
    for (i, a) in args.iter().enumerate() {
        let l = low(a);
        if let Some(d) = l.strip_prefix(['-', '/']).and_then(|o| o.strip_prefix("libpath:")).map(|d| &a[a.len() - d.len()..]).or_else(|| a.strip_prefix("-L")) {
            dirs.push(qcore::resolve(cwd, if d.is_empty() { args.get(i + 1)? } else { d }));
        } else if let Some(n) = a.strip_prefix("-l").filter(|n| !n.is_empty() && !n.contains(':')) {
            libs.push(n.to_string());
        } else if a.starts_with('-') || a.starts_with('/') && !a[1..].contains('/') {
        } else if ends(a, &[".obj", ".o"]) {
            objects.push(a.clone());
        } else if ends(a, &[".lib", ".a"]) {
            libs.push(a.clone());
        } else if ends(a, &[".c", ".cc", ".cpp", ".cxx"]) {
            sources = true;
        }
    }
    dirs.extend(lib.split(';').filter(|d| !d.trim().is_empty()).map(PathBuf::from));
    // Not the compiler's own libraries and Windows'.
    dirs.retain(|d| !["\\windows kits\\", "\\vc\\tools\\msvc\\", "\\vc\\auxiliary\\"].iter().any(|s| low(&d.to_string_lossy()).replace('/', "\\").contains(s)));
    let locate = |n: &String| {
        let names = if ends(n, &[".lib", ".a"]) { vec![n.clone()] } else { [format!("lib{n}.a"), format!("{n}.lib"), format!("lib{n}.lib")].to_vec() };
        dirs.iter().flat_map(|d| names.iter().map(move |n| qcore::resolve(d, n))).find(|p| p.is_file())
    };
    let mut libs: Vec<PathBuf> = libs.iter().filter_map(locate).collect();
    libs.sort();
    libs.dedup();
    let ours = |p: &PathBuf| !p.to_string_lossy().contains(".organic") && p.starts_with(cwd);
    let program = if gnu {
        Made::Gnu
    } else if let Some(m) = objects.iter().take(20).find_map(|o| made_file(&qcore::resolve(cwd, o))) {
        m
    } else if sources {
        let dll = |a: &String| matches!(a.as_str(), "-MD" | "/MD" | "-MDd" | "/MDd" | "-D_DLL" | "-fms-runtime-lib=dll" | "--dependent-lib=msvcrt");
        if args.iter().any(dll) { Made::Dll } else { Made::Static }
    } else {
        libs.iter().filter(|p| ours(p)).find_map(|p| made_file(p))?
    };
    let other = libs.iter().take(200).filter_map(|p| Some((p, made_file(p)?))).find(|(_, m)| *m != program)?;
    Some(text(program, other.1, other.0))
}

fn text(program: Made, other: Made, lib: &Path) -> String {
    let file = lib.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let from = organic::owner(lib);
    let is = match (other, program) {
        (Made::Gnu, _) => format!("{file} was made with gcc, and this program isn't"),
        (_, Made::Gnu) => format!("{file} was made with Microsoft's compiler, and gcc can't link all of that"),
        (Made::Dll, _) => format!("{file} is for programs that use the C runtime as a DLL (cl -MD), and this one has it built in (-MT)"),
        (Made::Static, _) => format!("{file} is for programs that have the C runtime built in (cl -MT), and this one uses it as a DLL (-MD)"),
    };
    let then = match (other, program, from) {
        (Made::Gnu, _, Some(n)) => format!("`organic add {n}` with CC=cl gets one for this compiler"),
        (_, Made::Gnu, Some(n)) => format!("`organic add {n}` with CC=gcc gets one for gcc"),
        (_, _, Some(n)) => format!("`organic add --vcpkg {n}` builds it here as a DLL, which goes with both"),
        (Made::Dll | Made::Static, Made::Dll | Made::Static, None) => "build both with the same option".into(),
        _ => "build both with the same compiler".into(),
    };
    format!("{is}: {then}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_library_says() {
        assert_eq!(made(b"!<arch>\n..   /DEFAULTLIB:\"MSVCRT\" /DEFAULTLIB:\"OLDNAMES\" "), Some(Made::Dll));
        assert_eq!(made(b"x /DEFAULTLIB:libcmt.lib /DEFAULTLIB:oldnames.lib "), Some(Made::Static));
        assert_eq!(made(b"/FAILIFMISMATCH:\"RuntimeLibrary=MT_StaticRelease\""), Some(Made::Static));
        assert_eq!(made(b"/FAILIFMISMATCH:\"RuntimeLibrary=MDd_DynamicDebug\""), Some(Made::Dll));
        assert_eq!(made(b"..GCC: (Rev8, Built by MSYS2 project) 15.2.0.."), Some(Made::Gnu));
        assert_eq!((made(b"/DEFAULTLIB:\"LIBCMT\" /DEFAULTLIB:\"MSVCRT\""), made(b"__IMPORT_DESCRIPTOR_x"), made(b"D")), (None, None, None));
    }

    #[test]
    fn lines_of_dry_runs() {
        let l = r#"[3/7] C:\WINDOWS\system32\cmd.exe /C "cd . && C:\x\cmake.exe -E vs_link_exe --manifests -- "C:\Program Files\VS\link.exe" /nologo @CMakeFiles\x.rsp /out:x.exe && cd .""#;
        assert_eq!(commands(l)[1], [r"C:\Program Files\VS\link.exe", "/nologo", r"@CMakeFiles\x.rsp", "/out:x.exe"]);
        assert_eq!(commands("\tcl -nologo \"a b.c\" x.lib"), [["cl", "-nologo", "a b.c", "x.lib"]]);
        assert_eq!(commands("[x] y"), [["[x]", "y"]]);
    }

    #[test]
    fn hints_for_linkers() {
        let d = std::env::temp_dir().join(format!("qpsh-runtimes-{}", std::process::id()));
        let src = d.join("p/.organic/source");
        std::fs::create_dir_all(src.join("lib")).unwrap();
        std::fs::create_dir_all(src.join(".packages")).unwrap();
        std::fs::write(src.join(".packages/fdk-aac"), "conan:libfdk_aac/2.0.3\ninclude/x.h\nlib/fdk.lib\n").unwrap();
        std::fs::write(src.join("lib/fdk.lib"), "/DEFAULTLIB:\"MSVCRT\"").unwrap();
        std::fs::write(d.join("p/main.obj"), "/DEFAULTLIB:\"LIBCMT\"").unwrap();
        std::fs::write(d.join("p/md.obj"), "/DEFAULTLIB:\"MSVCRT\"").unwrap();
        std::fs::write(d.join("p/long.rsp"), "main.obj \"fdk.lib\"\r\n-out:x.exe").unwrap();
        let (cwd, lib) = (d.join("p"), src.join("lib").to_string_lossy().into_owned());
        let of = |c: &str| hint(&c.split(' ').map(String::from).collect::<Vec<_>>(), &cwd, &lib);
        let say = "fdk.lib is for programs that use the C runtime as a DLL (cl -MD), and this one has it built in (-MT): `organic add --vcpkg fdk-aac` builds it here as a DLL, which goes with both";
        for c in ["link main.obj fdk.lib -out:x.exe", "C:/vs/LINK.exe @long.rsp", "cl main.c fdk.lib", "ccache cl -nologo main.c fdk.lib", "clang main.c -lfdk"] {
            assert_eq!(of(c).as_deref(), Some(say), "{c}");
        }
        for c in ["link md.obj fdk.lib", "cl -MD main.c fdk.lib", "cl -c main.c fdk.lib", "link main.obj none.lib", "sort main.obj fdk.lib"] {
            assert_eq!(of(c), None, "{c}");
        }
        assert!(of("gcc main.o -lfdk").is_some_and(|h| h.contains("made with Microsoft's compiler") && h.ends_with("`organic add fdk-aac` with CC=gcc gets one for gcc")));
        let _ = std::fs::remove_dir_all(&d);
    }
}
