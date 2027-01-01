//! Which compilers a project's libraries are for.
//!
//! On Windows two C++ ABIs exist side by side. MSVC, clang, clang-cl, Intel's
//! compilers and nvcc share one; gcc, zig and MinGW builds of clang the
//! other. C libraries (their DLLs and import libraries) work with both, C++
//! libraries only with the compilers they were built for: gcc can't even
//! find the functions of a C++ library made with MSVC, which names them
//! differently. The MinGW compilers don't share theirs either: gcc comes
//! with libstdc++, llvm-mingw and zig with libc++, and a `std::string` of
//! one isn't a `std::string` of the other.
//!
//! conda-forge's packages are made with MSVC. For a MinGW compiler organic
//! takes C libraries from there all the same, and has vcpkg build the C++
//! ones with that compiler.

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    /// MSVC and what is compatible with it.
    Msvc,
    /// MinGW gcc (and clang using its libraries).
    Gnu,
    /// llvm-mingw, MSYS2's clang64: MinGW clang with libc++.
    Llvm,
    Zig,
}

/// The variable that chooses a family, above all else.
pub const VAR: &str = "ORGANIC_TOOLCHAIN";

/// The variables that name a compiler, in the order they are looked at.
pub const COMPILERS: [&str; 3] = ["CC", "CXX", "FC"];

impl Family {
    pub const ALL: [Family; 4] = [Family::Msvc, Family::Gnu, Family::Llvm, Family::Zig];

    pub fn name(self) -> &'static str {
        match self {
            Family::Msvc => "msvc",
            Family::Gnu => "gnu",
            Family::Llvm => "llvm-mingw",
            Family::Zig => "zig",
        }
    }
    pub fn parse(s: &str) -> Option<Family> {
        match s.trim().to_ascii_lowercase().as_str() {
            "msvc" | "cl" | "clang-cl" | "intel" => Some(Family::Msvc),
            "gnu" | "gcc" | "mingw" | "mingw64" | "mingw-w64" | "ucrt64" => Some(Family::Gnu),
            "llvm-mingw" | "clang64" => Some(Family::Llvm),
            "zig" => Some(Family::Zig),
            _ => None,
        }
    }
    pub fn mingw(self) -> bool {
        self != Family::Msvc
    }
    /// The compiler that builds this family's libraries, for messages.
    pub fn compiler(self) -> &'static str {
        match self {
            Family::Msvc => "MSVC",
            Family::Gnu => "gcc",
            Family::Llvm => "clang (llvm-mingw)",
            Family::Zig => "zig",
        }
    }
    /// The directory of the libraries vcpkg builds for it.
    pub fn vcpkg_dir(self) -> &'static str {
        match self {
            Family::Msvc => "vcpkg",
            Family::Gnu => "vcpkg-gnu",
            Family::Llvm => "vcpkg-llvm-mingw",
            Family::Zig => "vcpkg-zig",
        }
    }
    /// The same for those organic builds itself ([`crate::source`]).
    pub fn source_dir(self) -> &'static str {
        match self {
            Family::Msvc => "source",
            Family::Gnu => "source-gnu",
            Family::Llvm => "source-llvm-mingw",
            Family::Zig => "source-zig",
        }
    }
}

fn getenv<'a>(env: &'a [(String, String)], k: &str) -> Option<&'a str> {
    env.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str()).filter(|v| !v.is_empty())
}

/// The program `name` (or a path to one).
pub(crate) fn find_program(env: &[(String, String)], name: &str) -> Option<PathBuf> {
    let file = if name.to_ascii_lowercase().ends_with(".exe") { name.to_string() } else { format!("{name}.exe") };
    let native = |s: &str| PathBuf::from(qcore::posix_to_windows(s).unwrap_or_else(|| s.to_string()));
    if name.contains(['/', '\\']) {
        return Some(native(&file)).filter(|p| qcore::is_file(p));
    }
    crate::prefix::split_list(getenv(env, "PATH")?).iter().map(|d| native(d).join(&file)).find(|p| qcore::is_file(p))
}

