//! qutils — native GNU-coreutils-compatible applets for qpsh.
//!
//! Every applet has the signature `fn(&[String], &mut qcore::Ctx) -> i32`
//! and runs in-process: it never touches the process cwd/env, never exits
//! the process and never panics on bad input.

pub mod common;
pub mod meta;
pub mod time;
pub mod win;

pub mod cat;
pub mod date;
pub mod diff;
pub mod dd;
pub mod dump;
pub mod hash;
pub mod sort;
pub mod stat;
pub mod textops;
pub mod xargs;
pub mod find;
pub mod sysinfo;
pub mod misc;
pub mod paths;
pub mod ls;
pub mod fileops;
pub mod expr;
pub mod getopt;
pub mod printf;
pub mod test;
pub mod gzip;
pub mod extra;

pub use common::Applet;

/// Per-module applet tables.
pub const TABLES: &[&[(&str, Applet)]] = &[
    cat::APPLETS,
    date::APPLETS,
    diff::APPLETS,
    dd::APPLETS,
    dump::APPLETS,
    hash::APPLETS,
    sort::APPLETS,
    stat::APPLETS,
    textops::APPLETS,
    xargs::APPLETS,
    find::APPLETS,
    sysinfo::APPLETS,
    misc::APPLETS,
    paths::APPLETS,
    ls::APPLETS,
    fileops::APPLETS,
    expr::APPLETS,
    getopt::APPLETS,
    printf::APPLETS,
    test::APPLETS,
    gzip::APPLETS,
    extra::APPLETS,
];

const fn count() -> usize {
    let mut n = 0;
    let mut i = 0;
    while i < TABLES.len() {
        n += TABLES[i].len();
        i += 1;
    }
    n
}

const N: usize = count();

const fn flatten() -> [(&'static str, Applet); N] {
    let mut out: [(&'static str, Applet); N] = [("", common::dummy); N];
    let mut k = 0;
    let mut i = 0;
    while i < TABLES.len() {
        let t = TABLES[i];
        let mut j = 0;
        while j < t.len() {
            out[k] = t[j];
            k += 1;
            j += 1;
        }
        i += 1;
    }
    out
}

const ALL: [(&str, Applet); N] = flatten();

/// All applets: (name, entry point).
pub const APPLETS: &[(&str, Applet)] = &ALL;

/// Look up an applet by name.
pub fn find(name: &str) -> Option<Applet> {
    APPLETS.iter().find(|(n, _)| *n == name).map(|(_, f)| *f)
}

/// Split a PATH value (`;`-separated, or `:`-separated POSIX style with
/// drive letters kept intact).
pub fn paths_list(path: &str) -> Vec<String> {
    paths::split_path_list(path)
}

/// Width of the console attached to the process's stdout, if any (for
/// hosts that implement `Host::term_width`).
pub fn console_width() -> Option<usize> {
    win::console_width()
}

#[cfg(test)]
mod tests {
    #[test]
    fn unique_names() {
        let mut names: Vec<&str> = super::APPLETS.iter().map(|(n, _)| *n).collect();
        let total = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), total, "duplicate applet names");
        assert!(super::find("cat").is_some());
    }
}
