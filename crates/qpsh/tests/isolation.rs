//! Crash containment: everything runs in one process, so a qpsh bug in one
//! place must not take down the rest.
//! - deep recursion fails with an error instead of overflowing the stack
//! - a panic in a pipeline stage, background job, make recipe or
//!   interactive command fails only that command (status 70)
//! - a real crash says what happened and exits with the exception code
//! - QMAKE_ISOLATE=1 runs make recipes in their own processes, so even a
//!   real crash ends only its recipe
//!
//! `__qpsh_test_panic [access-violation]` is a hidden builtin for these tests.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join("qpsh-isolation-tests").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Run a script; (stdout + stderr, exit code).
fn qpsh(args: &[&str], cwd: &Path, stdin: Option<&str>) -> (String, i32) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_qpsh"));
    c.args(args).current_dir(cwd).stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    if let Some(input) = stdin {
        use std::io::Write;
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    (s.replace("\r\n", "\n"), out.status.code().unwrap_or(-1))
}

#[test]
fn deep_recursion_is_an_error_not_a_crash() {
    let d = tmp("recursion");
    std::fs::write(d.join("x.sh"), ". ./x.sh\n").unwrap();
    let (out, code) = qpsh(&["-c", ". ./x.sh; echo not reached"], &d, None);
    assert!(out.contains("maximum nesting level exceeded"), "{out}");
    assert!(!out.contains("not reached") && code == 2, "{out} {code}");
    // In a pipeline stage (a thread with a smaller stack) too.
    let (out, code) = qpsh(&["-c", ". ./x.sh | cat; echo \"after $?\""], &d, None);
    assert!(out.contains("maximum nesting level exceeded") && out.contains("after 0") && code == 0, "{out}");
}

#[test]
fn panics_fail_only_their_command() {
    let d = tmp("panic");
    let (out, code) = qpsh(&["-c", "__qpsh_test_panic stage | cat; echo \"pipe ${PIPESTATUS[0]}\"; __qpsh_test_panic job & wait $!; echo \"job $?\""], &d, None);
    assert!(out.contains("internal error: test panic (stage)") && out.contains("pipe 70"), "{out}");
    assert!(out.contains("job 70") && code == 0, "{out}");
    // An interactive shell keeps running.
    let (out, code) = qpsh(&["-i"], &d, Some("__qpsh_test_panic here\necho \"next $?\"\nexit 4\n"));
    assert!(out.contains("the shell keeps running") && out.contains("next 70") && code == 4, "{out}");
}

#[test]
fn make_recipe_panic_fails_only_that_target() {
    let d = tmp("make-panic");
    std::fs::write(d.join("Makefile"), "all: a b\na:\n\t@__qpsh_test_panic recipe\nb:\n\t@echo b built\n").unwrap();
    let (out, code) = qpsh(&["-c", "make -k -j2; echo \"make $?\""], &d, None);
    assert!(out.contains("[Makefile:3: a] Error 70") && out.contains("b built") && out.contains("make 2") && code == 0, "{out}");
}

#[test]
fn a_real_crash_says_so() {
    let d = tmp("crash");
    let (out, code) = qpsh(&["-c", "echo before; __qpsh_test_panic access-violation; echo after"], &d, None);
    assert_eq!(code as u32, 0xC000_0005, "{out}");
    assert!(out.contains("before") && out.contains("crashed (access violation") && !out.contains("after"), "{out}");
}

#[test]
fn isolated_recipes_contain_a_real_crash() {
    let d = tmp("make-isolate");
    std::fs::write(d.join("Makefile"), "all: a b c\na:\n\t@__qpsh_test_panic access-violation\nb:\n\t@echo b built\nc:\n\t@echo \"recipe pid $$$$\"\n").unwrap();
    let (out, code) = qpsh(&["-c", "echo \"shell pid $$\"; QMAKE_ISOLATE=1 make -k -j3; echo \"make $?\""], &d, None);
    assert!(out.contains("[Makefile:3: a] Error 139") && out.contains("b built") && out.contains("make 2") && code == 0, "{out}");
    let pid = |tag: &str| out.lines().find_map(|l| l.strip_prefix(tag)).unwrap_or("").to_string();
    assert_ne!(pid("shell pid "), pid("recipe pid "), "{out}");
    // make.exe, as CMake starts it, has workers too.
    let make = d.join("make.exe");
    std::fs::copy(env!("CARGO_BIN_EXE_qpsh"), &make).unwrap();
    let out = Command::new(&make).args(["-k", "-j3"]).current_dir(&d).env("QMAKE_ISOLATE", "1").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("[Makefile:3: a] Error 139") && text.contains("b built") && text.contains("recipe pid ") && out.status.code() == Some(2), "{text}");
}

unsafe extern "system" {
    fn GetErrorMode() -> u32;
    fn SetErrorMode(mode: u32) -> u32;
}

/// Programs that qpsh starts show no window when a DLL is missing or when they
/// crash, whatever qpsh itself was started with. (This test plays that program too.)
#[test]
fn programs_show_no_error_windows() {
    if std::env::var_os("QPSH_TEST_ERROR_MODE").is_some() {
        println!("mode {}", unsafe { GetErrorMode() } & 3);
        return;
    }
    let before = unsafe { SetErrorMode(0) };
    let me = std::env::current_exe().unwrap().to_string_lossy().replace('\\', "/");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_qpsh"))
        .args(["-c", &format!("'{me}' --exact programs_show_no_error_windows --nocapture")])
        .env("QPSH_TEST_ERROR_MODE", "1")
        .output()
        .unwrap();
    unsafe { SetErrorMode(before) };
    let out = String::from_utf8_lossy(&out.stdout);
    assert!(out.contains("mode 3"), "{out}");
}
