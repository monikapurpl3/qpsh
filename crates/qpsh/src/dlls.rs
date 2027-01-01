//! Why can't a program start? Windows only says that a DLL is missing
//! (STATUS_DLL_NOT_FOUND) or lacks a function (STATUS_ENTRYPOINT_NOT_FOUND),
//! so look the program's imports up as its loader does: next to the
//! program, in Windows, on PATH.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// What a program or DLL needs from which DLLs, and has for others.
struct Image {
    needs: Vec<(String, Vec<String>)>,
    has: HashSet<String>,
    /// A 32-bit one.
    narrow: bool,
}

fn image(file: &[u8]) -> Option<Image> {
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
    let text = |rva: usize| {
        let t = file.get(offset(rva)?..)?;
        let end = t.iter().take(8192).position(|&c| c == 0)?;
        Some(String::from_utf8_lossy(&t[..end]).into_owned())
    };
    let mut it = Image { needs: Vec::new(), has: HashSet::new(), narrow };
    // The first two data directories: exports and imports.
    let directory = optional + if narrow { 96 } else { 112 };
    let (exports, imports) = (u32_at(directory)?, u32_at(directory + 8)?);
    if exports != 0 {
        let at = offset(exports)?;
        let names = u32_at(at + 32)?;
        for n in 0..u32_at(at + 24)? {
            it.has.insert(text(u32_at(offset(names)? + 4 * n)?)?);
        }
    }
    let mut at = if imports == 0 { return Some(it) } else { offset(imports)? };
    loop {
        let name = u32_at(at + 12)?;
        if name == 0 {
            return Some(it);
        }
        let mut functions = Vec::new();
        let mut f = offset(Some(u32_at(at)?).filter(|&t| t != 0).or(u32_at(at + 16))?)?;
        loop {
            let (rva, high) = (u32_at(f)?, if narrow { 0 } else { u32_at(f + 4)? });
            if rva == 0 && high == 0 {
                break;
            }
            // By number if the highest bit is set.
            if (if narrow { rva } else { high }) >> 31 == 0 {
                functions.push(text(rva + 2)?);
            }
            f += if narrow { 4 } else { 8 };
        }
        it.needs.push((text(name)?, functions));
        at += 20;
    }
}

/// Is this one of Cygwin's or MSYS2's own programs?
pub fn is_cygwin(program: &Path) -> bool {
    static KNOWN: Mutex<Option<HashMap<PathBuf, bool>>> = Mutex::new(None);
    if let Some(&k) = KNOWN.lock().unwrap().get_or_insert_default().get(program) {
        return k;
    }
    let runtime = |n: &(String, Vec<String>)| ["msys-2.0.dll", "cygwin1.dll"].iter().any(|d| n.0.eq_ignore_ascii_case(d));
    let is = std::fs::read(program).ok().and_then(|f| image(&f)).is_some_and(|i| i.needs.iter().any(runtime));
    KNOWN.lock().unwrap().get_or_insert_default().insert(program.to_path_buf(), is);
    is
}

/// Was it built with Microsoft's compiler (and its C runtime as a DLL)?
pub fn is_msvc(program: &Path) -> bool {
    let runtime = |n: &(String, Vec<String>)| n.0.to_ascii_lowercase().starts_with("vcruntime");
    std::fs::read(program).ok().and_then(|f| image(&f)).is_some_and(|i| i.needs.iter().any(runtime))
}

/// What keeps `program` from starting with these folders on PATH: a DLL
/// that isn't there, or one that lacks a function, and who needs it.
pub fn problem(program: &Path, path: &[String]) -> Option<String> {
    let read = |p: &Path| image(&std::fs::read(p).ok()?);
    let first = read(program)?;
    let windows = PathBuf::from(std::env::var_os("SystemRoot")?);
    let system = windows.join(if first.narrow { "SysWOW64" } else { "System32" });
    let own = program.parent()?.to_path_buf();
    let dirs: Vec<PathBuf> = [own, system.clone(), windows].into_iter().chain(path.iter().map(PathBuf::from)).collect();
    let mut seen: HashMap<String, (PathBuf, HashSet<String>)> = HashMap::new();
    let mut todo = vec![(first.needs, String::new())];
    let mut lacking = None;
    while let Some((needs, by)) = todo.pop() {
        for (dll, functions) in needs {
            let l = dll.to_ascii_lowercase();
            // api-ms-win-*.dll are names for parts of Windows, not files.
            if l.starts_with("api-ms-") || l.starts_with("ext-ms-") {
                continue;
            }
            if !seen.contains_key(&l) {
                let Some(d) = dirs.iter().find(|d| d.join(&dll).is_file()) else {
                    return Some(format!("DLL not found: {dll}{by}"));
                };
                let file = d.join(&dll);
                let Some(i) = read(&file) else { continue };
                if *d != system {
                    todo.push((i.needs, format!(", which {dll} needs")));
                }
                seen.insert(l.clone(), (file, i.has));
            }
            let (file, has) = &seen[&l];
            if let Some(f) = functions.iter().find(|f| lacking.is_none() && !has.contains(*f)) {
                lacking = Some(format!("DLL of another version: {} has no {f}{by}", qcore::display_path(file)));
            }
        }
    }
    lacking
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_missing() {
        let me = std::env::current_exe().unwrap();
        let file = std::fs::read(&me).unwrap();
        let it = image(&file).unwrap();
        let names: Vec<String> = it.needs.iter().map(|n| n.0.clone()).collect();
        assert!(!it.narrow && names.iter().any(|n| n.eq_ignore_ascii_case("kernel32.dll")), "{names:?}");
        assert_eq!(problem(&me, &[]), None);
        // The same program, wanting a DLL that isn't there.
        let d = std::env::temp_dir().join(format!("qpsh-dlls-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let old = names.iter().find(|n| n.eq_ignore_ascii_case("kernel32.dll")).unwrap().as_bytes();
        let mut bad = file.clone();
        while let Some(i) = bad.windows(old.len()).position(|w| w == old) {
            bad[i..i + 8].copy_from_slice(b"nothere1");
        }
        std::fs::write(d.join("x.exe"), &bad).unwrap();
        assert_eq!(problem(&d.join("x.exe"), &[]), Some("DLL not found: nothere1.dll".into()));
        // Or a function that its DLL hasn't. (All of them: one is this test's own text.)
        let mut bad = file.clone();
        while let Some(at) = bad.windows(12).position(|w| w == b"\0CloseHandle") {
            bad[at + 1..at + 6].copy_from_slice(b"Avoid");
        }
        std::fs::write(d.join("y.exe"), &bad).unwrap();
        let p = problem(&d.join("y.exe"), &[]).unwrap().to_lowercase();
        assert!(p.starts_with("dll of another version: c:/windows/system32/kernel32.dll has no avoidhandle"), "{p}");
        std::fs::remove_dir_all(&d).unwrap();
        // Not a program, or half of one.
        assert!(image(b"MZ").is_none() && image(b"").is_none() && (1..40).all(|i| image(&file[..i * 50]).is_none()));
    }
}
