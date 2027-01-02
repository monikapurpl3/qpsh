//! organic tests through the qpsh binary:
//! - pkg-config against output recorded from pkgconf (MSYS2's 3.x):
//!   every line of `crates/organic/tests/pkgconf-queries.txt` is run with
//!   the .pc files of `crates/organic/tests/pc/` as PKG_CONFIG_LIBDIR.
//!   Re-record with ORGANIC_BLESS=C:/msys64/usr/bin/bash.exe.
//! - prefix activation: entering a vcpkg manifest project sets PATH,
//!   INCLUDE, LIB, PKG_CONFIG_PATH and CMAKE_PREFIX_PATH; leaving undoes it.

use std::path::{Path, PathBuf};
use std::process::Command;

fn organic_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../organic/tests")
}

/// A fresh directory outside the source tree: an organic project in a
/// parent directory (the repository itself may have one) would activate.
fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join("qpsh-organic-tests").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    // (With its whole name: on a build server %TEMP% may have a RUNNER~1 in it.)
    let whole = std::fs::canonicalize(&d).unwrap().to_string_lossy().into_owned();
    PathBuf::from(whole.strip_prefix(r"\\?\").unwrap_or(&whole))
}

fn slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// C:/x -> /c/x
fn msys(p: &Path) -> String {
    let s = slash(p);
    format!("/{}{}", s[..1].to_lowercase(), &s[2..])
}

fn organic_home() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("organic-home")
}

/// These tests' projects come with libraries, which have to be allowed.
fn allow(project: &Path) {
    let out = qpsh("organic allow", project);
    assert!(out.starts_with(&format!("organic: using the libraries and programs in {}\n", slash(project))), "{out}");
}

fn qpsh(script: &str, cwd: &Path) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_qpsh"))
        .arg("-c")
        .arg(script)
        .current_dir(cwd)
        .env_remove("PKG_CONFIG_PATH")
        .env_remove("CMAKE_PREFIX_PATH")
        .env_remove("CONDA_PREFIX")
        .env_remove("VCPKG_ROOT")
        .env_remove("ORGANIC_PREFIX")
        .env_remove("INCLUDE")
        .env_remove("LIB")
        .env_remove("C_INCLUDE_PATH")
        .env_remove("CPLUS_INCLUDE_PATH")
        .env_remove("LIBRARY_PATH")
        .env_remove("CC")
        .env_remove("CXX")
        .env_remove("CONFIG_SITE")
        .env_remove("ORGANIC_TOOLCHAIN")
        .env_remove("ORGANIC_BLOCKED")
        .env("ORGANIC_HOME", organic_home())
        // (What happens to be installed on this PC isn't for the tests.)
        .env("ORGANIC_INSTALLED", "0")
        .output()
        .unwrap();
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    s.replace("\r\n", "\n")
}