/// A program of LLVM's: its installer doesn't add it to PATH unless told to,
/// and the shell finds it all the same.
pub(crate) fn find_llvm(env: &[(String, String)], name: &str) -> Option<PathBuf> {
    let installed = || Some(Path::new(getenv(env, "ProgramFiles")?).join("LLVM/bin").join(format!("{name}.exe"))).filter(|p| qcore::is_file(p));
    find_program(env, name).or_else(installed)
}

/// The family of a compiler as `CC` names it: `gcc`, `ccache clang-cl`,
/// `zig cc -target x86_64-windows-msvc`, `C:/llvm-mingw/bin/clang.exe`.
pub fn of_compiler(cc: &str, env: &[(String, String)]) -> Option<Family> {
    let lower = cc.to_ascii_lowercase();
    let stem = |w: &str| {
        let b = w.trim_matches(['"', '\'']).rsplit(['/', '\\']).next().unwrap_or("").to_string();
        b.strip_suffix(".exe").map(|s| s.to_string()).unwrap_or(b)
    };
    // The whole of it first: `C:/Program Files/LLVM/bin/clang-cl.exe` is one
    // word.
    let words = std::iter::once((cc, stem(&lower))).chain(cc.split_whitespace().map(|w| (w, stem(&w.to_ascii_lowercase()))));
    // A target says it, whatever the compiler's own is.
    let target = if lower.contains("-windows-msvc") {
        return Some(Family::Msvc);
    } else {
        lower.contains("-windows-gnu") || lower.contains("target=x86_64-w64-mingw32") || lower.contains("target x86_64-w64-mingw32")
    };
    for (word, name) in words {
        let named = |g: &str| name == g || name.starts_with(&format!("{g}-")) || name.ends_with(&format!("-{g}"));
        // Whose C++ library is next to the compiler.
        let beside = |f: &str| find_program(env, word.trim_matches(['"', '\''])).and_then(|e| e.parent().map(|d| qcore::is_file(&d.join(f)))).unwrap_or(false);
        let libcxx = || beside("libc++.dll") && !beside("libstdc++-6.dll");
        let mingw = |fallback| Some(if libcxx() { Family::Llvm } else { fallback });
        match name.as_str() {
            "zig" => return Some(Family::Zig),
            "cl" | "clang-cl" | "icx" | "icx-cl" | "icpx" | "ifx" | "nvcc" => return Some(Family::Msvc),
            _ if ["clang", "clang++", "flang"].iter().any(|g| named(g)) => {
                // LLVM's own builds are for MSVC; llvm-mingw's and MSYS2's
                // for MinGW, whose runtime is next to them.
                let is_mingw = target || name.contains("w64-mingw32") || libcxx() || (beside("libwinpthread-1.dll") && !beside("../../conda-meta/history"));
                return if is_mingw { mingw(Family::Gnu) } else { Some(Family::Msvc) };
            }
            // llvm-mingw has a gcc too, which is clang.
            // Without a gcc qpsh runs clang for it, whose family isn't gcc's.
            "gcc" | "g++" | "gfortran" | "c++" if getenv(env, "PATH").is_some() && find_program(env, word).is_none() => {}
            _ if ["gcc", "g++", "gfortran", "c++"].iter().any(|g| named(g)) => return mingw(Family::Gnu),
            _ => {}
        }
    }
    None
}

/// Whether `program` would be the wrong stand-in for a compiler that isn't
/// here: LLVM's flang for gfortran in a project that uses gcc. Their C++ and
/// Fortran objects don't link with each other.
pub fn wrong_substitute(cwd: &Path, env: &[(String, String)], program: &Path) -> bool {
    family_from(cwd, env).0.mingw() && of_compiler(&qcore::display_path(program), env) == Some(Family::Msvc)
}

/// `toolchain = "..."` of a manifest, or the GNU family when gcc is one of
/// its packages.
fn of_manifest(path: &Path) -> Option<Family> {
    let m = crate::project::Manifest::read(path);
    if let Some(f) = m.toolchain.as_deref().and_then(Family::parse) {
        return Some(f);
    }
    m.deps.iter().any(|(n, _)| is_gcc_package(n)).then_some(Family::Gnu)
}

