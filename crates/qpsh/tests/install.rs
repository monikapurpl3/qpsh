//! `qpsh --install DIR`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn install(name: &str, link: impl Fn(&Path)) -> PathBuf {
    let d = std::env::temp_dir().join("qpsh-install-tests").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    link(&d.join("link.exe"));
    // Twice: over an existing installation too.
    for _ in 0..2 {
        let out = Command::new(env!("CARGO_BIN_EXE_qpsh")).arg("--install").arg(&d).output().unwrap();
        assert!(out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).starts_with("Installed qpsh to "));
    }
    for n in ["qpsh", "sh", "make", "ls", "organic", "pkg-config"] {
        assert!(d.join(format!("{n}.exe")).is_file(), "{n}");
    }
    let out = Command::new(d.join("sh.exe")).args(["-c", "echo $((6 * 7))"]).output().unwrap();
    assert_eq!(out.stdout, b"42\n");
    d
}

/// link.exe hides MSVC's linker: one from an early qpsh goes, another
/// program's stays. So does the perl.exe that stood in for one.
#[test]
fn no_link_exe() {
    let d = install("ours", |p| {
        std::fs::copy(env!("CARGO_BIN_EXE_qpsh"), p).unwrap();
        std::fs::copy(env!("CARGO_BIN_EXE_qpsh"), p.with_file_name("perl.exe")).unwrap();
    });
    assert!(!d.join("link.exe").exists() && !d.join("perl.exe").exists());
    let _ = std::fs::remove_dir_all(&d);
    let d = install("foreign", |p| std::fs::write(p, "not qpsh").unwrap());
    assert_eq!(std::fs::read(d.join("link.exe")).unwrap(), b"not qpsh");
    let _ = std::fs::remove_dir_all(&d);
}
