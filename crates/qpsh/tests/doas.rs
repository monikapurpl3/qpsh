//! `doas`, the part after Windows' consent prompt: the elevated qpsh takes
//! over the caller's handles and directory. Here the caller is this test,
//! and qpsh is started without the prompt, as a plain process.

use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::process::Command;

/// Run `args` as doas would; returns (stdout, stderr, status).
fn elevated(input: &str, dir: &str, args: &[&str]) -> (String, String, i32) {
    let (stdin_r, mut stdin_w) = std::io::pipe().unwrap();
    let (mut out_r, out_w) = std::io::pipe().unwrap();
    let (mut err_r, err_w) = std::io::pipe().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_qpsh"))
        .args(["--elevated", &std::process::id().to_string(), "-"])
        .args([stdin_r.as_raw_handle(), out_w.as_raw_handle(), err_w.as_raw_handle()].map(|h| (h as usize).to_string()))
        .arg(dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    stdin_w.write_all(input.as_bytes()).unwrap();
    drop(stdin_w);
    let status = child.wait().unwrap().code().unwrap();
    // doas keeps its copies until the elevated process has ended.
    drop((stdin_r, out_w, err_w));
    let (mut out, mut err) = (String::new(), String::new());
    out_r.read_to_string(&mut out).unwrap();
    err_r.read_to_string(&mut err).unwrap();
    (out.replace("\r\n", "\n"), err.replace("\r\n", "\n"), status)
}

#[test]
fn elevated_side() {
    let dir = std::env::temp_dir().join("qpsh doas test ž");
    std::fs::create_dir_all(&dir).unwrap();
    let d = dir.to_string_lossy().into_owned();
    let run = |input: &str, args: &[&str]| elevated(input, &d, args);

    assert_eq!(run("b\na\n", &["sort"]), ("a\nb\n".into(), String::new(), 0));
    // Arguments arrive as they were given.
    let odd = ["a  b", "", "c'd", "e\"f", "g\\", "*", "$HOME", "日本", "`x`", "a\\\\\"b"];
    let want: String = odd.iter().map(|a| format!("<{a}>\n")).collect();
    let mut args = vec!["printf", "<%s>\\n"];
    args.extend(odd);
    assert_eq!(run("", &args), (want, String::new(), 0));
    assert_eq!(run("", &["pwd"]).0.trim_end(), d.replace('\\', "/"));
    assert_eq!(run("", &["sh", "-c", "echo out; echo err >&2; exit 7"]), ("out\n".into(), "err\n".into(), 7));
    let (out, err, st) = run("", &["no-such-command"]);
    assert_eq!((out.as_str(), err.as_str(), st), ("", "doas: no-such-command: command not found\n", 127));
    // Without a command (doas -s): a shell.
    assert_eq!(run("echo $((6 * 7))\nexit 3\n", &[]), ("42\n".into(), String::new(), 3));
    let (_, err, st) = elevated("", &format!("{d}/none"), &["pwd"]);
    assert!(err.starts_with("doas: ") && st == 1, "{err}");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// `kill` and `timeout`: the caller sends a signal's number, and what the
/// command had started ends too.
#[test]
fn ended_by_the_caller() {
    let (end_r, mut end_w) = std::io::pipe().unwrap();
    let (mut out_r, out_w) = std::io::pipe().unwrap();
    let out = (out_w.as_raw_handle() as usize).to_string();
    let mut child = Command::new(env!("CARGO_BIN_EXE_qpsh"))
        .args(["--elevated", &std::process::id().to_string(), &(end_r.as_raw_handle() as usize).to_string(), "-", &out, "-"])
        .arg(std::env::temp_dir())
        .args(["cmd", "/d", "/c", "echo started & ping -n 60 127.0.0.1 >nul"])
        .spawn()
        .unwrap();
    let mut b = [0u8; 7];
    out_r.read_exact(&mut b).unwrap();
    assert_eq!(&b, b"started");
    drop(out_w);
    end_w.write_all(&[15]).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(143));
    // The end of its output comes when cmd and ping are gone too.
    let t = std::time::Instant::now();
    out_r.read_to_end(&mut Vec::new()).unwrap();
    assert!(t.elapsed().as_secs() < 20);
}

/// https://xkcd.com/149
#[test]
fn sandwich() {
    let dir = std::env::temp_dir().join("qpsh-sandwich-test");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("any.mk"), "%: ; @echo making $@\n").unwrap();
    std::fs::write(dir.join("default.mk"), ".DEFAULT: ; @echo default $@\n").unwrap();
    std::fs::write(dir.join("one.mk"), "sandwich: ; @echo bread\nme a: ; @:\n").unwrap();
    let sh = |script: &str| {
        let o = Command::new(env!("CARGO_BIN_EXE_qpsh")).args(["-c", script]).current_dir(&dir).output().unwrap();
        String::from_utf8_lossy(&o.stdout).replace("\r\n", "\n")
    };
    let got = sh("make me a sandwich 2>&1");
    assert!(got == "\u{1F96A}\n" || got.ends_with("What? Make it yourself.\n"), "{got}");
    // A makefile that can make one does.
    assert_eq!(sh("make -f any.mk me a sandwich"), "making me\nmaking a\nmaking sandwich\n");
    assert_eq!(sh("make -f default.mk me a sandwich"), "default me\ndefault a\ndefault sandwich\n");
    assert_eq!(sh("make -f one.mk me a sandwich"), "bread\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn options() {
    let sh = |script: &str| {
        let o = Command::new(env!("CARGO_BIN_EXE_qpsh")).args(["-c", script]).output().unwrap();
        (String::from_utf8_lossy(&o.stderr).replace("\r\n", "\n"), o.status.code().unwrap())
    };
    let usage = "usage: doas [-Lns] [-u user] command [arg ...]\n";
    for s in ["doas", "doas -z ls", "doas -u", "doas -s ls"] {
        assert_eq!(sh(s), (usage.into(), 1), "{s}");
    }
    assert_eq!(sh("doas -L"), (String::new(), 0));
    assert_eq!(sh("doas -u somebody ls"), ("doas: can't run as somebody: only as administrator (root)\n".into(), 1));
}
