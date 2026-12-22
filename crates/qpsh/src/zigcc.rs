//! zig under the names of a MinGW gcc.
//!
//! vcpkg's MinGW triplets (and other builds) look for
//! x86_64-w64-mingw32-gcc, -g++, -ar, -windres. To have zig build a C++
//! library, organic puts copies of this program under those names first on
//! PATH; the path of zig is appended to the copy
//! ([`organic::toolchain::ZIG_TRAILER`]), which also gives each version of
//! zig its own compiler hash, and so its own builds in vcpkg's cache.

use organic::toolchain::ZIG_TRAILER;
use std::io::{Read, Seek, SeekFrom, Write};

/// The zig this executable stands for.
fn zig() -> Option<String> {
    let mut f = std::fs::File::open(std::env::current_exe().ok()?).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(1024))).ok()?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail).ok()?;
    let tail = String::from_utf8_lossy(&tail);
    let (_, zig) = tail.rsplit_once(ZIG_TRAILER)?;
    zig.lines().next().map(|s| s.to_string())
}

/// Run as zig's compiler or tool when this is such a copy: its exit status.
pub fn main(program: &str, args: &[String]) -> Option<i32> {
    let (triple, tool) = ["x86_64-w64-mingw32-", "aarch64-w64-mingw32-"].iter().find_map(|t| Some((*t, program.strip_prefix(t)?)))?;
    let zig = zig()?;
    let arch = triple.split('-').next().unwrap_or("x86_64");
    let mut argv: Vec<String> = Vec::new();
    match tool {
        "gcc" | "g++" | "cc" | "c++" => {
            argv.push(if tool == "gcc" || tool == "cc" { "cc" } else { "c++" }.into());
            // A target, or the code would be for this very processor; and
            // no sanitizer, which zig adds to unoptimized code.
            argv.extend(["-target".into(), format!("{arch}-windows-gnu"), "-fno-sanitize=undefined".into()]);
            let mut it = args.iter();
            while let Some(a) = it.next() {
                // CMake's idea of the target, x86_64-w64-windows-gnu, isn't
                // zig's.
                if a == "-target" {
                    it.next();
                } else if !a.starts_with("--target=") && !unknown_to_zig(a) {
                    argv.push(a.clone());
                }
            }
        }
        "windres" => argv = windres(args, arch),
        "ar" | "ranlib" | "dlltool" | "objcopy" => {
            argv.push(tool.into());
            argv.extend(args.iter().cloned());
        }
        _ => {
            let _ = writeln!(std::io::stderr(), "{program}: zig has no such tool");
            return Some(1);
        }
    }
    match std::process::Command::new(&zig).args(&argv).status() {
        Ok(s) => Some(s.code().unwrap_or(1)),
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "{program}: {zig}: {}", qcore::strerror(&e));
            Some(127)
        }
    }
}

/// Options of gcc's driver and GNU ld that zig rejects and that change
/// nothing for it: its own runtime is always linked statically.
fn unknown_to_zig(a: &str) -> bool {
    matches!(a, "-static-libgcc" | "-static-libstdc++" | "-Wl,--enable-auto-import" | "-Wl,--enable-auto-image-base" | "-Wl,--enable-runtime-pseudo-reloc" | "-Wl,--no-undefined")
}

/// GNU windres's command line as `zig rc`'s, which is rc.exe's.
fn windres(args: &[String], arch: &str) -> Vec<String> {
    let mut opts: Vec<String> = vec!["/nologo".into()];
    let mut files: Vec<String> = Vec::new();
    let (mut input, mut output, mut coff) = (None, None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        // -Ox, -O x, --output-format=x, --output-format x
        let mut val = |short: &str, long: &str| -> Option<String> {
            if a == short || a == long {
                return it.next().cloned();
            }
            a.strip_prefix(long).and_then(|r| r.strip_prefix('=')).or_else(|| if a.starts_with("--") { None } else { a.strip_prefix(short) }).map(|s| s.to_string())
        };
        if let Some(v) = val("-O", "--output-format") {
            coff = Some(v == "coff");
        } else if let Some(v) = val("-i", "--input") {
            input = Some(v);
        } else if let Some(v) = val("-o", "--output") {
            output = Some(v);
        } else if let Some(v) = val("-I", "--include-dir") {
            opts.extend(["/i".into(), v]);
        } else if let Some(v) = val("-D", "--define") {
            opts.extend(["/d".into(), v]);
        } else if let Some(v) = val("-U", "--undefine") {
            opts.extend(["/u".into(), v]);
        } else if let Some(v) = val("-c", "--codepage") {
            opts.extend(["/c".into(), v]);
        } else if val("-F", "--target").is_some() || val("-J", "--input-format").is_some() || val("--preprocessor", "--preprocessor").is_some() || val("--preprocessor-arg", "--preprocessor-arg").is_some() {
        } else if !a.starts_with('-') {
            files.push(a.clone());
        }
    }
    let mut files = files.into_iter();
    let input = input.or_else(|| files.next()).unwrap_or_default();
    let output = output.or_else(|| files.next());
    // windres chooses by the output's name.
    let is_res = output.as_deref().is_some_and(|o| o.to_ascii_lowercase().ends_with(".res"));
    let machine = if arch == "aarch64" { "arm64" } else { "x64" };
    let mut v = vec!["rc".to_string()];
    if coff.unwrap_or(!is_res) {
        v.extend(["/:output-format".into(), "coff".into(), "/:target".into(), machine.into()]);
    }
    v.extend(opts);
    v.extend(["--".into(), input]);
    v.extend(output);
    v
}

#[cfg(test)]
mod tests {
    #[test]
    fn windres_arguments() {
        let run = |a: &str| super::windres(&a.split(' ').map(|s| s.to_string()).collect::<Vec<_>>(), "x86_64").join(" ");
        assert_eq!(run("-O coff -DX=1 -Iinc a.rc a.obj"), "rc /:output-format coff /:target x64 /nologo /d X=1 /i inc -- a.rc a.obj");
        assert_eq!(run("--input=a.rc --output a.res --target=pe-x86-64"), "rc /nologo -- a.rc a.res");
        assert_eq!(run("-i a.rc -o a.o"), "rc /:output-format coff /:target x64 /nologo -- a.rc a.o");
    }
}
