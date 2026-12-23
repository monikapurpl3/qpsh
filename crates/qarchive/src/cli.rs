//! Shared command-line plumbing for the compressors: reading inputs,
//! naming and writing outputs (-c/-k/-f), sizes and ratios.

use qcore::Ctx;
use std::path::{Path, PathBuf};

/// Exit status of a run: 0 ok, 1 error, 2 warning (errors win).
#[derive(Default)]
pub struct Status(pub i32);

impl Status {
    pub fn error(&mut self) {
        self.0 = 1;
    }
    pub fn warn(&mut self) {
        if self.0 == 0 {
            self.0 = 2;
        }
    }
}

/// Parse a size like `64MiB`, `8M`, `1k`, `4096`.
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let digits = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let n: u64 = s[..digits].parse().ok()?;
    let mult = match &s[digits..] {
        "" => 1,
        "k" | "K" | "KiB" | "Ki" | "kB" | "KB" => 1 << 10,
        "m" | "M" | "MiB" | "Mi" | "MB" => 1 << 20,
        "g" | "G" | "GiB" | "Gi" | "GB" => 1 << 30,
        _ => return None,
    };
    n.checked_mul(mult)
}

/// xz's size format: "123 B" below 10000 bytes, else one decimal in the
/// smallest binary unit that keeps the number below 10000.
pub fn nice_size(v: u64) -> String {
    if v < 10000 {
        return format!("{v} B");
    }
    let units = ["KiB", "MiB", "GiB", "TiB"];
    let mut d = v as f64;
    let mut u = 0;
    loop {
        d /= 1024.0;
        if d <= 9999.9 || u == units.len() - 1 {
            break;
        }
        u += 1;
    }
    format!("{d:.1} {}", units[u])
}

/// Compressed/uncompressed with three decimals; "---" when above 9.999.
pub fn ratio(comp: u64, uncomp: u64) -> String {
    if uncomp == 0 {
        return "---".into();
    }
    let r = comp as f64 / uncomp as f64;
    if r > 9.999 { "---".into() } else { format!("{r:.3}") }
}

/// A list of names from stdin.
pub fn read_all(ctx: &mut Ctx) -> Vec<u8> {
    let mut v = Vec::new();
    let _ = ctx.stdin.read_to_end(&mut v);
    v
}

/// The OS error text without Rust's " (os error N)".
pub fn os_msg(e: &std::io::Error) -> String {
    qcore::strerror(e)
}

/// What kind of input path this is.
pub enum InputKind {
    File(std::fs::Metadata),
    Dir,
    Missing(std::io::Error),
}

pub fn input_kind(p: &Path) -> InputKind {
    match std::fs::metadata(p) {
        Ok(m) if m.is_dir() => InputKind::Dir,
        Ok(m) => InputKind::File(m),
        Err(e) => InputKind::Missing(e),
    }
}

/// Remove an input after it was replaced by its (de)compressed copy.
pub fn remove_input(p: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            if let Ok(m) = std::fs::metadata(p) {
                let mut perm = m.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perm.set_readonly(false);
                let _ = std::fs::set_permissions(p, perm);
            }
            std::fs::remove_file(p)
        }
        r => r,
    }
}

pub fn resolve(ctx: &Ctx, name: &str) -> PathBuf {
    qcore::resolve(ctx.cwd, name)
}

/// Worker threads for "0 = all cores".
pub fn cores() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}
