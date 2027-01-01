//! Pages that make and organic write: one HTML file each, which needs nothing else and
//! nothing from the network, light or dark as the reader's system is.

use std::fmt::Write;

/// `s` as text in a page or in an attribute's quotes. What a build prints can be
/// anything, and must not become a part of the page.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 16);
    escape_to(s, &mut out);
    out
}

pub fn escape_to(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\t' | '\n' => out.push(c),
            '\r' => {}
            c if c.is_control() => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
}

/// The page up to where its content starts. `script` is the only one that the browser
/// will run ([`end`] puts it in), and nothing is loaded from elsewhere.
pub fn start(title: &str, style: &str, script: &str) -> String {
    let mut h = String::with_capacity(1 << 14);
    let scripts = if script.is_empty() { String::new() } else { format!("; script-src 'sha256-{}'", crate::clipboard::base64(&crate::hash::sha256(script.as_bytes()))) };
    let _ = write!(
        h,
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'{scripts}\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <meta name=\"color-scheme\" content=\"light dark\">\n\
         <title>{}</title>\n<style>\n{STYLE}{style}</style>\n</head>\n<body>\n<main>\n",
        escape(title)
    );
    h
}

/// The rest of it. `by`: what made the page.
pub fn end(h: &mut String, by: &str, script: &str) {
    let _ = write!(h, "<footer>{}</footer>\n</main>\n", escape(by));
    if !script.is_empty() {
        let _ = writeln!(h, "<script>{script}</script>");
    }
    h.push_str("</body>\n</html>\n");
}

/// A number with what it counts: the figures at the top of a page.
pub fn tile(h: &mut String, value: &str, label: &str) {
    let _ = writeln!(h, "<div class=\"tile\"><b>{}</b><span>{}</span></div>", escape(value), escape(label));
}

/// `1.4 s`, `3 min 20 s`, `1 h 5 min`.
pub fn time(secs: f64) -> String {
    let s = secs.round() as u64;
    match s {
        _ if secs < 0.9995 => format!("{:.0} ms", secs * 1000.0),
        _ if secs < 59.95 => format!("{secs:.1} s"),
        ..3600 => format!("{} min {} s", s / 60, s % 60),
        _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

const STYLE: &str = "\
:root {
  color-scheme: light;
  --page: #f7f7f7; --card: #ffffff; --text: #191919; --soft: #666666; --line: #e3e3e3;
  --mark: #257de0; --wash: #e9f2fd; --bad: #dc3c3d; --bad-wash: #fdeeee; --warn: #fbb315; --warn-wash: #fff7e2; --good: #0aac23;
}
@media (prefers-color-scheme: dark) {
  :root {
    color-scheme: dark;
    --page: #111111; --card: #191919; --text: #efefef; --soft: #9c9c9c; --line: #333333;
    --mark: #338ced; --wash: #17283c; --bad: #dc3c3d; --bad-wash: #3a1b1b; --warn: #fbb315; --warn-wash: #362a10; --good: #0aac23;
  }
}
* { box-sizing: border-box; }
body { margin: 0; background: var(--page); color: var(--text); font: 15px/1.5 \"Segoe UI Variable Text\", \"Segoe UI\", system-ui, sans-serif; }
main { max-width: 1180px; margin: 0 auto; padding: 32px 20px 48px; }
h1 { font-size: 26px; line-height: 1.25; font-weight: 600; margin: 0 0 4px; overflow-wrap: anywhere; }
h2 { font-size: 17px; font-weight: 600; margin: 0 0 4px; }
p { margin: 0 0 12px; }
.soft, footer { color: var(--soft); }
.soft, footer, .long { overflow-wrap: anywhere; }
td { overflow-wrap: break-word; }
th, .whole { white-space: nowrap; }
footer { margin-top: 24px; font-size: 13px; }
section { background: var(--card); border: 1px solid var(--line); border-radius: 10px; padding: 18px 20px; margin-top: 18px; }
.tiles { display: flex; flex-wrap: wrap; gap: 12px; margin-top: 18px; }
.tile { background: var(--card); border: 1px solid var(--line); border-radius: 10px; padding: 12px 18px; min-width: 130px; }
.tile b { display: block; font-size: 24px; font-weight: 600; line-height: 1.3; }
.tile span { color: var(--soft); font-size: 13px; }
table { border-collapse: collapse; width: 100%; font-size: 14px; }
th { text-align: left; font-weight: 600; color: var(--soft); font-size: 13px; }
th, td { padding: 6px 14px 6px 0; border-bottom: 1px solid var(--line); vertical-align: top; }
tr:last-child td { border-bottom: 0; }
.n { text-align: right; font-variant-numeric: tabular-nums; white-space: nowrap; }
a { color: inherit; text-decoration-color: var(--mark); text-underline-offset: 2px; }
a:hover { text-decoration-thickness: 2px; }
:focus-visible { outline: 2px solid var(--mark); outline-offset: 2px; border-radius: 3px; }
summary { cursor: pointer; }
pre, code { font-family: \"Cascadia Mono\", Consolas, monospace; font-size: 13px; }
pre { margin: 0; white-space: pre-wrap; overflow-wrap: anywhere; line-height: 1.5; }
.scroll { overflow: auto; }
@media print { body { background: none; } section, .tile { break-inside: avoid; } }
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_becomes_part_of_the_page() {
        assert_eq!(escape("a<script>\"&'\x07\r\n"), "a&lt;script&gt;&quot;&amp;&#39;\u{fffd}\n");
        let mut h = start("<b>", "", "let a = 1;");
        end(&mut h, "x", "let a = 1;");
        // `printf 'let a = 1;' | openssl dgst -sha256 -binary | base64`
        assert!(h.contains("script-src 'sha256-") && h.contains("<title>&lt;b&gt;</title>"), "{h}");
        assert!(!start("t", "", "").contains("script-src"));
    }

    #[test]
    fn times() {
        let t: Vec<String> = [0.0123, 1.449, 59.97, 200.0, 3900.0].map(time).into();
        assert_eq!(t, ["12 ms", "1.4 s", "1 min 0 s", "3 min 20 s", "1 h 5 min"]);
    }
}
