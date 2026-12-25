//! Recipes of organic's own, for libraries that neither conda-forge nor
//! vcpkg has. They are vcpkg ports: vcpkg downloads the project's own source
//! (its SHA-512 is in the recipe), builds it with the project's compiler and
//! keeps the result. A port that vcpkg has too is left to vcpkg.

use crate::value::parse_json;
use std::path::PathBuf;

type Port = (&'static str, &'static [(&'static str, &'static str)]);

static PORTS: &[Port] = include!(concat!(env!("OUT_DIR"), "/ports.rs"));

pub struct About {
    pub name: &'static str,
    pub version: String,
    pub description: String,
    pub homepage: String,
    pub license: String,
}

fn get(name: &str) -> Option<&'static Port> {
    PORTS.iter().find(|p| p.0 == name)
}

pub fn about(name: &str) -> Option<About> {
    let (name, files) = get(name)?;
    let v = parse_json(files.iter().find(|f| f.0 == "vcpkg.json")?.1).ok()?;
    let s = |k: &str| v.s(k).to_string();
    Some(About { name, version: s("version-string"), description: s("description"), homepage: s("homepage"), license: s("license") })
}

pub fn all() -> impl Iterator<Item = About> {
    PORTS.iter().filter_map(|p| about(p.0))
}

/// The port for a pkg-config module, a library or a port's own name.
pub fn find(n: &str) -> Option<&'static str> {
    let n = n.to_ascii_lowercase();
    let name = match n.as_str() {
        "bs2b" => "libbs2b",
        "caca" => "libcaca",
        "klvanc" => "libklvanc",
        "lc3" => "liblc3",
        "lcevc_dec" | "lcevc" => "lcevcdec",
        "oapv" => "openapv",
        "opencore-amrnb" | "opencore-amrwb" => "opencore-amr",
        "placebo" => "libplacebo",
        "rist" => "librist",
        "svtjpegxs" => "svt-jpeg-xs",
        "vid.stab" | "libvidstab" => "vidstab",
        "xevdb" => "xevd",
        "xeveb" => "xeve",
        "xvid" => "xvidcore",
        "zvbi-0.2" | "libzvbi" => "zvbi",
        n => n,
    };
    get(name).map(|p| p.0)
}

/// Write the recipe out for vcpkg and return its folder.
pub fn write(name: &str) -> Result<PathBuf, String> {
    let (name, files) = get(name).ok_or_else(|| format!("no recipe for {name}"))?;
    let dir = crate::conda::cache_root().join("ports").join(name);
    let err = |e: std::io::Error| format!("{}: {e}", qcore::display_path(&dir));
    std::fs::create_dir_all(&dir).map_err(err)?;
    // Files of another version of organic.
    for e in std::fs::read_dir(&dir).map_err(err)?.flatten() {
        if !files.iter().any(|f| e.file_name() == f.0) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    for (f, text) in *files {
        let p = dir.join(f);
        if std::fs::read(&p).ok().as_deref() != Some(text.as_bytes()) {
            std::fs::write(&p, text).map_err(err)?;
        }
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipes_are_whole() {
        assert!(PORTS.len() >= 20);
        for (name, files) in PORTS {
            let a = about(name).unwrap_or_else(|| panic!("{name}: vcpkg.json"));
            assert!(!a.version.is_empty() && a.homepage.starts_with("https://") && !a.description.is_empty(), "{name}");
            let port = files.iter().find(|f| f.0 == "portfile.cmake").unwrap().1;
            // Source only from the project, and only what was checked.
            assert!(port.contains("SHA512 ") && port.contains("vcpkg_install_copyright"), "{name}");
            assert!(!port.contains("SKIP_SHA512") && !port.contains("HEAD_REF"), "{name}");
            assert_eq!(files.iter().any(|f| f.0 == "CMakeLists.txt"), files.iter().any(|f| f.0 == "unix.cmake"), "{name}");
            assert_eq!(find(name), Some(*name));
        }
        for (n, port) in [("opencore-amrwb", "opencore-amr"), ("SvtJpegxs", "svt-jpeg-xs"), ("zvbi-0.2", "zvbi"), ("xevdb", "xevd"), ("lcevc_dec", "lcevcdec"), ("libcaca", "libcaca")] {
            assert_eq!(find(n), Some(port), "{n}");
        }
        assert!(find("zlib").is_none());
    }
}
