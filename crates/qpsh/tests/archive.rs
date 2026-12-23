//! `tar`, the compressors, checksums and `base64` on files larger than the
//! pieces they work in, and on damaged or odd archives. The expected output
//! was recorded from GNU tar 1.35 and MSYS2's tools: `QPSH_BLESS=<bash.exe>`
//! records it again.

use std::process::Command;

#[test]
fn same_as_gnu() {
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let script = std::fs::read_to_string(here.join("archive.sh")).unwrap().replace("\r\n", "\n");
    let bless = std::env::var("QPSH_BLESS").ok();
    let d = std::env::temp_dir().join("qpsh-archive-test");
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let mut c = Command::new(bless.as_deref().unwrap_or(env!("CARGO_BIN_EXE_qpsh")));
    if let Some(b) = &bless {
        c.env("PATH", std::path::Path::new(b).parent().unwrap());
    }
    let out = c.args(["-c", &script]).current_dir(&d).output().unwrap();
    let _ = std::fs::remove_dir_all(&d);
    let got = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
    let expected = here.join("archive.txt");
    if bless.is_some() {
        std::fs::write(expected, got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(expected).unwrap().replace("\r\n", "\n");
    assert_eq!(got, want, "{}", String::from_utf8_lossy(&out.stderr));
}
