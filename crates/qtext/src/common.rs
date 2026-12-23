//! Helpers shared by the text applets.

use qcore::{Ctx, Dev};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub(crate) const OUTBUF: usize = 64 * 1024;

/// Kind of a long option: takes no argument, requires one, or takes an
/// optional `=VALUE`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Arg {
    No,
    Req,
    Opt,
}

/// Resolve a (possibly abbreviated) long option name.
pub(crate) fn resolve_long(name: &str, table: &[(&'static str, Arg)]) -> Result<(&'static str, Arg), String> {
    if let Some(&(n, a)) = table.iter().find(|(n, _)| *n == name) {
        return Ok((n, a));
    }
    let cands: Vec<&(&str, Arg)> = table.iter().filter(|(n, _)| n.starts_with(name)).collect();
    match cands.len() {
        1 => Ok((cands[0].0, cands[0].1)),
        0 => Err(format!("unrecognized option '--{name}'")),
        _ => {
            // Aliases with identical meaning (color/colour) are not ambiguous.
            if cands.iter().all(|(n, _)| n.starts_with("colo")) {
                return Ok((cands[0].0, cands[0].1));
            }
            Err(format!("option '--{name}' is ambiguous"))
        }
    }
}

/// An input source named by an operand.
pub(crate) enum Src {
    Stdin,
    Null,
    File(File),
}

/// Open an operand: `-` and `/dev/stdin` are stdin; `/dev/null` is empty.
pub(crate) fn open_src(cwd: &Path, op: &str) -> io::Result<Src> {
    if op == "-" {
        return Ok(Src::Stdin);
    }
    match qcore::special_dev(op) {
        Some(Dev::Stdin) | Some(Dev::Fd(0)) => return Ok(Src::Stdin),
        Some(Dev::Null) | Some(Dev::Zero) => return Ok(Src::Null),
        Some(Dev::Clipboard) => return qcore::clipboard::reader().map(Src::File),
        _ => {}
    }
    let p = qcore::resolve(cwd, op);
    if p.is_dir() {
        return Err(io::Error::new(io::ErrorKind::IsADirectory, "Is a directory"));
    }
    File::open(&p).map(Src::File)
}

/// Open a file that may be the clipboard.
pub(crate) fn open_file(cwd: &Path, op: &str) -> io::Result<File> {
    match qcore::special_dev(op) {
        Some(Dev::Clipboard) => qcore::clipboard::reader(),
        _ => File::open(resolve(cwd, op)),
    }
}

pub(crate) fn resolve(cwd: &Path, op: &str) -> PathBuf {
    qcore::resolve(cwd, op)
}

/// Read a whole operand (for `-f FILE` and the like).
pub(crate) fn read_operand(ctx: &mut Ctx, op: &str) -> io::Result<Vec<u8>> {
    let mut v = Vec::new();
    match open_src(ctx.cwd, op)? {
        Src::Stdin => {
            ctx.stdin.read_to_end(&mut v)?;
        }
        Src::Null => {}
        Src::File(mut f) => {
            f.read_to_end(&mut v)?;
        }
    }
    Ok(v)
}

/// Display form of an operand: forward slashes.
pub(crate) fn display(op: &str) -> String {
    op.replace('\\', "/")
}

/// Parse a non-negative decimal number (with overflow saturation).
pub(crate) fn parse_num(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(s.bytes().fold(0u64, |a, b| a.saturating_mul(10).saturating_add((b - b'0') as u64)))
}
