//! qtext — `grep`/`egrep`/`fgrep` and `sed` applets.

mod common;
mod grep;
mod sed;

pub type Applet = fn(&[String], &mut qcore::Ctx) -> i32;

pub const APPLETS: &[(&str, Applet)] = &[
    ("grep", grep::grep_main),
    ("egrep", grep::grep_main),
    ("fgrep", grep::grep_main),
    ("sed", sed::sed_main),
];

#[cfg(test)]
mod tests;
