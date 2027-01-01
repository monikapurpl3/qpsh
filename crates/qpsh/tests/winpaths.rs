//! Windows text and paths: non-ASCII file names through qpsh's tools and
//! native programs, paths over MAX_PATH, scripts with a byte order mark or
//! in UTF-16.

use std::path::{Path, PathBuf};
use std::process::Command;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join("qpsh-winpaths-tests").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn qpsh(script: &str, cwd: &Path) -> (String, i32) {
    let out = Command::new(env!("CARGO_BIN_EXE_qpsh")).args(["-c", script]).current_dir(cwd).output().unwrap();
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    (s.replace("\r\n", "\n"), out.status.code().unwrap_or(-1))
}

#[test]
fn non_ascii_names() {
    let d = tmp("names");
    let script = r#"
names=('čćžšđ.txt' 'Ünïcödé file.txt' '日本語.txt' '😀 emoji.txt')
mkdir uni && for n in "${names[@]}"; do printf 'in %s\n' "$n" > "uni/$n"; done
n=0; for f in uni/*; do [ -f "$f" ] && n=$((n+1)); done; echo "glob $n"
find uni -name '日*'
grep -rl 'in 😀' uni
tar cf u.tar uni && mkdir t && tar xf u.tar -C t && diff -r uni t/uni && echo "tar same"
printf 'all: out_ž.txt\nout_ž.txt: uni/čćžšđ.txt\n\tcp "$<" "$@"\n' > Makefile && make -s && cat out_ž.txt
cmd /d /c type "uni\日本語.txt"
cmd /d /c dir /b uni | sort
"#;
    let (out, code) = qpsh(script, &d);
    let want = "glob 4\nuni/日本語.txt\nuni/😀 emoji.txt\ntar same\nin čćžšđ.txt\nin 日本語.txt\nÜnïcödé file.txt\nčćžšđ.txt\n日本語.txt\n😀 emoji.txt\n";
    assert_eq!(out, want);
    assert_eq!(code, 0);
}

/// Programs of Git's (or MSYS2's) Unix environment append with `>>`, together
/// with others, and get /dev/null by its name.
#[test]
fn msys_programs() {
    let Some(bin) = ["C:/Program Files/Git/usr/bin", "C:/msys64/usr/bin"].into_iter().find(|d| Path::new(d).join("cat.exe").is_file()) else { return };
    let d = tmp("msys");
    let (out, code) = qpsh(&format!("B='{bin}'; echo one | \"$B/cat.exe\" >> f; {{ echo two; echo three | \"$B/cat.exe\"; echo four; }} >> f; echo err | \"$B/cat.exe\" /dev/null - none >> f 2>&1; cat f"), &d);
    assert!(out.starts_with("one\ntwo\nthree\nfour\nerr\n") && out.contains("none: No such file"), "{out}");
    assert_eq!((code, out.lines().count()), (0, 6), "{out}");
}

/// `exec` in a Windows perl starts the program and ends perl at once; the
/// command is over when that program is, with its status.
#[test]
fn perl_that_execs() {
    let d = tmp("perl-exec");
    if qpsh("QPSH_AUTO_PERL=0 type -p perl", &d).1 != 0 {
        eprintln!("skipped: no perl for Windows on PATH");
        return;
    }
    let script = r#"export QPSH_AUTO_PERL=0; perl -e 'exec "cmd", "/d", "/c", "ping -n 2 127.0.0.1 > nul & echo done & exit 5"'; echo "$?""#;
    assert_eq!(qpsh(script, &d).0.replace(" \n", "\n"), "done\n5\n");
}

/// clang writes `a\b.h` in its dependency files. It is the same file as
/// `a/b.h`, and in a recipe the backslash would be lost.
#[test]
fn backslashes_in_dependency_files() {
    let d = tmp("depfile");
    let script = r#"
mkdir sub; echo 1 > sub/b.h; echo x > a.c
printf 'a.o: a.c\n\tcat $^ > $@\nsub/b.h:\n\t@echo wrong\n-include a.d\n' > Makefile
printf 'a.o: a.c sub\\b.h \\\n  .\\sub\\b.h\n' > a.d; cat a.d
touch -d '-1 min' a.c sub/b.h; make; make; touch -d '-30 sec' a.o; touch sub/b.h; make
"#;
    let (out, code) = qpsh(script, &d);
    assert_eq!(out, "a.o: a.c sub\\b.h \\\n  .\\sub\\b.h\ncat a.c sub/b.h > a.o\nmake: 'a.o' is up to date.\ncat a.c sub/b.h > a.o\n");
    assert_eq!(code, 0);
}

#[test]
fn long_paths() {
    let d = tmp("long");
    let script = r#"
d=long; for i in $(seq 1 25); do d="$d/directory_level_$i"; done
mkdir -p "$d" && cd "$d" && echo "deep ${#PWD}" | sed 's/[0-9][0-9][0-9]/N/'
printf 'out.txt: in.txt\n\tcp in.txt out.txt\n' > Makefile && echo a > in.txt && make -s && make
chmod +x out.txt && ls -l out.txt | cut -c1-10
cd - > /dev/null && tar cf l.tar long && mkdir x && tar xf l.tar -C x && cat "x/$d/out.txt"
find long -name out.txt | wc -l
cd "$d" && cmd /d /c cd
"#;
    let (out, code) = qpsh(script, &d);
    let mut lines = out.lines();
    assert_eq!(lines.next(), Some("deep N"));
    assert_eq!(lines.next(), Some("make: 'out.txt' is up to date."));
    assert_eq!(lines.next(), Some("-rwxr-xr-x"));
    assert_eq!(lines.next(), Some("a"));
    assert_eq!(lines.next(), Some("1"));
    // A native program can't have a working directory this long (unless
    // the drive gives it a short enough 8.3 name): either it ran there, or
    // qpsh says why it didn't.
    let last = lines.next().unwrap_or("");
    assert!(last.contains("DIRECT~") || last.contains("Windows allows a program's working directory 258"), "{out}");
    let _ = code;
}

#[test]
fn scripts_with_bom_or_utf16() {
    let d = tmp("bom");
    std::fs::write(d.join("bom.sh"), b"\xEF\xBB\xBFecho bom \xC4\x8D\n").unwrap();
    std::fs::write(d.join("bomsb.sh"), b"\xEF\xBB\xBF#!/bin/sh\necho shebang\n").unwrap();
    let mut u16 = vec![0xFF, 0xFE];
    for c in "echo utf16 č\n".encode_utf16() {
        u16.extend_from_slice(&c.to_le_bytes());
    }
    std::fs::write(d.join("u16.sh"), u16).unwrap();
    std::fs::write(d.join("x.awk"), b"\xEF\xBB\xBF{ print \"awk\", $0 }\n").unwrap();
    std::fs::write(d.join("x.sed"), b"\xEF\xBB\xBFs/^/sed /\n").unwrap();
    let (out, code) = qpsh("sh ./bom.sh; ./bom.sh; . ./bom.sh; ./bomsb.sh; ./u16.sh; sh u16.sh; echo x | awk -f x.awk; echo x | sed -f x.sed", &d);
    assert_eq!(out, "bom č\nbom č\nbom č\nshebang\nutf16 č\nutf16 č\nawk x\nsed x\n");
    assert_eq!(code, 0);
}

/// Characters Windows doesn't allow in names (`:` `*` `?` `"` `<` `>` `|`)
/// are stored as U+F000 plus the character, as Cygwin and MSYS2 do: scripts
/// can make and use such files, and native programs see the stand-ins.
#[test]
fn reserved_characters_in_names() {
    let d = tmp("reserved");
    let script = r#"
ts='build-10:30:00.log'
echo hello > "$ts" && echo more >> "$ts" && wc -l < "$ts"
[ -f "$ts" ] && echo "test ok"
mkdir 'a:b' 'q?x' && touch 'a:b/in"side' 'q?x/p|r' 'star*' '<lt>'
for f in *; do printf '[%s]' "$f"; done; echo
find a:b q?x | sort | tr '\n' ' '; echo
cp "$ts" c:1 && mv c:1 c:2 && cat c:2 | head -1 && rm c:2
tar cf ../r.tar a:b && tar tf ../r.tar | sort | tr '\n' ' '; echo
mkdir x && tar xf ../r.tar -C x && ls x/a:b
(cd a:b && pwd | sed 's|.*/||' && ls)
cmd /d /c dir /b 'a?b' | od -An -tx1 | tr -s ' \n' ' '; echo
"#;
    let (out, code) = qpsh(script, &d);
    let want = "2\ntest ok\n[<lt>][a:b][build-10:30:00.log][q?x][star*]\na:b a:b/in\"side q?x q?x/p|r \nhello\na:b/ a:b/in\"side \nin\"side\na:b\nin\"side\n 61 ef 80 ba 62 0d 0a \n";
    assert_eq!(out, want);
    assert_eq!(code, 0);
}

