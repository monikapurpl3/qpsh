//! Archive and compression: tar, xz/lzma, bzip2, zstd (libraries used by
//! organic, and the command-line tools).

pub mod archive;
pub mod bzip2;
pub mod cli;
pub mod lzma;
pub mod lzma_enc;
pub mod xz;
pub mod xzcli;
pub mod zstd;

pub type Applet = fn(&[String], &mut qcore::Ctx) -> i32;

pub const APPLETS: &[(&str, Applet)] = &[
    ("xz", xzcli::xz),
    ("unxz", xzcli::xz),
    ("xzcat", xzcli::xz),
    ("lzma", xzcli::xz),
    ("unlzma", xzcli::xz),
    ("lzcat", xzcli::xz),
];

#[cfg(test)]
mod tests;
