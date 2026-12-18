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