#[test]
fn pkg_config_matches_pkgconf() {
    let root = tmp("organic-pc");
    let libdir = root.join("lib/pkgconfig");
    std::fs::create_dir_all(&libdir).unwrap();
    for e in std::fs::read_dir(organic_dir().join("pc")).unwrap().flatten() {
        std::fs::copy(e.path(), libdir.join(e.file_name())).unwrap();
    }
    let queries = std::fs::read_to_string(organic_dir().join("pkgconf-queries.txt")).unwrap().replace("\r\n", "\n");
    let mut script = String::new();
    for q in queries.lines().filter(|l| !l.trim().is_empty()) {
        script.push_str(&format!("echo '## {}'; $PC {q} 2>&1; echo \"[rc=$?]\"\n", q.replace('\'', "")));
    }
    let bless = std::env::var("ORGANIC_BLESS").ok();
    let got = match &bless {
        Some(bash) => {
            let usr = Path::new(bash).parent().unwrap().to_string_lossy().into_owned();
            let unix = msys(&libdir);
            let out = Command::new(bash)
                .arg("-c")
                .arg(format!("export PKG_CONFIG_LIBDIR='{unix}'; unset PKG_CONFIG_PATH; PC=pkgconf\n{script}"))
                .env("PATH", format!("{usr};{}", std::env::var("PATH").unwrap_or_default()))
                .output()
                .unwrap();
            let s = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
            // MSYS spells C:/x as /c/x.
            s.replace(&msys(&root), "<ROOT>")
        }
        None => {
            let s = qpsh(&format!("export PKG_CONFIG_LIBDIR='{}'; PC=pkg-config\n{script}", slash(&libdir)), &root);
            s.replace(&slash(&root), "<ROOT>")
        }
    };
    let expected = organic_dir().join("pkgconf-expected.txt");
    if bless.is_some() {
        std::fs::write(&expected, &got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&expected).unwrap().replace("\r\n", "\n");
    if got.trim_end() != want.trim_end() {
        let (g, w): (Vec<&str>, Vec<&str>) = (got.lines().collect(), want.lines().collect());
        for i in 0..g.len().max(w.len()) {
            if g.get(i) != w.get(i) {
                panic!("pkg-config differs from pkgconf at line {}:\nwant: {:?}\ngot:  {:?}", i + 1, w.get(i), g.get(i));
            }
        }
    }
}

#[test]
fn prefix_activation_follows_cd() {
    let root = tmp("organic-act");
    let proj = root.join("proj");
    let inst = proj.join("vcpkg_installed/x64-windows");
    for d in ["include", "lib/pkgconfig", "bin", "src"] {
        std::fs::create_dir_all(inst.join(d)).unwrap();
    }
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(proj.join("vcpkg.json"), "{\"name\":\"t\",\"version\":\"1.0\"}").unwrap();
    std::fs::write(
        inst.join("lib/pkgconfig/zz.pc"),
        "prefix=${pcfiledir}/../..\nName: zz\nDescription: test\nVersion: 4.2\nCflags: -I${prefix}/include\nLibs: -L${prefix}/lib -lzz\n",
    )
    .unwrap();
    allow(&proj);
    let script = "show() { echo \"PKG=${PKG_CONFIG_PATH:-none}\"; echo \"INC=${INCLUDE:-none}\"; echo \"CMAKE=${CMAKE_PREFIX_PATH:-none}\"; }\n\
        show\n\
        cd proj/src; show; pkg-config --modversion zz; pkg-config --libs zz\n\
        cd ../..; show; pkg-config --exists zz; echo \"exists=$?\"\n\
        ORGANIC_AUTO=0; cd proj; show\n";
    let out = qpsh(script, &root).replace(&slash(&root), "<ROOT>").replace(&slash(&root).replace('/', "\\"), "<ROOT>");
    let want = "PKG=none\nINC=none\nCMAKE=none\n\
        PKG=<ROOT>/proj/vcpkg_installed/x64-windows/lib/pkgconfig\n\
        INC=<ROOT>\\proj\\vcpkg_installed\\x64-windows\\include\n\
        CMAKE=<ROOT>/proj/vcpkg_installed/x64-windows\n\
        4.2\n\
        -L<ROOT>/proj/vcpkg_installed/x64-windows/lib -lzz\n\
        PKG=none\nINC=none\nCMAKE=none\nexists=1\n\
        PKG=none\nINC=none\nCMAKE=none\n";
    assert_eq!(out, want);
}

/// Detection is cached for speed (a `cd` is cheaper than in MSYS2), but a
/// project marker that appears or disappears is seen on the next `cd`.
#[test]
fn activation_sees_new_markers_at_once() {
    let root = tmp("organic-marks");
    std::fs::create_dir_all(root.join("p2/vcpkg_installed/x64-windows/include")).unwrap();
    std::fs::create_dir_all(root.join("p2/sub")).unwrap();
    std::fs::write(root.join("p2/vcpkg.json"), "{}").unwrap();
    allow(&root.join("p2"));
    std::fs::remove_file(root.join("p2/vcpkg.json")).unwrap();
    let script = "cd p2/sub; echo \"a ${INCLUDE:-none}\"\n\
        echo '{}' > ../vcpkg.json; cd .; echo \"b ${INCLUDE:-none}\"\n\
        rm ../vcpkg.json; cd .; echo \"c ${INCLUDE:-none}\"\n\
        echo '{}' > ../vcpkg.json; cd ..; echo \"d ${INCLUDE:-none}\"\n";
    let out = qpsh(script, &root).replace(&slash(&root).replace('/', "\\"), "<ROOT>");
    let inc = "<ROOT>\\p2\\vcpkg_installed\\x64-windows\\include";
    assert_eq!(out, format!("a none\nb {inc}\nc none\nd {inc}\n"));
}

/// A conda-layout environment puts on PATH what `conda activate` does:
/// programs that are not C libraries (perl, Python tools) live in
/// `<env>/bin` and `<env>/Scripts`. Inside qpsh PATH uses forward slashes
/// (configure scripts put PATH entries into sed and make) and
/// PATH_SEPARATOR says it is a `;` list; Windows perl gets a POSIX shell.
#[test]
fn conda_env_path_and_shell_variables() {
    let root = tmp("organic-path");
    let env = root.join("proj/.organic/env");
    for d in ["Library/bin", "Library/include", "bin", "Scripts"] {
        std::fs::create_dir_all(env.join(d)).unwrap();
    }
    std::fs::write(root.join("proj/organic.toml"), "[dependencies]\n").unwrap();
    allow(&root.join("proj"));
    let script = "cd proj\n\
        IFS=';'; for d in $PATH; do case $d in *proj*) echo \"$d\";; esac; done; unset IFS\n\
        case $PATH in *\\\\*) echo backslash;; *) echo no-backslash;; esac\n\
        echo \"sep=$PATH_SEPARATOR\"\n\
        case $PERL5SHELL in *' --perl -c') echo perl5shell-ok;; *) echo \"perl5shell=$PERL5SHELL\";; esac\n";
    let out = qpsh(script, &root).replace(&slash(&root), "<ROOT>");
    let want = "<ROOT>/proj/.organic/env\n\
        <ROOT>/proj/.organic/env/Library/bin\n\
        <ROOT>/proj/.organic/env/Scripts\n\
        <ROOT>/proj/.organic/env/bin\n\
        no-backslash\nsep=;\nperl5shell-ok\n";
    assert_eq!(out, want);
}

/// C++ libraries only link with the compilers they were built for: gcc gets
/// the ones vcpkg built for it first, MSVC never sees them. The compiler is
/// the one in CC, for one command or until it changes, or the project's.
#[test]
fn libraries_follow_the_compiler() {
    let root = tmp("organic-families");
    let proj = root.join("proj");
    for d in [".organic/env/Library/include", ".organic/vcpkg/vcpkg_installed/x64-windows/include", ".organic/vcpkg-gnu/vcpkg_installed/x64-mingw-dynamic/include", ".organic/vcpkg-zig/vcpkg_installed/x64-mingw-dynamic/include", "src"] {
        std::fs::create_dir_all(proj.join(d)).unwrap();
    }
    std::fs::write(proj.join("organic.toml"), "[dependencies]\nzlib = \"*\"\n").unwrap();
    std::fs::write(proj.join("show.sh"), "echo \"$1 $C_INCLUDE_PATH\"\n").unwrap();
    std::fs::write(proj.join("cl.sh"), "export CC=cl\necho \"$1 $C_INCLUDE_PATH\"\n").unwrap();
    std::fs::write(proj.join("Makefile"), "all:\n\t@echo \"$(N) $$C_INCLUDE_PATH\"\n").unwrap();
    allow(&proj);
    let script = "cd proj; echo \"default $C_INCLUDE_PATH\"\n\
        CC=gcc sh show.sh one-command; echo \"after $C_INCLUDE_PATH\"\n\
        make -s N=make-CC CC=gcc; make -s N=make\n\
        export CC='ccache gcc'; echo \"exported $C_INCLUDE_PATH\"; sh cl.sh child-cl\n\
        CC='zig cc'; echo \"zig $C_INCLUDE_PATH\"\n\
        cd ..; echo \"left ${C_INCLUDE_PATH:-none}\"; cd proj/src; unset CC; echo \"unset $C_INCLUDE_PATH\"\n\
        CXX=x86_64-w64-mingw32-g++ sh ../show.sh CXX; ORGANIC_TOOLCHAIN=gnu CC=cl sh ../show.sh variable\n\
        FC=x86_64-w64-mingw32-gfortran sh ../show.sh FC; CC=cl FC=x86_64-w64-mingw32-gfortran sh ../show.sh CC-before-FC\n\
        organic toolchain; printf '\\n[organic]\\ntoolchain = \"gnu\"\\n' >> ../organic.toml; organic toolchain; echo \"project $C_INCLUDE_PATH\"\n\
        organic toolchain nonsense; echo \"status $?\"\n";
    let out = qpsh(script, &root)
        .replace(&slash(&root), "<ROOT>")
        .replace("<ROOT>/proj/.organic/env/Library/include", "conda")
        .replace("<ROOT>/proj/.organic/vcpkg/vcpkg_installed/x64-windows/include", "msvc")
        .replace("<ROOT>/proj/.organic/vcpkg-gnu/vcpkg_installed/x64-mingw-dynamic/include", "gnu")
        .replace("<ROOT>/proj/.organic/vcpkg-zig/vcpkg_installed/x64-mingw-dynamic/include", "zig");
    let want = "default conda;msvc\n\
        one-command gnu;conda\nafter conda;msvc\n\
        make-CC gnu;conda\nmake conda;msvc\n\
        exported gnu;conda\nchild-cl conda;msvc\n\
        zig zig;conda\n\
        left none\nunset conda;msvc\n\
        CXX gnu;conda\nvariable gnu;conda\n\
        FC gnu;conda\nCC-before-FC conda;msvc\n\
        msvc  (the default)\ngnu  (organic.toml)\nproject gnu;conda\n\
        organic: toolchain: 'nonsense' is not one of msvc, gnu, llvm-mingw, zig\nstatus 2\n";
    // stderr comes after stdout.
    let (mut got, mut want): (Vec<&str>, Vec<&str>) = (out.lines().collect(), want.lines().collect());
    got.sort_unstable();
    want.sort_unstable();
    assert_eq!(got, want);
}

/// A project's own programs don't come before the user's until the user
/// says so: only what organic made on this PC, or `organic allow`.
#[test]
fn projects_have_to_be_allowed() {
    let root = tmp("organic-trust");
    let make = |p: &Path| {
        std::fs::create_dir_all(p.join(".organic/env/bin")).unwrap();
        std::fs::create_dir_all(p.join(".organic/env/Library/include")).unwrap();
        std::fs::create_dir_all(p.join("sub")).unwrap();
        std::fs::write(p.join("organic.toml"), "[dependencies]\n").unwrap();
        std::fs::copy("C:/Windows/System32/whoami.exe", p.join(".organic/env/bin/whoami.exe")).unwrap();
        std::fs::copy("C:/Windows/System32/whoami.exe", p.join(".organic/env/bin/zzz.exe")).unwrap();
    };
    let p = root.join("p");
    make(&p);
    let run = |s: &str| qpsh(s, &root).replace(&slash(&root), "<ROOT>");
    let why = "no record that organic made it on this PC; `organic allow` if you trust this project";
    // Said once, also with shells started in it.
    let q = slash(Path::new(env!("CARGO_BIN_EXE_qpsh")));
    let look = "type -p zzz || echo no zzz";
    let note = format!("organic: not using organic in <ROOT>/p: {why}\n");
    assert_eq!(run(&format!("(cd p; {look}); (cd p; true); cd p; {look}; cd sub; {look}; '{q}' -c '{look}'")), format!("{}{note}", "no zzz\n".repeat(4)));
    assert_eq!(run("cd p; organic"), format!("organic                ./.organic/env/Library  (not used: `organic allow` if you trust this project)\n{note}"));
    // organic doesn't go on with one it didn't make, or it would count as its own.
    let out = run("cd p; organic add zlib; echo $?; cat organic.toml; organic env > e; test -s e || echo empty");
    assert!(out.starts_with("1\n[dependencies]\nempty\n") && out.contains("organic: not using ./.organic: no record") && out.contains("organic: leaving out ./.organic/env/Library"), "{out}");
    // Allowed: at once, from anywhere in it, and for new shells.
    let zzz = "<ROOT>/p/.organic/env/bin/zzz";
    let out = run(&format!("cd p/sub; organic allow 2>&1; {look}; '{q}' -c '{look}'"));
    let using = "organic: using the libraries and programs in <ROOT>/p\n";
    assert_eq!(out.replace(".exe", ""), format!("{using}organic: these programs there now come before yours: whoami\n{zzz}\n{zzz}\n{note}"));
    // The folder counts, not its name: renamed it stays, a new one doesn't.
    std::fs::rename(&p, root.join("p2")).unwrap();
    make(&p);
    assert_eq!(run(&format!("cd p2; {look}")).replace(".exe", ""), zzz.replace("/p/", "/p2/") + "\n");
    assert_eq!(run(&format!("cd p; {look}")), format!("no zzz\n{note}"));
    assert_eq!(run(&format!("cd p2; organic deny; {look}; organic deny")), format!(
        "organic: no longer using the libraries in <ROOT>/p2\nno zzz\norganic: <ROOT>/p2 wasn't allowed\n{}", note.replace("/p:", "/p2:")));
    // What organic makes itself is in the list from the start, also when
    // the work fails; and an empty folder doesn't stay.
    std::fs::create_dir_all(root.join("new")).unwrap();
    std::fs::write(root.join("new/organic.toml"), "[organic]\nchannel = \"https:///none\"\n\n[dependencies]\nzlib = \"*\"\n").unwrap();
    let out = run("cd new; n=$(grep -c /new/ $ORGANIC_HOME/trusted); organic sync 2> /dev/null; echo $?; organic sync 2> e; echo $?; grep -c record e; test -e .organic || echo gone; echo $(($(grep -c /new/ $ORGANIC_HOME/trusted) - n))");
    assert_eq!(out, "1\n1\n0\ngone\n0\n");
    assert_eq!(run("organic allow; echo $?; organic allow nowhere; echo $?"), "1\n1\n\
        organic: allow: no project here (organic.toml, vcpkg.json or pixi.toml)\norganic: allow: <ROOT>/nowhere: not a directory\n");
}

/// Perl isn't fetched without a yes, and without a terminal nobody can give one:
/// the message says how to get it, once, unless QPSH_AUTO_PERL=0.
#[test]
fn perl_is_not_fetched_unasked() {
    let root = tmp("no-perl");
    for (auto, note) in [("", "qpsh: perl is needed here and isn't installed: `organic add -g perl` gets it from conda-forge\n"), ("0", "")] {
        let out = Command::new(env!("CARGO_BIN_EXE_qpsh")).args(["-c", "echo y | perl -v; perl -v; echo $?"]).current_dir(&root)
            .env("PATH", "C:/Windows/System32").env("QPSH_AUTO_PERL", auto).env("ORGANIC_HOME", root.join("home")).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "127\n");
        assert_eq!(String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n"), format!("{note}{}", "qpsh: line 1: perl: command not found\n".repeat(2)));
        assert!(!root.join("home").exists());
    }
    // A configure that looks for perl says so when it begins, and goes on without.
    let site = "#!/bin/sh\n# Generated by GNU Autoconf 2.72.\nprefix=NONE\nac_default_prefix=/usr/local\nfor f in $CONFIG_SITE; do . \"$f\"; done\necho on\n";
    std::fs::write(root.join("configure"), format!("{site}set dummy perl; ac_word=$2\n")).unwrap();
    std::fs::write(root.join("none"), site).unwrap();
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::rename(root.join("none"), root.join("sub/configure")).unwrap();
    for (script, notes) in [("./configure", 1), ("sub/configure", 0), ("PERL=x ./configure", 0)] {
        let out = Command::new(env!("CARGO_BIN_EXE_qpsh")).args(["-c", script]).current_dir(&root)
            .env("PATH", "C:/Windows/System32").env("QPSH_AUTO_PERL", "").env("ORGANIC_HOME", root.join("home")).env_remove("CONFIG_SITE").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "on\n");
        assert_eq!(String::from_utf8_lossy(&out.stderr).matches("organic add -g perl").count(), notes, "{script}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

/// clang-cl takes INCLUDE for complete when it is set, so where organic's
/// folders are in it cargo's build scripts need MSVC's there too.
#[test]
fn cargo_gets_msvc_next_to_libraries() {
    let root = tmp("organic-cargo");
    std::fs::create_dir_all(root.join("proj/.organic/env/Library/include")).unwrap();
    std::fs::write(root.join("proj/organic.toml"), "[dependencies]\n").unwrap();
    allow(&root.join("proj"));
    let script = "show() { cargo --version > v.txt 2> /dev/null; case $INCLUDE in *organic*MSVC*|*MSVC*organic*) echo $1 both;; *organic*) echo $1 organic;; '') echo $1 none;; *) echo $1 msvc;; esac; }\n\
        show outside; cd proj; (export CC=gcc; show gcc); show inside";
    let out = Command::new(env!("CARGO_BIN_EXE_qpsh")).args(["-c", script]).current_dir(&root).env("ORGANIC_HOME", organic_home()).env_remove("INCLUDE").env_remove("LIB").env_remove("CC").env_remove("CXX").env_remove("VCToolsInstallDir").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "outside none\ngcc organic\ninside both\n", "{}", String::from_utf8_lossy(&out.stderr));
    // libvpx's makefile asks `which` whether there is an msbuild.
    let out = qpsh("for t in cl msbuild.exe; do p=$(which $t 2>/dev/null) && basename \"$p\" .exe; done; which none-such 2>/dev/null || echo no", &root);
    assert_eq!(out.to_lowercase(), "cl\nmsbuild\nno\n");
}

/// configure takes qpsh's own tools and not another sed that is on PATH, in a
/// folder with a space (Git's); a tool that the user names stays.
#[test]
fn configure_finds_our_tools() {
    let root = tmp("ourtools");
    std::fs::create_dir_all(root.join("My Tools")).unwrap();
    for n in ["sed.exe", "grep.exe", "mkdir.exe", "install.exe"] {
        std::fs::copy("C:/Windows/System32/whoami.exe", root.join("My Tools").join(n)).unwrap();
    }
    let body = "# Generated by GNU Autoconf 2.72.\nprefix=NONE\nac_default_prefix=/usr/local\nfor f in $CONFIG_SITE; do . \"$f\"; done\n\
                echo \"${SED:-$ac_cv_path_SED} | ${GREP:-$ac_cv_path_GREP} | $MKDIR_P | $INSTALL\"\necho aXb | $ac_cv_path_SED s/X/-/\n";
    std::fs::write(root.join("configure"), format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::write(root.join("libtoolize"), "#!/bin/sh\necho 'changequote([,])ok' | $M4\n").unwrap();
    // On PATH before qpsh starts, as Git's are.
    let path = format!("{};{}", root.join("My Tools").display(), std::env::var("PATH").unwrap());
    let out = Command::new(env!("CARGO_BIN_EXE_qpsh"))
        .args(["-c", "./configure; SED=mysed ./configure 2>&1 | head -n 1; ./libtoolize"])
        .current_dir(&root)
        .env("PATH", path)
        .env_remove("CONFIG_SITE")
        .env_remove("M4")
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        "/usr/bin/sed | /usr/bin/grep | /usr/bin/mkdir -p | /usr/bin/install -c\na-b\nmysed | /usr/bin/grep | /usr/bin/mkdir -p | /usr/bin/install -c\nok\n"
    );
}

/// A PC with only LLVM, whose installer doesn't add it to PATH: `ar`, `nm` and
/// `ld` are its tools of other names, `ld` for Windows programs, and configure
/// takes them although there are no files of these names. With others on PATH
/// it doesn't.
#[test]
fn llvm_has_the_unix_names() {
    let root = tmp("llvmnames");
    let bin = root.join("Program Files/LLVM/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(root.join("gnu")).unwrap();
    for n in ["ld.lld.exe", "llvm-ar.exe", "llvm-nm.exe"] {
        std::fs::copy(env!("CARGO_BIN_EXE_qpsh"), bin.join(n)).unwrap();
    }
    for n in ["ld.exe", "ar.exe", "nm.exe"] {
        std::fs::copy("C:/Windows/System32/whoami.exe", root.join("gnu").join(n)).unwrap();
    }
    // The copies of qpsh run this script: `ld.lld -m i386pep ARGS`.
    std::fs::write(root.join("i386pep"), "echo \"for Windows: $*\"\n").unwrap();
    std::fs::write(root.join("configure"), "#!/bin/sh\n# Generated by GNU Autoconf 2.72.\nprefix=NONE\nac_default_prefix=/usr/local\nfor f in $CONFIG_SITE; do . \"$f\"; done\necho \"LD=$LD NM=$NM AR=$AR\"\n").unwrap();
    let run = |path: &str, script: &str| {
        // (Windows sets ProgramFiles anew for each program.)
        let script = format!("export ProgramFiles='{}'; {script}", slash(&root.join("Program Files")));
        let out = Command::new(env!("CARGO_BIN_EXE_qpsh")).args(["-c", &script]).current_dir(&root).env("PATH", path)
            .env_remove("CONFIG_SITE").env_remove("LD").env_remove("NM").env_remove("AR").output().unwrap();
        String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n").replace(".exe", "")
    };
    let lld = slash(&bin);
    assert_eq!(run("C:/Windows/System32", "command -v ar; ld --help; /usr/bin/ld -v; AR=mine ./configure; type gcc 2> /dev/null || echo no gcc"),
        format!("{lld}/llvm-ar\nfor Windows: --help\nfor Windows: -v\nLD=ld NM=nm AR=mine\nno gcc\n"));
    // windres is llvm-rc in a file of that name, and gets Microsoft's headers.
    std::fs::copy(env!("CARGO_BIN_EXE_qpsh"), bin.join("llvm-rc.exe")).unwrap();
    std::fs::write(root.join("x86_64-pc-windows-msvc"), "echo \"$*\"\n").unwrap();
    let out = run("C:/Windows/System32", "export QPSH_AUTO_ENV=1; w=$(command -v windres); echo \"${w##*/}\"; case $w in */qpsh/windres-*) echo ours;; esac; cmp \"$w\" 'Program Files/LLVM/bin/llvm-rc.exe' && echo same; rm -r \"${w%/*}\"");
    assert_eq!(out, "windres\nours\nsame\n");
    let gnu = format!("C:/Windows/System32;{}", root.join("gnu").display());
    assert_eq!(run(&gnu, "command -v ar; ./configure"), format!("{}/ar\nLD= NM= AR=\n", slash(&root.join("gnu"))));
}

/// Without a terminal nothing is built from source, or added from a guess,
/// unless --yes says so; and nothing is written.
#[test]
fn organic_builds_nothing_unasked() {
    let root = tmp("organic-unasked");
    let toml = "[source]\nx = \"https://127.0.0.1:9/x/x-1.2.tar.gz#sha256=0000000000000000000000000000000000000000000000000000000000000000\"\n";
    std::fs::write(root.join("organic.toml"), toml).unwrap();
    let run = |s: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_qpsh")).args(["-c", s]).current_dir(&root).env("ORGANIC_HOME", root.join("home")).env("ORGANIC_INSTALLED", "0").output().unwrap();
        String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n") + &String::from_utf8_lossy(&out.stdout)
    };
    let plan = "\nThese libraries have to be built on this PC:\n\n  x 1.2, from organic.toml\n      https://127.0.0.1:9/x/x-1.2.tar.gz\n\nBuilding runs their build files with your rights. Nobody at qpsh has checked them.\nTools they need that are missing (CMake, NASM, perl...) come from conda-forge.\n";
    let no = "organic: nothing was changed. Nobody can be asked here: to build them, use --yes\n";
    // Not even a `y` that comes through a pipe.
    assert_eq!(run("echo y | organic sync; echo $?"), format!("{plan}{no}1\n"));
    let out = run("organic sync --yes; echo $?");
    assert!(out.starts_with(plan) && out.contains("organic: building x 1.2") && out.contains("organic: could not build x: ") && out.ends_with("1\n"), "{out}");
    // Packages from another place than conda-forge, which the lock file names.
    std::fs::create_dir_all(root.join("lock")).unwrap();
    std::fs::write(root.join("lock/organic.toml"), "[organic]\nchannel = \"https://127.0.0.1:9/ch\"\n\n[dependencies]\nzlib = \"*\"\n").unwrap();
    let out = run("cd lock; organic sync; echo $?; ls -A");
    assert!(out.contains("not from conda-forge:\n\n  zlib\n      from https://127.0.0.1:9/ch\n") && out.contains("to add them, use --yes") && out.ends_with("1\norganic.toml\n"), "{out}");
    // Names that lead somewhere else, or into vcpkg's settings.
    for bad in ["..\\\\..\\\\x", "a/b", "x\\\", \\\"y", "../x"] {
        std::fs::write(root.join("lock/organic.toml"), format!("[vcpkg]\n\"{bad}\" = \"*\"\n")).unwrap();
        let out = run("cd lock; organic sync; echo $?; ls -A");
        assert!(out.contains("not names of libraries: ") && out.ends_with("1\norganic.toml\n"), "{bad}: {out}");
    }
    let out = run("organic sync -y; organic add -q zlib; echo $?");
    assert!(out.contains("could not build x") && out.ends_with("organic: add: unknown option -q\n2\n"), "{out}");
    assert_eq!(std::fs::read_to_string(root.join("organic.toml")).unwrap(), toml);
}

/// configure uses MinGW-w64's triple, through autoconf's site file as in
/// MSYS2, however it is started; the user's own CONFIG_SITE goes first, and
/// other scripts named configure are left alone.
#[test]
fn configure_gets_the_mingw_triple() {
    let root = tmp("organic-triple");
    let body = "prefix=NONE\nac_default_prefix=/usr/local\nfor f in $CONFIG_SITE; do . \"$f\"; done\necho \"build=${build_alias:-none}\"\n\
        test -z \"$CC\" || echo \"c11=${ac_cv_prog_cc_c11-look} c99=${ac_cv_prog_cc_c99-look}\"\n";
    std::fs::create_dir_all(root.join("own")).unwrap();
    std::fs::write(root.join("configure"), format!("#! /bin/sh\n# Guess values for system-dependent variables.\n# Generated by GNU Autoconf 2.72.\n{body}")).unwrap();
    std::fs::write(root.join("own/configure"), format!("#!/bin/sh\n# written by hand\n{body}")).unwrap();
    std::fs::write(root.join("my.site"), "build_alias=mine\n").unwrap();
    let out = qpsh("./configure; sh ./configure; bash configure; CONFIG_SITE=./my.site ./configure; own/configure; echo \"left ${CONFIG_SITE:-none}\"", &root);
    let arch = if cfg!(target_arch = "aarch64") { "aarch64" } else { "x86_64" };
    let t = format!("build={arch}-w64-mingw32\n");
    assert_eq!(out, format!("{t}{t}{t}build=mine\nbuild=none\nleft none\n"));
    // With Microsoft's headers a compiler has no __STDC__, which autoconf
    // takes for one without any C standard.
    let out = qpsh("for CC in gcc 'cl -nologo' C:/x/clang.exe 'icx -O2'; do export CC; ./configure; done", &root);
    assert_eq!(out.replace(&t, ""), "c11=look c99=look\nc11=-std:c11 c99=-std:c11\nc11= c99=\nc11= c99=\n");
}

/// The temp folder has forward slashes in the shell, whatever started it:
/// a path in it survives eval (FFmpeg's configure). Programs get what
/// Windows gives them.
#[test]
fn temp_folder_survives_eval() {
    let root = tmp("organic-temp");
    let native = root.to_string_lossy().replace('/', "\\");
    let out = Command::new(env!("CARGO_BIN_EXE_qpsh"))
        .args(["-c", "eval d=$TMPDIR e=$TEMP; echo \"$d $e\"; cmd.exe /c 'echo %TEMP% %TMP%'; JAVA_HOME=/c/jdk cmd.exe /c 'echo %JAVA_HOME%'"])
        .env("TMPDIR", &native)
        .env("TEMP", &native)
        .env("TMP", &native)
        .output()
        .unwrap();
    let got = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
    assert_eq!(got, format!("{0} {0}\n{native} {native}\nC:/jdk\n", slash(&root)));
}

/// conda-forge's harfbuzz.pc asks for glib-2.0 privately, a module of a
/// package it doesn't depend on: that doesn't make harfbuzz missing. A
/// public requirement, --static and files outside conda stay strict.
#[test]
fn split_conda_packages_are_found() {
    let root = tmp("organic-split");
    let (env, other) = (root.join("env"), root.join("other/lib/pkgconfig"));
    let pc = env.join("Library/lib/pkgconfig");
    for d in [&env.join("conda-meta"), &pc, &other] {
        std::fs::create_dir_all(d).unwrap();
    }
    for (dir, name, needs) in [(&pc, "hb", "Requires.private: zz-glib >= 2"), (&pc, "cairo-g", "Requires: zz-glib"), (&other, "plain", "Requires.private: zz-glib")] {
        std::fs::write(dir.join(format!("{name}.pc")), format!("Name: {name}\nDescription: x\nVersion: 1\nLibs: -l{name}\n{needs}\n")).unwrap();
    }
    let out = qpsh(
        "export PKG_CONFIG_LIBDIR=\"$PWD/env/Library/lib/pkgconfig;$PWD/other/lib/pkgconfig\"\n\
         pkg-config --libs hb; pkg-config --exists hb; echo $?\n\
         for a in '--static hb' cairo-g plain; do pkg-config --exists $a; echo \"$a $?\"; done",
        &root,
    );
    assert_eq!(out, "-lhb\n0\n--static hb 1\ncairo-g 1\nplain 1\n");

    // A package without a .pc file is found by its record.
    std::fs::write(env.join("conda-meta/zz-img-3.0.6-h1_0.json"), r#"{"name":"zz-img","version":"3.0.6","files":["Library/include/zzimg.h","Library/lib/zz-img.lib"]}"#).unwrap();
    let out = qpsh("export PKG_CONFIG_LIBDIR=\"$PWD/env/Library/lib/pkgconfig\"; pkg-config --modversion --libs --cflags 'zz-img >= 2.7'; pkg-config --exists 'zz-img >= 4'; echo $?", &root);
    let lib = slash(&env.join("Library"));
    assert_eq!(out.lines().map(|l| l.trim_end()).collect::<Vec<_>>(), ["3.0.6", &format!("-I{lib}/include -L{lib}/lib -lzz-img"), "1"]);
}

/// A compiler that isn't here is replaced by a similar one only within its
/// family: g++ next to a real gcc never becomes LLVM's clang++.
#[test]
fn substitutes_stay_in_the_family() {
    let root = tmp("organic-substitutes");
    for (dir, names) in [("llvm", &["clang", "clang++", "flang"][..]), ("mingw", &["gcc"][..])] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        for n in names {
            std::fs::write(root.join(dir).join(format!("{n}.exe")), "").unwrap();
        }
    }
    let out = qpsh(
        "unset CC CXX FC; R=$PWD; PATH=$R/llvm\n\
         for c in gcc g++ gfortran; do command -v $c; done; CC=gcc; command -v g++\n\
         PATH=$R/mingw:$R/llvm; for c in cc g++ gfortran; do command -v $c || echo \"no $c\"; done\n\
         CC=clang; command -v g++",
        &root,
    );
    let r = slash(&root);
    assert_eq!(out.replace(&r, "R"), "R/llvm/clang.exe\nR/llvm/clang++.exe\nR/llvm/flang.exe\nR/llvm/clang++.exe\nR/mingw/gcc.exe\nno g++\nno gfortran\nR/llvm/clang++.exe\n");
}

/// Paths with spaces work in `cc $(pkg-config ...)`: they are given by
/// their short names, where the drive has them.
#[test]
fn pkg_config_paths_with_spaces() {
    let root = tmp("organic-spaces");
    let dir = root.join("Program Files (x86)/lib/pkgconfig");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("sp.pc"), "prefix=${pcfiledir}/../..\nName: sp\nDescription: x\nVersion: 1\nLibs: -L\"${prefix}/lib\" \"${prefix}/lib/sp.lib\" \"-L/not here/x\"\n").unwrap();
    std::fs::write(root.join("Program Files (x86)/lib/sp.lib"), "").unwrap();
    let out = qpsh("export PKG_CONFIG_LIBDIR=\"$PWD/Program Files (x86)/lib/pkgconfig\"; set -- $(pkg-config --libs sp); test -f \"$2\" && test -d \"${1#-L}\" && echo \"split $#\"; pkg-config --libs sp", &root);
    if qcore::spaceless_path(&slash(&dir)).is_none() {
        return; // no short names on this drive
    }
    assert!(out.starts_with("split 4\n"), "{out}");
    assert!(out.contains("-L/not\\ here/x"), "{out}");
}

/// Until 0.2.2, organic's own folder was in %LOCALAPPDATA%.
#[test]
fn organic_moves_to_the_home_folder() {
    let root = tmp("organic-home");
    let (home, local) = (root.join("home"), root.join("home/AppData/Local"));
    let lib = root.join("proj/.organic/env/Library");
    std::fs::create_dir_all(lib.join("bin")).unwrap();
    std::fs::create_dir_all(root.join("empty")).unwrap();
    std::fs::write(root.join("proj/organic.toml"), "[dependencies]\n").unwrap();
    let old = local.join("organic");
    let tool = old.join("global/env/Library/bin/greet");
    std::fs::create_dir_all(tool.parent().unwrap()).unwrap();
    std::fs::write(&tool, "#!/bin/sh\necho hello\n").unwrap();
    let run = |script: &str, home_is: Option<&Path>| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_qpsh"));
        c.args(["-c", script]).current_dir(&root).env("PATH", "C:/Windows/System32").env("USERPROFILE", &home).env("LOCALAPPDATA", &local).env_remove("ORGANIC_HOME").env_remove("ORGANIC_PREFIX");
        if let Some(h) = home_is {
            c.env("ORGANIC_HOME", h);
        }
        let out = c.output().unwrap();
        (String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr)).replace("\r\n", "\n")
    };
    // What a version before it did: a project allowed, a global tool there.
    run("cd proj; organic allow", Some(&old));
    assert!(old.join("trusted").is_file());
    let new = slash(&home.join(".qpsh/organic"));
    let used = "greet; command -v greet; cd proj; case $PATH in *proj*Library*) echo used;; esac";
    assert_eq!(run(used, None), format!("hello\n{new}/global/env/Library/bin/greet\nused\n"));
    assert!(!old.exists());
    // The installer does it as well, and says nothing about it.
    std::fs::rename(home.join(".qpsh/organic"), &old).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_qpsh")).arg("--install").env("USERPROFILE", &home).env("LOCALAPPDATA", &local).env_remove("ORGANIC_HOME").output().unwrap();
    assert!(out.status.success() && !old.exists() && home.join(".qpsh/organic/trusted").is_file(), "{}", String::from_utf8_lossy(&out.stdout));
    assert_eq!(run(used, None), format!("hello\n{new}/global/env/Library/bin/greet\nused\n"));
    std::fs::remove_dir_all(&root).unwrap();
}