/// conda-forge's packages with a gcc in them.
pub fn is_gcc_package(n: &str) -> bool {
    ["gcc", "gxx", "gfortran"].iter().any(|g| n == *g || n.strip_prefix(g).is_some_and(|r| r == "_win-64" || r == "_impl_win-64"))
}

/// Whether Visual Studio or its Build Tools are installed (the installer's
/// records). Looked up once.
pub(crate) fn have_msvc() -> bool {
    static HAVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAVE.get_or_init(|| {
        let data = std::env::var("ProgramData").unwrap_or_else(|_| "C:/ProgramData".into());
        std::fs::read_dir(Path::new(&data).join("Microsoft/VisualStudio/Packages/_Instances")).is_ok_and(|mut d| d.next().is_some())
    })
}

/// Whether the answer depends on PATH.
pub fn reads_path(env: &[(String, String)]) -> bool {
    COMPILERS.iter().any(|k| getenv(env, k).is_some()) || !have_msvc()
}

/// The family for a directory: ORGANIC_TOOLCHAIN, the compiler in CC (or CXX, or
/// FC), the project's organic.toml, else MSVC's (gcc's where there is a gcc and no
/// Visual Studio). With where it comes from.
pub fn family_from(cwd: &Path, env: &[(String, String)]) -> (Family, String) {
    find_family(cwd, env, &|d| qcore::is_file(&d.join(crate::project::MANIFEST)))
}

/// [`family_from`]; `has_manifest` tells which directories have an
/// organic.toml.
pub fn find_family(cwd: &Path, env: &[(String, String)], has_manifest: &dyn Fn(&Path) -> bool) -> (Family, String) {
    if let Some(f) = getenv(env, VAR).and_then(Family::parse) {
        return (f, format!("{VAR}={}", getenv(env, VAR).unwrap_or("")));
    }
    for k in COMPILERS {
        if let Some((cc, f)) = getenv(env, k).and_then(|cc| Some((cc, of_compiler(cc, env)?))) {
            return (f, format!("{k}={cc}"));
        }
    }
    if let Some(d) = cwd.ancestors().find(|d| has_manifest(d)) {
        if let Some(f) = of_manifest(&d.join(crate::project::MANIFEST)) {
            return (f, crate::project::MANIFEST.into());
        }
    }
    if !have_msvc() {
        if let Some(f) = find_program(env, "gcc").and_then(|_| of_compiler("gcc", env)) {
            return (f, "gcc on PATH, no Visual Studio".into());
        }
    }
    (Family::Msvc, String::new())
}

/// The compiler vcpkg builds this family's libraries with, when it's there.
pub fn builder(f: Family, env: &[(String, String)]) -> Option<PathBuf> {
    match f {
        Family::Msvc => None,
        Family::Zig => find_program(env, "zig"),
        // vcpkg looks for these names.
        _ => find_program(env, "x86_64-w64-mingw32-gcc").or_else(|| find_program(env, "aarch64-w64-mingw32-gcc")),
    }
}

/// Before the path of zig at the end of a copy of qpsh that stands for gcc.
pub const ZIG_TRAILER: &str = "\nqpsh runs this zig as gcc: ";

