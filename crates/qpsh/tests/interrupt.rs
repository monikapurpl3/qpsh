//! Ctrl-C and `kill -INT`: scripts run in a hidden console of their own and
//! get a real Ctrl-C event (interrupt_cases.txt; expected output from bash,
//! where the same scripts got SIGINT as a process group).
//!
//! `=== NAME [SECONDS...]`: when Ctrl-C comes (0.6 s after the start if not
//! given). `[exit N]` at the end of the output; a script still running 0.9 s
//! after the last Ctrl-C fails unless its name ends in `-slow`.

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn FreeConsole() -> i32;
    fn AttachConsole(pid: u32) -> i32;
    fn SetConsoleCtrlHandler(h: *const core::ffi::c_void, add: i32) -> i32;
    fn GenerateConsoleCtrlEvent(event: u32, group: u32) -> i32;
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn ctrl_c(pid: u32) {
    // SAFETY: plain calls. This process joins the script's console to send
    // the event, ignoring it itself.
    unsafe {
        FreeConsole();
        assert_ne!(AttachConsole(pid), 0, "no console to send Ctrl-C to");
        SetConsoleCtrlHandler(std::ptr::null(), 1);
        assert_ne!(GenerateConsoleCtrlEvent(0, 0), 0);
        std::thread::sleep(Duration::from_millis(50));
        FreeConsole();
        // Children started next must not inherit that it is ignored.
        SetConsoleCtrlHandler(std::ptr::null(), 0);
    }
}

fn run(name: &str, times: &[f64], script: &str) -> String {
    let d = std::env::temp_dir().join("qpsh-interrupt-tests").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("s.sh"), script).unwrap();
    let out = std::fs::File::create(d.join("out")).unwrap();
    let q = env!("CARGO_BIN_EXE_qpsh");
    let mut c = Command::new(q).arg("s.sh").env("SH", q).current_dir(&d).stdin(Stdio::null()).stdout(out.try_clone().unwrap()).stderr(out).creation_flags(CREATE_NO_WINDOW).spawn().unwrap();
    let t0 = Instant::now();
    let mut last = 0.0;
    for &t in times {
        while t0.elapsed().as_secs_f64() < t && c.try_wait().unwrap().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        if c.try_wait().unwrap().is_none() {
            ctrl_c(c.id());
            last = t;
        }
    }
    let limit = if name.ends_with("-slow") { 6.0 } else { 0.9 };
    let st = loop {
        if let Some(s) = c.try_wait().unwrap() {
            break s.code().unwrap_or(-1).to_string();
        }
        if last > 0.0 && t0.elapsed().as_secs_f64() > last + limit {
            let _ = c.kill();
            let _ = c.wait();
            break "- still running".into();
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let s = String::from_utf8_lossy(&std::fs::read(d.join("out")).unwrap()).replace("\r\n", "\n");
    format!("{s}[exit {st}]\n")
}

/// A build that doesn't stop: the second Ctrl-C ends it, with all it runs.
#[test]
fn twice_ends_a_build() {
    let script = "cp \"$SH\" msbuild.exe\n./msbuild.exe -c 'trap \"\" INT; echo started; cp \"$SH\" cl.exe; ./cl.exe -c \"trap \\\"\\\" INT; sleep 20; echo no\"'\necho after\n";
    let out = run("build-slow", &[2.0, 2.8], script);
    assert_eq!(out, "started\n[exit 130]\n");
    std::thread::sleep(Duration::from_millis(300));
    let d = std::env::temp_dir().join("qpsh-interrupt-tests").join("build-slow");
    for f in ["msbuild.exe", "cl.exe"] {
        assert!(std::fs::remove_file(d.join(f)).is_ok(), "{f} still runs");
    }
}

#[test]
fn interrupt_cases() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/interrupt_cases.txt");
    let text = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
    let only = std::env::var("INTERRUPT_CASE").ok();
    let mut bad = 0;
    // (The first ctrl_c: start from "not ignored".)
    unsafe { SetConsoleCtrlHandler(std::ptr::null(), 0) };
    for case in text.split("\n=== ").skip(1) {
        let (head, rest) = case.split_once('\n').unwrap();
        let mut w = head.split_whitespace();
        let name = w.next().unwrap();
        if only.as_ref().is_some_and(|o| o != name) {
            continue;
        }
        let mut times: Vec<f64> = w.map(|t| t.parse().unwrap()).collect();
        if times.is_empty() {
            times.push(0.6);
        }
        let (script, want) = rest.split_once("--- expect\n").unwrap();
        let got = run(name, &times, script);
        if got.trim_end() != want.trim_end() {
            println!("=== {name}\nwant:\n{want}\ngot:\n{got}");
            bad += 1;
        }
    }
    // SAFETY: back to the console the test was started in, if any.
    unsafe { AttachConsole(u32::MAX) };
    assert_eq!(bad, 0, "{bad} cases differ");
}

/// `timeout` ends all that its command has started, as GNU's does: in the background, by a
/// process that is gone by then, in this process or in others.
#[test]
fn timeout_ends_them_all() {
    let d = std::env::temp_dir().join(format!("qpsh-timeout-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let script = r#"
export loop='while :; do echo x; sleep 0.05; done'
timeout 0.7 "$BASH" -c '"$BASH" -c "$loop" >>a & ("$BASH" -c "$loop" >>b &); eval "$loop" >>c & wait'; echo $?
timeout 0.7 sh -c '"$BASH" -c "$loop" >>d & eval "$loop" >>e & "$BASH" -c "$loop" >>f'; echo $?
timeout 5 timeout 0.7 sh -c '"$BASH" -c "$loop" >>g & eval "$loop" >>h'; echo $?
timeout -s INT 0.3 "$BASH" -c 'sleep 9'; echo $?
timeout -s INT 0.3 sh -c '"$BASH" -c "sleep 9"'; echo $?
sleep 0.2; before=$(wc -c ?); sleep 0.5; [ "$before" = "$(wc -c ?)" ] && echo quiet
set -- $(wc -c < a) $(wc -c < b) $(wc -c < c) $(wc -c < d) $(wc -c < e) $(wc -c < f) $(wc -c < g) $(wc -c < h)
for n; do [ "$n" -gt 2 ] && printf 'ran '; done; echo
"#;
    let out = Command::new(env!("CARGO_BIN_EXE_qpsh")).args(["-c", script]).current_dir(&d).output().unwrap();
    let out = String::from_utf8_lossy(&out.stdout).replace('\r', "");
    assert_eq!(out, format!("{}quiet\n{}\n", "124\n".repeat(5), "ran ".repeat(8)));
    std::fs::remove_dir_all(&d).unwrap();
}
