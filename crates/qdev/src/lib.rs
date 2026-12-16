//! Developer tools for build scripts: patch, m4 (and more).

pub type Applet = fn(&[String], &mut qcore::Ctx) -> i32;

pub const APPLETS: &[(&str, Applet)] = &[];
