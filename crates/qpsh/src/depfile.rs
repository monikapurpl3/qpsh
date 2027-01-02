//! The dependency files that compilers write for make (`-MMD`, `-MF x.d`). clang and gcc
//! for Windows give them CRLF line ends, and clang writes `\` in paths. make can read that,
//! but not the programs and sed scripts that projects have for it (Linux' fixdep, which
//! U-Boot and BusyBox have as well): they get them as they are on Unix.

use std::path::{Path, PathBuf};

/// After a compiler has run.
pub fn tidy(path: &Path, argv: &[String], cwd: &Path) {
    if !argv.iter().any(|a| a.starts_with("-M") || a.starts_with("-Wp,-M")) || !compiler(path) {
        return;
    }
    let Some(file) = written(argv).map(|f| cwd.join(f)) else { return };
    let Some(text) = std::fs::read(&file).ok().and_then(|t| unix(&t)) else { return };
    // (Its time stays that of the compiler.)
    let time = std::fs::metadata(&file).and_then(|m| m.modified());
    if std::fs::write(&file, text).is_ok() {
        if let (Ok(t), Ok(f)) = (time, std::fs::OpenOptions::new().write(true).open(&file)) {
            let _ = f.set_modified(t);
        }
    }
}

/// gcc, x86_64-w64-mingw32-g++, clang-19...
fn compiler(path: &Path) -> bool {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let base = stem.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.' || c == '-');
    matches!(base.rsplit('-').next(), Some("gcc" | "g++" | "cc" | "c++" | "clang" | "clang++" | "icx" | "icpx"))
}

/// The file that the options ask for.
fn written(argv: &[String]) -> Option<PathBuf> {
    let (mut file, mut output, mut source, mut beside) = (None, None, None, false);
    let mut it = argv.iter().skip(1);
    while let Some(a) = it.next() {
        if let Some(w) = a.strip_prefix("-Wp,") {
            let w: Vec<&str> = w.split(',').collect();
            if let Some(i) = w.iter().position(|o| matches!(*o, "-MD" | "-MMD" | "-MF")) {
                file = w[i + 1..].iter().find(|o| !o.starts_with('-')).map(|f| f.to_string()).or(file);
            }
        } else if a == "-MF" {
            file = it.next().cloned();
        } else if let Some(f) = a.strip_prefix("-MF") {
            file = Some(f.to_string());
        } else if a == "-MD" || a == "-MMD" {
            beside = true;
        } else if a == "-MT" || a == "-MQ" {
            it.next();
        } else if a == "-o" {
            output = it.next().cloned();
        } else if let Some(o) = a.strip_prefix("-o") {
            output = Some(o.to_string());
        } else if !a.starts_with('-') {
            source = Some(a.clone());
        }
    }
    if let Some(f) = file {
        return Some(f.into());
    }
    if !beside {
        return None;
    }
    match output {
        Some(o) => Some(Path::new(&o).with_extension("d")),
        None => Path::new(&source?).file_name().map(|n| Path::new(n).with_extension("d")),
    }
}

/// The text with Unix' line ends and `/` in paths, if that changes anything. A `\` that
/// stands before the end of a line, a space or a `#` is make's own.
fn unix(text: &[u8]) -> Option<Vec<u8>> {
    if !text.contains(&b'\\') && !text.contains(&b'\r') {
        return None;
    }
    let mut out = Vec::with_capacity(text.len());
    for (i, &c) in text.iter().enumerate() {
        let next = text.get(i + 1);
        match c {
            b'\r' if next == Some(&b'\n') => {}
            b'\\' if !matches!(next, None | Some(b'\r' | b'\n' | b' ' | b'#')) => out.push(b'/'),
            c => out.push(c),
        }
    }
    (out != text).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_file() {
        let of = |c: &str| written(&c.split(' ').map(String::from).collect::<Vec<_>>()).map(|p| p.to_string_lossy().replace('\\', "/"));
        assert_eq!(of("clang -Wp,-MMD,a/.x.o.d -c -o a/x.o a/x.c").unwrap(), "a/.x.o.d");
        assert_eq!(of("gcc -MT x.o -MD -MP -MF .deps/x.Tpo -c -o x.o x.c").unwrap(), ".deps/x.Tpo");
        assert_eq!(of("gcc -MMD -MFd/x.d -c x.c").unwrap(), "d/x.d");
        assert_eq!(of("clang -MMD -c a/x.c -o o/x.o").unwrap(), "o/x.d");
        assert_eq!(of("clang -MD -c a/x.c").unwrap(), "x.d");
        assert_eq!(of("clang -MM a/x.c"), None);
        assert!(compiler(Path::new("C:/x/x86_64-w64-mingw32-gcc.exe")) && compiler(Path::new("clang++-19.exe")) && !compiler(Path::new("ld.exe")));
    }

    #[test]
    fn as_on_unix() {
        let got = unix(b"a/x.o: a\\x.c \\\r\n  C:\\Program\\ Files\\y.h a\\b\\#1.h\r\n").unwrap();
        assert_eq!(String::from_utf8(got).unwrap(), "a/x.o: a/x.c \\\n  C:/Program\\ Files/y.h a/b\\#1.h\n");
        assert_eq!(unix(b"x.o: x.c \\\n  y.h\n"), None);
    }
}
