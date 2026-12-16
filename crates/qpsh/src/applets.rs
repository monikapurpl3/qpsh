//! The in-process applet table: coreutils, grep/sed, awk.

use crate::shell::lookup::AppletFn;
use std::collections::HashMap;
use std::sync::OnceLock;

type Table = &'static [(&'static str, AppletFn)];

fn tables() -> Vec<Table> {
    vec![
        // Order matters: earlier tables win on duplicate names.
        qtext::APPLETS,
        qawk::APPLETS,
        qutils::APPLETS,
        organic::APPLETS,
        qarchive::APPLETS,
        qdev::APPLETS,
    ]
}

fn map() -> &'static HashMap<&'static str, AppletFn> {
    static MAP: OnceLock<HashMap<&'static str, AppletFn>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut m = HashMap::new();
        for t in tables() {
            for (name, f) in t.iter() {
                m.entry(*name).or_insert(*f);
            }
        }
        m
    })
}

/// Find an applet; returns its entry point and canonical name.
pub fn find(name: &str) -> Option<(AppletFn, &'static str)> {
    let m = map();
    if let Some((k, f)) = m.get_key_value(name) {
        return Some((*f, *k));
    }
    // Windows names are case-insensitive: `LS.EXE` → ls.
    if name.bytes().any(|b| b.is_ascii_uppercase()) {
        let l = name.to_ascii_lowercase();
        if let Some((k, f)) = m.get_key_value(l.as_str()) {
            return Some((*f, *k));
        }
    }
    None
}

/// All applet names, sorted.
pub fn names() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = map().keys().copied().collect();
    v.sort_unstable();
    v
}
