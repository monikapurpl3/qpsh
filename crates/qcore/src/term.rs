//! OSC sequences for the terminal: what several tools need of them.

use std::io::Write;

/// Ends a sequence.
pub const ST: &str = "\x1b\\";

/// Text inside a sequence: a control character would end it, and the
/// terminal would take what comes after for the next one.
pub fn plain(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// `C:/a b` as `file:///C:/a%20b`. Without the computer's name, which
/// Windows Terminal refuses in links.
pub fn file_url(path: &str) -> String {
    let path = match path.strip_prefix(r"\\?\") {
        Some(p) => p.strip_prefix(r"UNC\").map(|p| format!("//{p}")).unwrap_or_else(|| p.to_string()),
        None => path.to_string(),
    };
    let path = crate::normalize(&path);
    let mut out = String::from(if path.starts_with("//") {
        "file:"
    } else if path.starts_with('/') {
        "file://"
    } else {
        "file:///"
    });
    for &b in path.as_bytes() {
        if b.is_ascii_alphanumeric() || b"/:-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `text` as a link to `url` (OSC 8, ended by BEL as GNU ls does).
pub fn link(url: &str, text: &str) -> String {
    format!("\x1b]8;;{url}\x07{text}\x1b]8;;\x07")
}

/// Send a sequence to the terminal, wherever the output goes.
pub fn send(seq: &str) -> std::io::Result<()> {
    std::fs::OpenOptions::new().read(true).write(true).open("CONOUT$")?.write_all(seq.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(file_url("C:/a b/ž%.txt"), "file:///C:/a%20b/%C5%BE%25.txt");
        assert_eq!(file_url(r"\\server\share\x"), "file://server/share/x");
        assert_eq!(file_url("/x"), "file:///x");
        assert_eq!(file_url(r"\\?\C:\a\.\b\..\c"), "file:///C:/a/c");
        assert_eq!(file_url(r"\\?\UNC\s\t\u"), "file://s/t/u");
        assert_eq!(plain("a\x1b]0;b\x07\u{9d}c\n"), "a]0;bc");
        assert_eq!(link("u", "t"), "\x1b]8;;u\x07t\x1b]8;;\x07");
    }
}
