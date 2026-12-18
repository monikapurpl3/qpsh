//! Developer tools: patch, m4.

pub mod m4;
pub mod patch;

pub type Applet = fn(&[String], &mut qcore::Ctx) -> i32;

pub const APPLETS: &[(&str, Applet)] = &[("m4", m4::m4), ("patch", patch::patch)];
