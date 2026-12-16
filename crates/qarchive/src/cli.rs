//! Shared command-line plumbing for the compressors: reading inputs,
//! naming and writing outputs (-c/-k/-f), sizes and ratios.

use qcore::Ctx;
use std::io::Write;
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

pub fn read_all(ctx: &mut Ctx) -> std::io::Result<Vec<u8>> {
    let mut v = Vec::new();
    ctx.stdin.read_to_end(&mut v)?;
    Ok(v)
}

/// The OS error text without Rust's " (os error N)".
pub fn os_msg(e: &std::io::Error) -> String {
    qcore::strerror(e)
}

pub fn write_stdout(ctx: &mut Ctx, data: &[u8]) -> std::io::Result<()> {
    ctx.stdout.write_all(data)?;
    ctx.stdout.flush()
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

/// Write `data` to `out` (refusing to replace an existing file unless
/// `force`), then copy the input's times and read-only flag.
pub fn write_output(out: &Path, data: &[u8], force: bool, meta: Option<&std::fs::Metadata>) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true);
    if force {
        o.create(true).truncate(true);
        // A read-only target cannot be truncated: drop the flag first.
        if let Ok(m) = std::fs::metadata(out) {
            if m.permissions().readonly() {
                let mut p = m.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                p.set_readonly(false);
                let _ = std::fs::set_permissions(out, p);
            }
        }
    } else {
        o.create_new(true);
    }
    let mut f = o.open(out)?;
    if let Err(e) = f.write_all(data) {
        drop(f);
        let _ = std::fs::remove_file(out);
        return Err(e);
    }
    if let Some(m) = meta {
        let mut t = std::fs::FileTimes::new();
        if let Ok(a) = m.accessed() {
            t = t.set_accessed(a);
        }
        if let Ok(w) = m.modified() {
            t = t.set_modified(w);
        }
        let _ = f.set_times(t);
        drop(f);
        if m.permissions().readonly() {
            let _ = std::fs::set_permissions(out, m.permissions());
        }
    }
    Ok(())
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
