//! Shell regression tests: every case in `tests/shell_cases.txt` runs as
//! a script through qpsh (`bash script`, in-process) and its output is
//! compared with the output recorded from GNU bash.
//!
//! Re-record the expected output with bash, local or over ssh:
//!     SHELL_BLESS=C:/msys64/usr/bin/bash.exe cargo test -p qpsh --test shell
//!     SHELL_BLESS=ssh:user@host cargo test -p qpsh --test shell
//! Run a single case: SHELL_CASE=name cargo test -p qpsh --test shell
//! (or a group: SHELL_CASE='m4-*').
//!
//! Case file format:
//!     === name
//!     --- script
//!     ...
//!     --- expect                  (combined stdout+stderr, then `[exit N]`)
//!     ...

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Case {
    name: String,
    script: String,
    expect: String,
}

fn cases_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("shell_cases.txt")
}

fn parse(text: &str) -> Vec<Case> {
    let mut out = Vec::new();
    let mut cur: Option<Case> = None;
    let mut section = "";
    for l in text.lines() {
        if let Some(n) = l.strip_prefix("=== ") {
            out.extend(cur.take());
            cur = Some(Case { name: n.trim().to_string(), script: String::new(), expect: String::new() });
            section = "";
        } else if l == "--- script" {
            section = "script";
        } else if l == "--- expect" {
            section = "expect";
        } else if let Some(c) = cur.as_mut() {
            let t = if section == "script" { &mut c.script } else if section == "expect" { &mut c.expect } else { continue };
            t.push_str(l);
            t.push('\n');
        }
    }
    out.extend(cur);
    for c in out.iter_mut() {
        c.expect = c.expect.trim_end().to_string();
    }
    out
}

fn render(cases: &[Case]) -> String {
    let mut s = String::new();
    for (i, c) in cases.iter().enumerate() {
        if i > 0 {
            s.push('\n');
        }
        s.push_str(&format!("=== {}\n--- script\n{}--- expect\n{}\n", c.name, c.script, c.expect));
    }
    s
}

fn run_case(c: &Case, root: &Path, bless: Option<&str>) -> String {
    let out = match bless {
        Some(b) if b.starts_with("ssh:") => {
            // A fresh directory on the remote host; the script goes over stdin.
            let wrapper = format!(
                "d=$(mktemp -d) && cd \"$d\" && cat > case.sh <<'QPSH_CASE_EOF'\n{}QPSH_CASE_EOF\nLC_ALL=C.UTF-8 bash case.sh 2>&1; echo \"[exit $?]\"; cd /; rm -rf \"$d\"\n",
                c.script
            );
            let mut child = Command::new("ssh").arg(&b[4..]).arg("bash -s").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
            child.stdin.take().unwrap().write_all(wrapper.as_bytes()).unwrap();
            child.wait_with_output().unwrap().stdout
        }
        _ => {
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
            std::fs::write(dir.join("case.sh"), &c.script).unwrap();
            let mut cmd = match bless {
                Some(bash) => Command::new(bash),
                None => Command::new(env!("CARGO_BIN_EXE_qpsh")),
            };
            cmd.arg("-c").arg("bash case.sh 2>&1; echo \"[exit $?]\"").current_dir(&dir).env("QPSH_AUTO_ENV", "0").env("QPSH_AUTO_PERL", "0");
            cmd.output().unwrap().stdout
        }
    };
    String::from_utf8_lossy(&out).replace("\r\n", "\n").trim_end().to_string()
}

/// `real 0.01` is as good as `real 0.00`.
fn timeless(s: &str) -> String {
    let line = |l: &str| match l.split_once(' ') {
        Some((w @ ("real" | "user" | "sys"), n)) if n.parse::<f64>().is_ok() => w.to_string(),
        _ => l.to_string(),
    };
    s.lines().map(line).collect::<Vec<_>>().join("\n")
}

#[test]
fn shell_cases() {
    let text = std::fs::read_to_string(cases_path()).unwrap().replace("\r\n", "\n");
    let mut cases = parse(&text);
    let only = std::env::var("SHELL_CASE").ok();
    let bless = std::env::var("SHELL_BLESS").ok();
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("shell-cases");
    let mut failed = Vec::new();
    for c in cases.iter_mut() {
        // SHELL_CASE=name, or a prefix ending in `*`.
        if only.as_deref().is_some_and(|o| o.strip_suffix('*').map_or(o != c.name, |p| !c.name.starts_with(p))) {
            continue;
        }
        let got = run_case(c, &root, bless.as_deref());
        if bless.is_some() {
            c.expect = got;
            continue;
        }
        if timeless(&got) != timeless(&c.expect) {
            eprintln!("--- case {} ---\nwant:\n{}\ngot:\n{got}\n", c.name, c.expect);
            failed.push(c.name.clone());
        }
    }
    if bless.is_some() {
        std::fs::write(cases_path(), render(&cases)).unwrap();
        return;
    }
    assert!(failed.is_empty(), "{} shell cases failed: {}", failed.len(), failed.join(" "));
}