/// With IFS=: a list of Windows paths splits into the paths: a drive's
/// colon (C:/, D:\) is part of the field.
#[test]
fn colon_lists_keep_drives() {
    let d = tmp("ifs");
    let script = r#"
l='C:/a b:D:\x:/usr/lib:c:rel'
IFS=:; for p in $l; do printf '<%s>' "$p"; done; echo
read -ra a <<< "$l"; printf '[%s]' "${a[@]}"; echo
IFS=: read -r one two rest <<< 'E:/w:x:F:/v:tail'; echo "$one|$two|$rest"
x='a:b'; for f in $x; do printf '{%s}' "$f"; done; echo
# curl's configure looks through "$PATH:/usr/bin:/usr/local/bin".
IFS=';'; for l in 'C:/a b;D:/gcc/bin:/usr/bin:/usr/local/bin;E:/z' 'x:/y;http://h:/z;C:/u' 'C:/q'; do for p in $l; do printf '<%s>' "$p"; done; echo; done
"#;
    let (out, code) = qpsh(script, &d);
    let want = "<C:/a b><D:\\x></usr/lib><c><rel>\n[C:/a b][D:\\x][/usr/lib][c][rel]\nE:/w|x|F:/v:tail\n{a}{b}\n<C:/a b><D:/gcc/bin></usr/bin></usr/local/bin><E:/z>\n<x:/y><http://h:/z><C:/u>\n<C:/q>\n";
    assert_eq!(out, want);
    assert_eq!(code, 0);
}