/// zig under the names of MinGW's gcc, which vcpkg's triplets look for, in
/// a directory of their own (see qpsh's zigcc.rs): the one called gcc.
pub fn zig_as_gcc(zig: &Path) -> std::io::Result<PathBuf> {
    // The program itself, not a package manager's link to it: an update
    // of zig is another compiler.
    let zig = std::fs::canonicalize(zig)?;
    let zig = zig.to_string_lossy();
    let zig = zig.strip_prefix(r"\\?\").unwrap_or(&zig).to_string();
    let size = std::fs::metadata(&zig)?.len();
    let id: String = qcore::hash::hex(&qcore::hash::sha256(format!("{zig} {size}").as_bytes()))[..12].to_string();
    let dir = crate::conda::cache_root().join("zig").join(id);
    let done = dir.join("x86_64-w64-mingw32-gcc.exe");
    if done.is_file() {
        return Ok(done);
    }
    std::fs::create_dir_all(&dir)?;
    let mut program = std::fs::read(std::env::current_exe()?)?;
    program.extend(format!("{ZIG_TRAILER}{zig}\n{size}\n").into_bytes());
    let part = dir.join("part");
    std::fs::write(&part, program)?;
    for arch in ["aarch64", "x86_64"] {
        for tool in ["g++", "ar", "ranlib", "windres", "dlltool", "objcopy", "gcc"] {
            let name = dir.join(format!("{arch}-w64-mingw32-{tool}.exe"));
            if !name.is_file() {
                std::fs::hard_link(&part, &name).or_else(|_| std::fs::copy(&part, &name).map(|_| ()))?;
            }
        }
    }
    let _ = std::fs::remove_file(&part);
    Ok(done)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibKind {
    /// An import library of a DLL with mostly C functions.
    C,
    /// An import library of a DLL with mostly C++ functions.
    Cxx,
    /// A static library: MSVC's code, which needs MSVC's runtime.
    Static,
}

/// What an MSVC `.lib` holds, from the names in its symbol table: C++
/// functions have decorated names (`?format@fmt@@...`), import libraries a
/// descriptor of the DLL. None when it isn't a library.
pub fn lib_kind(lib: &Path) -> Option<LibKind> {
    use std::io::Read;
    let mut f = std::fs::File::open(lib).ok()?;
    let mut head = [0u8; 8 + 60];
    f.read_exact(&mut head).ok()?;
    // The first member (`/`) is the symbol table: a big-endian count, that
    // many offsets, then the names.
    if &head[..8] != b"!<arch>\n" || head[8] != b'/' || head[9] != b' ' {
        return None;
    }
    let size: usize = std::str::from_utf8(&head[8 + 48..8 + 58]).ok()?.trim().parse().ok()?;
    let mut table = vec![0u8; size.min(64 << 20)];
    f.read_exact(&mut table).ok()?;
    let n = u32::from_be_bytes(table.get(..4)?.try_into().ok()?) as usize;
    let names = table.get(4 + n.checked_mul(4)?..)?;
    let (mut c, mut cxx, mut import) = (0usize, 0usize, false);
    for s in names.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        if s.starts_with(b"__IMPORT_DESCRIPTOR") || s.starts_with(b"_head_") || s.ends_with(b"_iname") {
            // The last two in GNU dlltool's (gmp and mpfr are made with gcc).
            import = true;
        } else if s.starts_with(b"__NULL_IMPORT") || s[0] == 0x7f {
        } else if s.strip_prefix(b"__imp_").unwrap_or(s).starts_with(b"?") {
            cxx += 1;
        } else {
            c += 1;
        }
    }
    Some(match (import, cxx > c) {
        (false, _) => LibKind::Static,
        (true, true) => LibKind::Cxx,
        (true, false) => LibKind::C,
    })
}

/// Whether an installed conda-forge package is of use to a MinGW compiler:
/// the library it is named after is a DLL with C functions, or without one
/// of that name most of its DLLs are, or it has none (headers, tools).
pub fn works_with_mingw(env_dir: &Path, package: &str, files: &[String]) -> bool {
    // libflac, FLAC.lib; libpng, libpng16.lib.
    let plain = |s: &str| s.to_ascii_lowercase().trim_start_matches("lib").trim_end_matches("-devel").trim_end_matches("-dev").trim_end_matches(|c: char| c.is_ascii_digit() || c == '.' || c == '-' || c == '_').to_string();
    let libs: Vec<(String, LibKind)> = files
        .iter()
        .filter_map(|f| {
            let l = f.to_ascii_lowercase();
            let name = l.strip_prefix("library/lib/")?.strip_suffix(".lib")?;
            (!name.contains('/')).then(|| Some((plain(name), lib_kind(&env_dir.join(f))?)))?
        })
        .collect();
    let own: Vec<LibKind> = libs.iter().filter(|(n, _)| *n == plain(package)).map(|(_, k)| *k).collect();
    if !own.is_empty() {
        return own.contains(&LibKind::C);
    }
    let count = |k: LibKind| libs.iter().filter(|(_, x)| *x == k).count();
    libs.is_empty() || count(LibKind::C) > 0 && count(LibKind::C) >= count(LibKind::Cxx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_of_compilers() {
        let f = |s: &str| of_compiler(s, &[]);
        for s in ["cl", "cl.exe", "clang-cl", "ccache clang-cl", "\"C:/Program Files/LLVM/bin/clang-cl.exe\"", "C:/Program Files/x/cl.exe", "icx", "nvcc", "clang", "zig cc -target x86_64-windows-msvc", "clang --target=x86_64-pc-windows-msvc"] {
            assert_eq!(f(s), Some(Family::Msvc), "{s}");
        }
        for s in ["gcc", "gcc.exe", "ccache gcc -m64", "x86_64-w64-mingw32-gcc", "C:/msys64/mingw64/bin/gcc.exe", "gcc-15", "g++", "clang --target=x86_64-w64-mingw32", "x86_64-w64-mingw32-clang", "clang -target x86_64-windows-gnu"] {
            assert_eq!(f(s), Some(Family::Gnu), "{s}");
        }
        for s in ["zig cc", "C:/zig/zig.exe cc -target x86_64-windows-gnu"] {
            assert_eq!(f(s), Some(Family::Zig), "{s}");
        }
        for s in ["", "tcc", "cc", "mygcctool"] {
            assert_eq!(f(s), None, "{s}");
        }
    }

    #[test]
    fn family_order() {
        let e = |v: &[(&str, &str)]| -> Vec<(String, String)> { v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() };
        let none = |_: &Path| false;
        let at = Path::new("C:/");
        assert_eq!(find_family(at, &e(&[("CC", "gcc")]), &none).0, Family::Gnu);
        assert_eq!(find_family(at, &e(&[("CC", "gcc"), (VAR, "msvc")]), &none).0, Family::Msvc);
        assert_eq!(find_family(at, &e(&[(VAR, "zig")]), &none).0, Family::Zig);
    }

    #[test]
    fn kinds_of_libraries() {
        let dir = std::env::temp_dir().join(format!("organic-libkind-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Library/lib")).unwrap();
        let lib = |name: &str, symbols: &[&str]| {
            let mut t = (symbols.len() as u32).to_be_bytes().to_vec();
            t.extend(vec![0u8; symbols.len() * 4]);
            for s in symbols {
                t.extend(s.as_bytes());
                t.push(0);
            }
            let mut f = format!("!<arch>\n{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n", "/", 0, "", "", 0, t.len()).into_bytes();
            f.extend(t);
            std::fs::write(dir.join("Library/lib").join(name), f).unwrap();
            format!("Library/lib/{name}")
        };
        let c = lib("z.lib", &["__IMPORT_DESCRIPTOR_zlib", "__NULL_IMPORT_DESCRIPTOR", "\x7fzlib_NULL_THUNK_DATA", "deflate", "__imp_deflate"]);
        let cxx = lib("fmt.lib", &["__IMPORT_DESCRIPTOR_fmt", "?format@fmt@@YA", "__imp_?format@fmt@@YA"]);
        let st = lib("s.lib", &["deflate", "inflate"]);
        std::fs::write(dir.join("Library/lib/x.lib"), "not a library").unwrap();
        let kind = |f: &str| lib_kind(&dir.join(f));
        assert_eq!((kind(&c), kind(&cxx), kind(&st), kind("Library/lib/x.lib")), (Some(LibKind::C), Some(LibKind::Cxx), Some(LibKind::Static), None));
        let gnu = lib("gmp.lib", &["_head_gmp_10_dll", "gmp_10_dll_iname", "__gmpz_add"]);
        assert_eq!(kind(&gnu), Some(LibKind::C));
        let works = |p: &str, f: &[&String]| works_with_mingw(&dir, p, &f.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(works("zlib", &[&c]) && works("x", &[&cxx, &c]) && works("x", &[&"Library/include/x.h".to_string()]));
        assert!(!works("x", &[&cxx]) && !works("x", &[&st]));
        // The library a package is named after decides.
        assert!(!works("libfmt", &[&cxx, &c]) && works("libz-devel", &[&cxx, &c]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