/// A library that is installed on the PC is used where it is, and said to be
/// older when the project asks for a newer one.
#[test]
fn installed_libraries_are_used() {
    let root = tmp("organic-installed");
    let sdk = root.join("some sdk");
    for (f, t) in [
        ("include/madeup.h", "#define MADEUP 104\n"),
        ("lib/madeup.lib", ""),
        ("lib/cmake/MadeUp/MadeUpConfig.cmake", ""),
        ("lib/cmake/MadeUp/MadeUpConfigVersion.cmake", "set(PACKAGE_VERSION \"1.4.2\")\n"),
    ] {
        std::fs::create_dir_all(sdk.join(f).parent().unwrap()).unwrap();
        std::fs::write(sdk.join(f), t).unwrap();
    }
    // (No index can be had: this needs none.)
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("vcpkg-ports.txt"), "zlib").unwrap();
    let project = |name: &str, least: &str| {
        let p = root.join(name);
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("CMakeLists.txt"), format!("set(least {least})\nfind_package(MadeUp ${{least}} REQUIRED)\n")).unwrap();
        std::fs::write(p.join("organic.toml"), "[organic]\nchannel = \"https://nowhere.invalid/ch\"\n").unwrap();
        p
    };
    let run = |dir: &Path, s: &str| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_qpsh"));
        for v in ["PKG_CONFIG_PATH", "CMAKE_PREFIX_PATH", "CONDA_PREFIX", "VCPKG_ROOT", "ORGANIC_PREFIX", "INCLUDE", "LIB", "CXX", "ORGANIC_TOOLCHAIN", "ORGANIC_BLOCKED"] {
            c.env_remove(v);
        }
        let out = c.args(["-c", s]).current_dir(dir).env("CC", "cl").env("ORGANIC_HOME", &home).env("MADEUP_ROOT", &sdk).output().unwrap();
        (String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)).replace("\r\n", "\n")
    };
    let at = slash(&sdk);
    let (new, old) = (project("new", "1.2"), project("old", "1.9"));
    let out = run(&new, "organic add madeup");
    assert!(out.contains(&format!("organic: MadeUp 1.4.2 is installed in {at}: using it (--conda gets one from conda-forge)\n")), "{out}");
    let out = run(&new, "echo \"$CMAKE_PREFIX_PATH\"; echo \"$INCLUDE\"; organic");
    assert!(out.contains(&at) && out.contains(&format!("installed madeup       {at}  (on this PC, active)\n")), "{out}");
    // Older than it should be, and nobody has another: a word, and on it goes.
    let out = run(&old, "organic add madeup");
    assert!(out.contains(&format!("organic: MadeUp 1.4.2 is installed in {at}: using it, although this project asks for 1.9 or newer\n")), "{out}");
    run(&new, "organic remove madeup");
    assert!(!run(&new, "echo \"$CMAKE_PREFIX_PATH\"").contains(&at));
    // What a gcc brings along (Strawberry Perl's) is for that one, not for others.
    std::fs::create_dir_all(sdk.join("bin")).unwrap();
    std::fs::write(sdk.join("bin/gcc.exe"), "").unwrap();
    let out = run(&new, "organic add madeup");
    assert!(!out.contains("is installed in"), "{out}");
}

