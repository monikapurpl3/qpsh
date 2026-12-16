//! Archive and compression tools: tar, xz/lzma, bzip2 (and more).

pub type Applet = fn(&[String], &mut qcore::Ctx) -> i32;

pub const APPLETS: &[(&str, Applet)] = &[];
