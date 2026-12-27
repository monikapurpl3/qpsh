//! Colours, for a terminal only. The text stays what GNU make says.

const NONE: &str = "\x1b[0m";

pub fn dim(s: &str) -> String {
    format!("\x1b[2m{s}{NONE}")
}

/// A command line as it is shown before it runs: the program, and the file it
/// makes (`-o x.o`).
pub fn command(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 24);
    let (mut rest, mut program, mut result) = (line, false, false);
    while !rest.is_empty() {
        let gap = rest.len() - rest.trim_start().len();
        out.push_str(&rest[..gap]);
        rest = &rest[gap..];
        if rest.is_empty() {
            break;
        }
        let n = word(rest);
        let w = &rest[..n];
        rest = &rest[n..];
        // `gcc ... -o x; strip x`
        let (w, end) = if w.ends_with(';') && !w.ends_with("\\;") { w.split_at(w.trim_end_matches(';').len()) } else { (w, "") };
        if w.is_empty() {
        } else if result {
            result = false;
            out.push_str(&format!("\x1b[1m{w}{NONE}"));
        } else if !program {
            // `NAME=value gcc ...`
            let assigns = w.split_once('=').is_some_and(|(k, _)| !k.is_empty() && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'));
            program = !assigns;
            if assigns { out.push_str(w) } else { out.push_str(&format!("\x1b[36m{w}{NONE}")) }
        } else if w == "-o" {
            result = true;
            out.push_str(w);
        } else if matches!(w, "&&" | "||" | "|") {
            program = false;
            out.push_str(w);
        } else if let Some(at) = ["-Fo", "/Fo", "-Fe", "/Fe", "-OUT:", "/OUT:", "-out:", "/out:"].iter().find(|o| w.starts_with(**o) && w.len() > o.len()).map(|o| o.len()) {
            out.push_str(&format!("{}\x1b[1m{}{NONE}", &w[..at], &w[at..]));
        } else {
            out.push_str(w);
        }
        if !end.is_empty() {
            out.push_str(end);
            (program, result) = (false, false);
        }
    }
    out
}

/// The length of the word that `s` begins with, quotes and all.
fn word(s: &str) -> usize {
    let mut quote = None;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if std::mem::take(&mut escaped) {
            continue;
        }
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some('\''), _) => {}
            (_, '\\') => escaped = true,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, c) if c.is_whitespace() => return i,
            _ => {}
        }
    }
    s.len()
}

/// A line for stderr: `***` and what follows, or a warning.
pub fn message(line: &str) -> String {
    let (text, end) = line.split_at(line.trim_end_matches('\n').len());
    if let Some(at) = text.find("*** ") {
        return format!("{}\x1b[1;31m{}{NONE}{end}", &text[..at], &text[at..]);
    }
    if let Some(at) = text.find("warning: ").or_else(|| text.ends_with(" (ignored)").then(|| text.find('[').unwrap_or(0))) {
        return format!("{}\x1b[33m{}{NONE}{end}", &text[..at], &text[at..]);
    }
    line.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With `<c>` for the program, `<b>` for what it makes and `<>` for the end.
    fn marks(s: &str) -> String {
        s.replace("\x1b[36m", "<c>").replace("\x1b[1m", "<b>").replace("\x1b[1;31m", "<r>").replace("\x1b[33m", "<y>").replace(NONE, "<>")
    }

    #[test]
    fn commands() {
        for (line, want) in [
            ("gcc -O2 -c a.c -o a.o", "<c>gcc<> -O2 -c a.c -o <b>a.o<>"),
            ("CC=x  'my cc' -o \"a b.o\" c", "CC=x  <c>'my cc'<> -o <b>\"a b.o\"<> c"),
            ("cl -c a.c -Foa.obj; link /OUT:a.exe", "<c>cl<> -c a.c -Fo<b>a.obj<>; <c>link<> /OUT:<b>a.exe<>"),
            ("cd x && make -o y", "<c>cd<> x && <c>make<> -o <b>y<>"),
            ("  echo a\\ b\n\tcat -o", "  <c>echo<> a\\ b\n\tcat -o"),
            ("", ""),
            ("find . -exec rm {} \\; é", "<c>find<> . -exec rm {} \\; é"),
        ] {
            assert_eq!(marks(&command(line)), want);
            // Only colours are added.
            assert_eq!(marks(&command(line)).replace("<c>", "").replace("<b>", "").replace("<>", ""), line);
        }
    }

    #[test]
    fn messages() {
        assert_eq!(marks(&message("make: *** [Makefile:3: x] Error 1\n")), "make: <r>*** [Makefile:3: x] Error 1<>\n");
        assert_eq!(marks(&message("Makefile:3: warning: overriding recipe\n")), "Makefile:3: <y>warning: overriding recipe<>\n");
        assert_eq!(marks(&message("make: [Makefile:3: x] Error 1 (ignored)\n")), "make: <y>[Makefile:3: x] Error 1 (ignored)<>\n");
        assert_eq!(message("a: b\n"), "a: b\n");
    }
}