/// A qpsh.exe that isn't installed has no pkg-config.exe next to it: ninja, CMake
/// and Meson get one all the same. (Windows' where.exe plays ninja and looks for it.)
#[test]
fn build_tools_get_a_pkg_config() {
    let root = tmp("organic-pkg-config");
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(system.join("where.exe"), bin.join("ninja.exe")).unwrap();
    let run = |s: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_qpsh")).args(["-c", s]).current_dir(&root).env("PATH", format!("{};{}", bin.display(), system.display())).env("ORGANIC_HOME", root.join("home")).env("QPSH_AUTO_ENV", "0").env_remove("PKG_CONFIG").output().unwrap();
        (String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)).replace("\r\n", "\n").replace('\\', "/")
    };
    let made = slash(&root.join("home/bin/pkg-config.exe"));
    assert_eq!(run("ninja pkg-config; echo \"$PATH\" | grep -c home"), format!("{made}\n0\n"));
    assert_eq!(run("\"$(ninja pkg-config)\" --atleast-pkgconfig-version 0.9; echo $?"), "0\n");
    assert_eq!(run("PKG_CONFIG=x ninja pkg-config 2> /dev/null; echo $?"), "1\n");
    // Somebody's own is left alone; Strawberry Perl's, which Meson refuses, comes after ours.
    std::fs::write(bin.join("pkg-config.bat"), "@exit /b 1\n").unwrap();
    assert_eq!(run("ninja pkg-config"), format!("{}\n", slash(&bin.join("pkg-config.bat"))));
    std::fs::write(bin.join("perl.exe"), "").unwrap();
    assert_eq!(run("ninja pkg-config"), format!("{made}\n{}\n", slash(&bin.join("pkg-config.bat"))));
    // `uv tool run ... meson`, which is how organic's own builds start it.
    std::fs::copy(system.join("where.exe"), bin.join("uv.exe")).unwrap();
    assert_eq!(run("uv pkg-config no-1 no-2 no-3 no-4 meson 2> /dev/null | head -n 1"), format!("{made}\n"));
}
