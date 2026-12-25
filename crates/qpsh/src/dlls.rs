//! Which DLL is missing? Windows only says that one is
//! (STATUS_DLL_NOT_FOUND), so look the program's imports up as its loader
//! does: next to the program, in Windows, on PATH.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// The DLLs a program or DLL names in its import table, and whether it is
/// a 32-bit one.
fn imports(file: &[u8]) -> Option<(Vec<String>, bool)> {
    let u16_at = |at: usize| Some(u16::from_le_bytes(file.get(at..at + 2)?.try_into().ok()?) as usize);
    let u32_at = |at: usize| Some(u32::from_le_bytes(file.get(at..at + 4)?.try_into().ok()?) as usize);
    let pe = u32_at(0x3c)?;
    if file.get(..2)? != b"MZ" || file.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    let (sections, optional) = (u16_at(pe + 6)?, pe + 24);
    let table = optional + u16_at(pe + 20)?;
    let narrow = u16_at(optional)? == 0x10b;
    let offset = |rva: usize| {
        (0..sections).find_map(|i| {
            let s = table + 40 * i;
            let (start, len, raw) = (u32_at(s + 12)?, u32_at(s + 8)?.max(u32_at(s + 16)?), u32_at(s + 20)?);
            (start..start + len).contains(&rva).then(|| rva - start + raw)
        })
    };
    let mut names = Vec::new();
    // The second data directory.
    let rva = u32_at(optional + if narrow { 96 } else { 112 } + 8)?;
    let mut at = if rva == 0 { return Some((names, narrow)) } else { offset(rva)? };
    loop {
        let name = u32_at(at + 12)?;
        if name == 0 {
            return Some((names, narrow));
        }
        let text = file.get(offset(name)?..)?;
        let end = text.iter().take(260).position(|&c| c == 0)?;
        names.push(String::from_utf8_lossy(&text[..end]).into_owned());
        at += 20;
    }
}

/// The first DLL that `program` can't find with these folders on PATH, and
/// the DLL that needs it if it isn't the program itself.
pub fn missing(program: &Path, path: &[String]) -> Option<(String, Option<String>)> {
    let read = |p: &Path| imports(&std::fs::read(p).ok()?);
    let (names, narrow) = read(program)?;
    let windows = PathBuf::from(std::env::var_os("SystemRoot")?);
    let system = windows.join(if narrow { "SysWOW64" } else { "System32" });
    let own = program.parent()?.to_path_buf();
    let dirs: Vec<PathBuf> = [own, system.clone(), windows].into_iter().chain(path.iter().map(PathBuf::from)).collect();
    let mut seen = HashSet::new();
    let mut todo: Vec<(Vec<String>, Option<String>)> = vec![(names, None)];
    while let Some((names, by)) = todo.pop() {
        for n in names {
            let l = n.to_ascii_lowercase();
            // api-ms-win-*.dll are names for parts of Windows, not files.
            if l.starts_with("api-ms-") || l.starts_with("ext-ms-") || !seen.insert(l) {
                continue;
            }
            match dirs.iter().find(|d| d.join(&n).is_file()) {
                None => return Some((n, by)),
                Some(d) if *d != system => {
                    if let Some((more, _)) = read(&d.join(&n)) {
                        todo.push((more, Some(n)));
                    }
                }
                _ => {}
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_missing() {
        let me = std::env::current_exe().unwrap();
        let file = std::fs::read(&me).unwrap();
        let (names, narrow) = imports(&file).unwrap();
        assert!(!narrow && names.iter().any(|n| n.eq_ignore_ascii_case("kernel32.dll")), "{names:?}");
        assert_eq!(missing(&me, &[]), None);
        // The same program, wanting a DLL that isn't there.
        let d = std::env::temp_dir().join(format!("qpsh-dlls-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let old = names.iter().find(|n| n.eq_ignore_ascii_case("kernel32.dll")).unwrap().as_bytes();
        let mut bad = file.clone();
        while let Some(i) = bad.windows(old.len()).position(|w| w == old) {
            bad[i..i + 8].copy_from_slice(b"nothere1");
        }
        std::fs::write(d.join("x.exe"), &bad).unwrap();
        assert_eq!(missing(&d.join("x.exe"), &[]), Some(("nothere1.dll".into(), None)));
        std::fs::remove_dir_all(&d).unwrap();
        // Not a program, or half of one.
        assert!(imports(b"MZ").is_none() && imports(b"").is_none() && (1..40).all(|i| imports(&file[..i * 50]).is_none()));
    }
}