/// A command line over Windows' 32 KB fails as in bash, and xargs splits it.
#[test]
fn too_many_arguments() {
    let script = "C:/Windows/System32/whoami.exe $(seq 10000); echo $?; seq 10000 | xargs C:/Windows/System32/whoami.exe 2> /dev/null; echo $?";
    let (out, _) = qpsh(script, &tmp("arguments"));
    assert!(out.starts_with("126\n123\n") && out.contains("whoami.exe: Argument list too long"), "{out}");
}

/// MSYS2-style /c/... paths work in patterns as they do as paths, and the
/// matches keep the pattern's spelling.
#[test]
fn drive_paths_in_globs() {
    let d = tmp("driveglob");
    let script = r#"
a=(/c/Windows/System32/*.dll); b=(C:/Windows/System32/*.dll)
[[ ${#a[@]} -gt 10 && ${#a[@]} == "${#b[@]}" && ${a[0]} == /c/Windows/System32/* ]] && echo same
echo /c/Win*/System32/notepad.ex?
"#;
    let (out, code) = qpsh(script, &d);
    assert_eq!(out, "same\n/c/Windows/System32/notepad.exe\n");
    assert_eq!(code, 0);
}

/// Started without any console (a service, a GUI program, a detached
/// parent), qpsh gives native programs a hidden UTF-8 console: their
/// non-ASCII output isn't in the legacy code page, and the shell's own
/// stdout and stderr still go where they went.
#[test]
fn no_console_parent() {
    use std::os::windows::process::CommandExt;
    let d = tmp("noconsole");
    std::fs::create_dir_all(d.join("u")).unwrap();
    std::fs::write(d.join("u/čćž.txt"), "").unwrap();
    std::fs::write(d.join("u/日本.txt"), "").unwrap();
    const DETACHED_PROCESS: u32 = 0x8;
    let out = Command::new(env!("CARGO_BIN_EXE_qpsh"))
        .args(["-c", "cmd /d /c dir /b u | sort; echo err >&2"])
        .current_dir(&d)
        .creation_flags(DETACHED_PROCESS)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"), "čćž.txt\n日本.txt\n");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "err\n");
}

/// Several qpsh processes in one console (a parallel build starting `sh`):
/// one that exits must not take UTF-8 away from those still running, and
/// the last one puts the console's code page back.
#[test]
fn console_shared_by_several_qpsh() {
    use std::os::windows::process::CommandExt;
    let d = tmp("sharedconsole");
    std::fs::create_dir_all(d.join("u")).unwrap();
    std::fs::write(d.join("u/čćž.txt"), "").unwrap();
    let q = env!("CARGO_BIN_EXE_qpsh");
    // The long one starts first, short ones come and go, then it lists.
    std::fs::write(
        d.join("t.cmd"),
        format!(
            "@echo off\r\nchcp 850 >nul\r\nchcp > before.txt\r\n\
             start /b \"\" \"{q}\" -c \"sleep 0.6; cmd /d /c dir /b u > long.txt; touch done\"\r\n\
             for /l %%i in (1,1,6) do \"{q}\" -c \"cmd /d /c dir /b u > short%%i.txt\"\r\n\
             :wait\r\nif not exist done goto wait\r\n\"{q}\" -c \"sleep 0.3\"\r\nchcp > after.txt\r\n"
        ),
    )
    .unwrap();
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let st = Command::new("cmd").args(["/d", "/c", ".\\t.cmd"]).current_dir(&d).creation_flags(CREATE_NO_WINDOW).status().unwrap();
    assert!(st.success());
    let read = |n: &str| String::from_utf8_lossy(&std::fs::read(d.join(n)).unwrap()).trim().to_string();
    assert_eq!(read("long.txt"), "čćž.txt");
    for i in 1..=6 {
        assert_eq!(read(&format!("short{i}.txt")), "čćž.txt", "short {i}");
    }
    assert!(read("before.txt").contains("850"));
    assert_eq!(read("after.txt"), read("before.txt"));
}

/// The same with the first qpsh leaving first, and with one that is killed
/// and can't put anything back: the next one does.
#[test]
fn console_after_first_one_leaves_or_is_killed() {
    use std::os::windows::process::CommandExt;
    let d = tmp("consoleorder");
    std::fs::create_dir_all(d.join("u")).unwrap();
    std::fs::write(d.join("u/čćž.txt"), "").unwrap();
    let q = env!("CARGO_BIN_EXE_qpsh");
    std::fs::write(
        d.join("t.cmd"),
        format!(
            "@echo off\r\nchcp 850 >nul\r\nchcp > before.txt\r\n\
             start /b \"\" \"{q}\" -c \"sleep 0.2\"\r\n\
             \"{q}\" -c \"sleep 0.5; cmd /d /c dir /b u > second.txt\"\r\nchcp > after.txt\r\n\
             \"{q}\" -c \"taskkill /f /pid $$ >/dev/null; sleep 5\"\r\nchcp > killed.txt\r\n\
             \"{q}\" -c true\r\nchcp > next.txt\r\n"
        ),
    )
    .unwrap();
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let st = Command::new("cmd").args(["/d", "/c", ".\\t.cmd"]).current_dir(&d).creation_flags(CREATE_NO_WINDOW).status().unwrap();
    assert!(st.success());
    let read = |n: &str| String::from_utf8_lossy(&std::fs::read(d.join(n)).unwrap()).trim().to_string();
    assert_eq!(read("second.txt"), "čćž.txt");
    assert!(read("before.txt").contains("850"));
    assert_eq!(read("after.txt"), read("before.txt"));
    assert!(read("killed.txt").contains("65001"));
    assert_eq!(read("next.txt"), read("before.txt"));
}

/// What an argument of a batch file holds is never a command, nor replaced.
/// libtool's function that makes a path absolute, in short: it takes a component off the
/// front as long as there is one. With C:/x it never ended (every link with -bindir).
#[test]
fn libtool_and_drives() {
    let d = tmp("libtool");
    let script = r#"
func_normal_abspath () {
    func_normal_abspath_result=
    func_normal_abspath_tpath=$1
    case $func_normal_abspath_tpath in /*) ;; *) func_normal_abspath_tpath=`pwd`/$func_normal_abspath_tpath ;; esac
    n=0
    while test -n "$func_normal_abspath_tpath" && test $n -lt 50; do
        n=$((n + 1))
        part=`echo "$func_normal_abspath_tpath" | sed 's|^/*\([^/]*\).*$|\1|'`
        func_normal_abspath_tpath=`echo "$func_normal_abspath_tpath" | sed 's|^/[^/]*||'`
        test -z "$part" || func_normal_abspath_result="$func_normal_abspath_result/$part"
    done
}
for p in C:/a/b/ 'd:\x\y' /usr/lib; do func_normal_abspath "$p"; echo "$func_normal_abspath_result"; done
func_normal_abspath sub/x; test "$func_normal_abspath_result" = "$PWD/sub/x" && echo same
"#;
    assert_eq!(qpsh(script, &d).0, "C:/a/b\nd:/x/y\n/usr/lib\nsame\n");
}

/// sed, grep and awk take CR LF for a line end, as MSYS2's do, unless a pattern or an
/// option asks for the CR; the other tools keep it.
#[test]
fn crlf_is_a_line_end() {
    let d = tmp("crlf");
    std::fs::write(d.join("c.txt"), "one\r\ntwo\r\n").unwrap();
    std::fs::write(d.join("mixed.txt"), "one\r\ntwo\n").unwrap();
    std::fs::write(d.join("bin"), "\0one\r\ntwo\r\n").unwrap();
    std::fs::write(d.join("s.sed"), "s/one$/1/\r\ns/two$/2/\r\n").unwrap();
    let show = |script: &str| qpsh(script, &d).0.replace('\r', "~").replace('\n', "|");
    // (`qpsh` above makes CR LF an LF, so the output goes through tr.)
    for (script, want) in [
        ("sed 's/e$/E/' c.txt | tr '\\r' '~'", "onE|two|"),
        ("sed 's/e$/E/' < c.txt | tr '\\r' '~'", "onE|two|"),
        ("sed -f s.sed c.txt | tr '\\r' '~'", "1|2|"),
        ("echo x | sed 'r c.txt' | tr '\\r' '~'", "x|one|two|"),
        ("sed -b 's/e$/E/' c.txt | tr '\\r' '~'", "one~|two~|"),
        ("sed 's/\\r$/!/' c.txt | tr '\\r' '~'", "one!|two!|"),
        // (To remove one isn't to look for it.)
        ("sed 's/\\r$//; s/e$/E/' c.txt | tr '\\r' '~'", "onE|two|"),
        ("sed -n 's/\\r$//p' mixed.txt", "one|"),
        ("awk '{sub(/\\r$/, \"\"); getline x; print $0 x}' c.txt | tr '\\r' '~'", "onetwo|"),
        ("sed 's/$/\\r/' c.txt | tr '\\r' '~'", "one~|two~|"),
        ("sed 's/one/1/' bin | tr '\\r\\0' '~0'", "01~|two~|"),
        ("grep 'e$' c.txt | tr '\\r' '~'", "one|"),
        ("grep -c $'\\r' c.txt", "2|"),
        ("grep -cP '\\r$' c.txt", "2|"),
        ("grep -U one c.txt | tr '\\r' '~'", "one~|"),
        ("grep -b two c.txt | tr '\\r' '~'", "5:two~|"),
        ("awk '{print length}' c.txt", "3|3|"),
        ("cat c.txt | awk '/e$/' | tr '\\r' '~'", "one|"),
        ("awk -v BINMODE=3 '{print length}' c.txt", "4|4|"),
        ("awk '/\\r$/{n++} END{print n}' c.txt", "2|"),
        ("awk -v 'RS=\\r\\n' '{print length}' c.txt", "3|3|"),
        ("awk '{sub(\"\\r\", \"!\")} 1' c.txt", "one!|two!|"),
        ("awk -v 'ORS=\\r\\n' 1 c.txt | tr '\\r' '~'", "one~|two~|"),
        ("QPSH_KEEPCR=1 awk '{print length}' c.txt", "4|4|"),
        ("cut -c1- c.txt | tr '\\r' '~'", "one~|two~|"),
        // Edited files keep the line ends they have.
        ("cp c.txt e.txt; sed -i 's/e$/E/; $a end' e.txt; tr '\\r' '~' < e.txt", "onE~|two~|end~|"),
        ("cp c.txt e.txt; sed -i 's/\\r$//' e.txt; tr '\\r' '~' < e.txt", "one|two|"),
        ("cp mixed.txt e.txt; sed -i 's/e$/E/' e.txt; tr '\\r' '~' < e.txt", "onE|two|"),
    ] {
        assert_eq!(show(script), want, "{script}");
    }
}

/// What a batch file such as vcvars64.bat sets is taken over, and nothing else changes:
/// configure exports a variable that is a newline, and lost it when Visual Studio's
/// environment was loaded while it ran.
#[test]
fn environment_of_batch_files() {
    let d = tmp("batenv");
    std::fs::write(d.join("set.bat"), "@set NEW=from the batch file\r\n@set CHANGED=after\r\n@set GONE=\r\n").unwrap();
    let script = r#"
export nl=$'\n' two=$'a\nb=c' EMPTY= CHANGED=before GONE=x KEPT='a=b "c" %d%'
f() { local x=1; echo "f $x"; }; export -f f
for i in cached not; do
    (batenv ./set.bat; echo "<$nl> <$two> <$EMPTY> <${EMPTY+set}> <$CHANGED> <${GONE-unset}> <$KEPT> <$NEW> <${b-unset}>"; sh -c 'f; echo "<$nl>"')
done
"#;
    let out = Command::new(env!("CARGO_BIN_EXE_qpsh")).args(["-c", script]).current_dir(&d).env("LOCALAPPDATA", d.join("cache")).output().unwrap();
    let once = "<\n> <a\nb=c> <> <set> <after> <unset> <a=b \"c\" %d%> <from the batch file> <unset>\nf 1\n<\n>\n";
    let got = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
    assert_eq!(got, format!("{once}{once}"), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn arguments_of_batch_files() {
    let d = std::env::temp_dir().join("qpsh-winpaths-tests").join("batch");
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    // It hands its arguments on, as npm's and code's do.
    std::fs::write(d.join("t.cmd"), format!("@\"{}\" -c \"for a; do echo \\\"$a\\\"; done\" x %*\r\n", env!("CARGO_BIN_EXE_qpsh"))).unwrap();
    let args = ["%CMDCMDLINE:~-1%&echo RUN", "x\" & echo RUN & \"", "%PATHEXT%", "100%", "%%a%%", "a\\", "a b\\", "a\\\"b", "a^b!c", "(a)|b>c", "a;b,c=d", "", "\t", "\"", "a&b"];
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_qpsh")).args(["-c", "./t.cmd \"$@\"", "x"]).args(args).current_dir(&d).output().unwrap();
    let got = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
    assert_eq!(got.lines().collect::<Vec<_>>(), args, "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::remove_dir_all(&d).unwrap();
}

/// A DLL next to the program isn't taken for the system's: in a folder with
/// downloads anything can be there.
#[test]
fn dlls_come_from_windows() {
    let d = std::env::temp_dir().join("qpsh-winpaths-tests").join("dlls");
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_qpsh"), d.join("qpsh.exe")).unwrap();
    for n in ["winhttp.dll", "bcrypt.dll", "bcryptprimitives.dll", "advapi32.dll", "user32.dll", "version.dll"] {
        std::fs::write(d.join(n), "not a DLL").unwrap();
    }
    let out = std::process::Command::new(d.join("qpsh.exe")).args(["-c", "echo $((6 * 7)); echo x | sha256sum; id -u; organic add https://127.0.0.1:9/x-1.tar.gz --yes; echo end"]).current_dir(&d).env("ORGANIC_HOME", d.join("organic")).output().unwrap();
    // (bcrypt, advapi32 and winhttp are loaded for the last three.)
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.starts_with("42\n73cb3858") && said.ends_with("\nend\n"), "{said} {:?} {}", out.status, String::from_utf8_lossy(&out.stderr));
    std::fs::remove_dir_all(&d).unwrap();
}
