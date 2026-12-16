//! Developer tools: patch (and m4).

pub mod patch;

pub type Applet = fn(&[String], &mut qcore::Ctx) -> i32;

pub const APPLETS: &[(&str, Applet)] = &[("patch", patch::patch)];
