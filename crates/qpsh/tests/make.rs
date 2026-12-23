//! make regression tests: every case in `crates/qmake/tests/cases.txt`
//! runs through the qpsh binary and its output is compared with the
//! expected output recorded from GNU make.
//!
//! Re-record the expected output with GNU make (MSYS2):
//!     QMAKE_BLESS=C:/msys64/usr/bin/bash.exe cargo test -p qpsh --test make
//! Run a single case: QMAKE_CASE=name cargo test -p qpsh --test make
//!
//! Case file format:
//!     === name
//!     cmd: make -k all            (shell command, default `make`)
//!     --- Makefile                (a file; lines starting with `>` start with a tab)
//!     ...
//!     --- expect                  (combined stdout+stderr, then `[exit N]`)
//!     ...

use std::path::{Path, PathBuf};
use std::process::Command;

struct Case {
    name: String,
    cmd: String,
    files: Vec<(String, String)>,
    expect: Option<String>,
}

fn cases_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../qmake/tests/cases.txt")
}

fn parse(text: &str) -> Vec<Case> {
    let mut out: Vec<Case> = Vec::new();
    let mut cur_file: Option<(String, String)> = None;
    let flush = |out: &mut Vec<Case>, cur: &mut Option<(String, String)>| {
        if let (Some((n, body)), Some(c)) = (cur.take(), out.last_mut()) {
            if n == "expect" {
                c.expect = Some(body);
            } else {
                c.files.push((n, body));
            }
        }
    };
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("=== ") {
            flush(&mut out, &mut cur_file);
            out.push(Case { name: name.trim().to_string(), cmd: "make".into(), files: vec![], expect: None });
        } else if let Some(f) = line.strip_prefix("--- ") {
            flush(&mut out, &mut cur_file);
            cur_file = Some((f.trim().to_string(), String::new()));
        } else if let Some((_, body)) = cur_file.as_mut() {
            let l = match line.strip_prefix('>') {
                Some(rest) => format!("\t{}", rest.strip_prefix(' ').unwrap_or(rest)),
                None => line.to_string(),
            };
            body.push_str(&l);
            body.push('\n');
        } else if let Some(c) = line.strip_prefix("cmd: ") {
            if let Some(case) = out.last_mut() {
                case.cmd = c.to_string();
            }
        }
    }
    flush(&mut out, &mut cur_file);
    out
}

fn render(cases: &[Case]) -> String {
    let mut s = String::new();
    for (i, c) in cases.iter().enumerate() {
        if i > 0 {
            s.push_str("\n\n\n");
        }
        s.push_str(&format!("=== {}\n", c.name));
        if c.cmd != "make" {
            s.push_str(&format!("cmd: {}\n", c.cmd));
        }
        for (n, body) in &c.files {
            s.push_str(&format!("--- {n}\n"));
            for l in body.lines() {
                match l.strip_prefix('\t') {
                    Some(rest) if n != "expect" => s.push_str(&format!("> {rest}\n")),
                    _ => {
                        s.push_str(l);
                        s.push('\n');
                    }
                }
            }
        }
        s.push_str("--- expect\n");
        s.push_str(c.expect.as_deref().unwrap_or("").trim_end());
        s.push('\n');
    }
    s
}

fn run_case(c: &Case, root: &Path, bless: Option<&str>) -> String {
    let dir = root.join(&c.name);
    // A virus scanner may still hold a file of the last run: with that left
    // behind, the case would start from the wrong state.
    for _ in 0..100 {
        if std::fs::remove_dir_all(&dir).is_ok() || !dir.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!dir.exists(), "can't remove {}", dir.display());
    std::fs::create_dir_all(&dir).unwrap();
    for (n, body) in &c.files {
        let p = dir.join(n);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, body).unwrap();
    }
    let script = format!("{} 2>&1; echo \"[exit $?]\"", c.cmd);
    let out = match bless {
        Some(bash) => {
            let usr_bin = Path::new(bash).parent().unwrap().to_string_lossy().into_owned();
            Command::new(bash)
                .arg("-c")
                .arg(&script)
                .current_dir(&dir)
                .env("PATH", format!("{usr_bin};{}", std::env::var("PATH").unwrap_or_default()))
                .env_remove("MAKEFLAGS")
                .env_remove("MAKELEVEL")
                .output()
                .unwrap()
        }
        None => Command::new(env!("CARGO_BIN_EXE_qpsh"))
            .arg("-c")
            .arg(&script)
            .current_dir(&dir)
            .env("QMAKE_PROGRESS", "0")
            .env("QPSH_AUTO_ENV", "0")
            .env("QPSH_AUTO_PERL", "0")
            .env("QMAKE_HINTS", "0")
            .env_remove("MAKEFLAGS")
            .env_remove("MAKELEVEL")
            .output()
            .unwrap(),
    };
    let mut s = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
    // GNU make built for MSYS names itself by its full path in a few
    // messages; normalise to plain `make`.
    s = s.replace("/usr/bin/make", "make");
    s.trim_end().to_string()
}

#[test]
fn make_cases() {
    let text = std::fs::read_to_string(cases_path()).unwrap().replace("\r\n", "\n");
    let mut cases = parse(&text);
    let only = std::env::var("QMAKE_CASE").ok();
    let bless = std::env::var("QMAKE_BLESS").ok();
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("make-cases");
    let mut failed = Vec::new();
    for c in cases.iter_mut() {
        if only.as_deref().is_some_and(|o| o != c.name) {
            continue;
        }
        let got = run_case(c, &root, bless.as_deref());
        if bless.is_some() {
            c.expect = Some(got);
            continue;
        }
        let want = c.expect.as_deref().unwrap_or("").trim_end();
        if got != want {
            eprintln!("--- case {} ---\nwant:\n{want}\ngot:\n{got}\n", c.name);
            failed.push(c.name.clone());
        }
    }
    if bless.is_some() {
        std::fs::write(cases_path(), render(&cases)).unwrap();
        return;
    }
    assert!(failed.is_empty(), "{} make cases failed: {}", failed.len(), failed.join(" "));
}
