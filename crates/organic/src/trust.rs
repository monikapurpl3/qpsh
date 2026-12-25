//! Which projects' library folders may be used, as direnv does it. A
//! project's programs come before yours in PATH, so a ready-made
//! `.organic`, `.pixi` or `vcpkg_installed` that came with a download
//! must not count. Used are those organic made on this PC, and those of
//! projects the user allowed (`organic allow`).
//!
//! The list is in organic's own folder, where a project can't write. It
//! has folders by their ID in the file system, not by name: a project
//! that is renamed stays allowed, a new one in the same place isn't.

use std::collections::HashSet;
use std::io::Write;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[repr(C)]
#[derive(Default)]
struct FileIdInfo {
    volume: u64,
    id: [u8; 16],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandleEx(h: *mut core::ffi::c_void, class: i32, info: *mut FileIdInfo, size: u32) -> i32;
}

/// The volume, the ID on it and when it was made (an ID can come again).
fn id(dir: &Path) -> Option<String> {
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let f = std::fs::OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(dir).ok()?;
    let mut i = FileIdInfo::default();
    // SAFETY: an open handle, and a buffer of FILE_ID_INFO's size (18).
    if unsafe { GetFileInformationByHandleEx(f.as_raw_handle(), 18, &mut i, size_of::<FileIdInfo>() as u32) } == 0 {
        return None;
    }
    Some(format!("{:x}-{:x}-{:x}", i.volume, u128::from_le_bytes(i.id), f.metadata().ok()?.creation_time()))
}

fn file() -> PathBuf {
    crate::conda::cache_root().join("trusted")
}

/// The IDs in the list, read again when the file has changed.
fn list() -> Arc<HashSet<String>> {
    type Read = (PathBuf, u64, u64, Arc<HashSet<String>>);
    static CACHE: Mutex<Option<Read>> = Mutex::new(None);
    let path = file();
    let (len, time) = std::fs::metadata(&path).map(|m| (m.file_size(), m.last_write_time())).unwrap_or_default();
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((p, l, t, ids)) = c.as_ref() {
        if *p == path && (*l, *t) == (len, time) {
            return ids.clone();
        }
    }
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let ids: Arc<HashSet<String>> = Arc::new(text.lines().filter_map(|l| Some(l.split_once('\t')?.0.to_string())).collect());
    *c = Some((path, len, time, ids.clone()));
    ids
}

/// Whether one of these folders is in the list.
pub fn trusted(dirs: &[&Path]) -> bool {
    let ids = list();
    !ids.is_empty() && dirs.iter().any(|d| id(d).is_some_and(|i| ids.contains(&i)))
}

pub fn allow(dir: &Path) -> Result<(), String> {
    let path = file();
    let fail = |e: std::io::Error| format!("{}: {}", qcore::display_path(&path), qcore::strerror(&e));
    let id = id(dir).ok_or_else(|| format!("{}: can't identify this folder", qcore::display_path(dir)))?;
    if list().contains(&id) {
        return Ok(());
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(fail)?;
    }
    // One write, so that two at a time don't mix.
    let line = format!("{id}\t{}\n", qcore::display_path(dir));
    std::fs::OpenOptions::new().append(true).create(true).open(&path).and_then(|mut f| f.write_all(line.as_bytes())).map_err(fail)
}

/// A folder organic is about to fill: made here, so it is in the list
/// before anything can interrupt the work. Empty again, it goes.
pub struct Made(Option<PathBuf>);

pub fn make(dir: &Path) -> Result<Made, String> {
    match std::fs::create_dir(dir) {
        Ok(()) => {
            let m = Made(Some(dir.to_path_buf()));
            allow(dir).map(|_| m)
        }
        // Somebody else's, or there from before.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(Made(None)),
        Err(e) => Err(format!("{}: {}", qcore::display_path(dir), qcore::strerror(&e))),
    }
}

impl Drop for Made {
    fn drop(&mut self) {
        if let Some(d) = &self.0 {
            if std::fs::read_dir(d).is_ok_and(|mut r| r.next().is_none()) {
                let _ = deny(&[d]);
                let _ = std::fs::remove_dir(d);
            }
        }
    }
}

/// Take folders off the list; whether one was on it.
pub fn deny(dirs: &[&Path]) -> Result<bool, String> {
    let path = file();
    let ids: Vec<String> = dirs.iter().filter_map(|d| id(d)).collect();
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let kept: String = text.lines().filter(|l| !ids.iter().any(|i| l.split('\t').next() == Some(i))).map(|l| format!("{l}\n")).collect();
    if kept.len() == text.len() {
        return Ok(false);
    }
    let new = path.with_extension(format!("{}", std::process::id()));
    std::fs::write(&new, kept).and_then(|_| std::fs::rename(&new, &path)).map_err(|e| format!("{}: {}", qcore::display_path(&path), qcore::strerror(&e)))?;
    Ok(true)
}

/// The folders whose trust decides about a prefix found in `project`: the
/// ones a tool made around it, and the project's. (vcpkg works in a folder
/// inside `.organic`, which is a project of its own to it.)
pub fn deciding<'a>(root: &'a Path, project: &'a Path) -> Vec<&'a Path> {
    let made = |p: &&Path| p.file_name().is_some_and(|n| [".organic", ".pixi", "vcpkg_installed"].iter().any(|m| n.eq_ignore_ascii_case(m)));
    root.ancestors().filter(made).chain([project]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_decides() {
        let p = |s: &str| s.replace('\\', "/");
        let d = |root: &str, project: &str| deciding(Path::new(root), Path::new(project)).iter().map(|x| p(&x.to_string_lossy())).collect::<Vec<_>>();
        assert_eq!(d("C:/x/.organic/env/Library", "C:/x"), ["C:/x/.organic", "C:/x"]);
        assert_eq!(d("C:/x/vcpkg_installed/x64-windows", "C:/x"), ["C:/x/vcpkg_installed", "C:/x"]);
        let v = "C:/x/.organic/vcpkg-gnu";
        assert_eq!(d(&format!("{v}/vcpkg_installed/t"), v), [&format!("{v}/vcpkg_installed"), "C:/x/.organic", v]);
    }
}
