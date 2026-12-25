//! Puts the recipes in ports/ into the program (see src/ports.rs).

use std::fmt::Write as _;
use std::path::Path;

fn main() {
    let root = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let ports = Path::new(&root).join("ports");
    println!("cargo:rerun-if-changed={}", ports.display());
    let shared = ports.join("unix.cmake");
    let mut names: Vec<String> = std::fs::read_dir(&ports).unwrap().flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    let mut out = String::from("&[\n");
    for n in &names {
        let dir = ports.join(n);
        println!("cargo:rerun-if-changed={}", dir.display());
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
        files.sort();
        if files.iter().any(|f| f.ends_with("CMakeLists.txt")) {
            files.push(shared.clone());
        }
        let _ = writeln!(out, "    ({n:?}, &[");
        for f in files {
            println!("cargo:rerun-if-changed={}", f.display());
            let _ = writeln!(out, "        ({:?}, include_str!({:?})),", f.file_name().unwrap().to_string_lossy(), f.display().to_string());
        }
        out.push_str("    ]),\n");
    }
    out.push(']');
    std::fs::write(Path::new(&std::env::var("OUT_DIR").unwrap()).join("ports.rs"), out).unwrap();
}
