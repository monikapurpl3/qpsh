//! Put qpsh.manifest (long path awareness) and a version resource into
//! qpsh.exe, and the commit it was built from into `qpsh --version`.

use std::path::{Path, PathBuf};

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=qpsh.manifest");
    let commit = commit(&dir.join("../../.git"));
    println!("cargo:rustc-env=QPSH_COMMIT={}", commit.as_deref().unwrap_or(""));
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        // DLLs from System32 only (LOAD_LIBRARY_SEARCH_SYSTEM32). Windows looks
        // for some of them next to the program first, and in a folder with
        // downloads anything can be there.
        // (AddressSanitizer's is there: bench/asan.sh.)
        println!("cargo:rerun-if-env-changed=QPSH_ASAN");
        if std::env::var_os("QPSH_ASAN").is_none() {
            println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
            // Most runs need none of these, and each costs a start 0.2 ms or more
            // (bench/kernel.py), with the DLLs that they need in turn.
            for dll in ["winhttp", "advapi32", "bcrypt"] {
                println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}.dll");
            }
            println!("cargo:rustc-link-arg-bins=delayimp.lib");
        }
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", dir.join("qpsh.manifest").display());
        let res = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("version.res");
        std::fs::write(&res, version_resource(&std::env::var("CARGO_PKG_VERSION").unwrap())).unwrap();
        println!("cargo:rustc-link-arg-bins={}", res.display());
    }
}

/// The first digits of the commit that is checked out, read from .git.
fn commit(git: &Path) -> Option<String> {
    // This one gets a line with every commit and checkout.
    let log = git.join("logs/HEAD");
    if !log.exists() {
        return None;
    }
    println!("cargo:rerun-if-changed={}", log.display());
    let log = std::fs::read_to_string(log).ok()?;
    let id = log.lines().last()?.split(' ').nth(1)?;
    (id.len() >= 40 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id[..9].to_string())
}

/// A .res file with a VS_VERSIONINFO, which is what Explorer's "Details" and
/// Task Manager show.
fn version_resource(version: &str) -> Vec<u8> {
    let n: Vec<u16> = version.split(['.', '-']).filter_map(|p| p.parse().ok()).chain([0; 4]).take(4).collect();
    let mut fixed = Vec::new();
    let (ms, ls) = ((n[0] as u32) << 16 | n[1] as u32, (n[2] as u32) << 16 | n[3] as u32);
    // Signature, structure version, file and product version, flags,
    // VOS_NT_WINDOWS32, VFT_APP, no date.
    for v in [0xFEEF_04BD, 0x1_0000, ms, ls, ms, ls, 0x3F, 0, 0x4_0004, 1, 0, 0, 0] {
        fixed.extend_from_slice(&u32::to_le_bytes(v));
    }
    let strings: Vec<Vec<u8>> = [
        ("CompanyName", "The qpsh project"),
        ("FileDescription", "qpsh posix shell"),
        ("FileVersion", version),
        ("InternalName", "qpsh"),
        ("LegalCopyright", "Licensed under the EUPL-1.2"),
        ("OriginalFilename", "qpsh.exe"),
        ("ProductName", "qpsh"),
        ("ProductVersion", version),
    ]
    .iter()
    .map(|(k, v)| {
        let text = utf16(v);
        block(k, 1, text.len() / 2, &text, &[])
    })
    .collect();
    // US English, UTF-16.
    let table = block("040904B0", 1, 0, &[], &strings);
    let strings = block("StringFileInfo", 1, 0, &[], &[table]);
    let translation = block("Translation", 0, 4, &[0x09, 0x04, 0xB0, 0x04], &[]);
    let vars = block("VarFileInfo", 1, 0, &[], &[translation]);
    let info = block("VS_VERSION_INFO", 0, fixed.len(), &fixed, &[strings, vars]);
    // An empty resource marks a 32-bit .res; then RT_VERSION 1.
    let mut out = Vec::new();
    for (kind, name, flags, lang, data) in [(0u16, 0u16, 0u16, 0u16, &[][..]), (16, 1, 0x30, 0x409, &info)] {
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&32u32.to_le_bytes());
        for v in [0xFFFF, kind, 0xFFFF, name, 0, 0, flags, lang, 0, 0, 0, 0] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(data);
        pad(&mut out);
    }
    out
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

fn pad(v: &mut Vec<u8>) {
    v.resize(v.len().next_multiple_of(4), 0);
}

/// One node: total length, length of the value, whether it is text, the
/// key, the value, the nodes in it; each on a 4-byte boundary.
fn block(key: &str, text: u16, len: usize, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0, 0];
    b.extend_from_slice(&(len as u16).to_le_bytes());
    b.extend_from_slice(&text.to_le_bytes());
    b.extend_from_slice(&utf16(key));
    pad(&mut b);
    b.extend_from_slice(value);
    for c in children {
        pad(&mut b);
        b.extend_from_slice(c);
    }
    let n = (b.len() as u16).to_le_bytes();
    b[..2].copy_from_slice(&n);
    b
}
