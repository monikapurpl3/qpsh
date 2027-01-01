//! bash history expansion for interactive lines: `!!`, `!n`, `!-n`,
//! `!str`, `!?str?`, word designators (`!$ !^ !* !:n-m`), modifiers
//! (`:h :t :r :e :p :s/a/b/ :gs/a/b/ :&`) and `^old^new^`.

/// Outcome of expanding one input line.
pub enum Expanded {
    /// No `!` or `^` event in the line: run it as typed.
    Unchanged,
    /// The expanded line; `print_only` when a `:p` modifier was used.
    Line { text: String, print_only: bool },
}

/// Split a history line into words the way bash does for designators:
/// blanks separate words, quotes group, and `| & ; < > ( )` stand alone, but
/// `2>`, `$(a b)`, `<(a b)` and `+(a|b)` belong together.
pub fn words(line: &str) -> Vec<String> {
    let c: Vec<char> = line.chars().collect();
    let mut v = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if c[i].is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        let digits = c[i..].iter().take_while(|x| x.is_ascii_digit()).count();
        let inside = |i: usize| c.get(i + 1) == Some(&'(') && "$<>+@!*?".contains(c[i]);
        if (digits == 0 || matches!(c.get(i + digits), Some('<' | '>'))) && c.get(i + digits).is_some_and(|x| "|&;<>()".contains(*x)) && !inside(i) {
            i += digits;
            let op = c[i];
            i += 1;
            if "|&;<>".contains(op) {
                while i < c.len() && (c[i] == op || matches!((op, c[i]), ('<' | '>', '&') | ('&', '>') | ('<', '>') | ('>', '|') | ('|', '&') | ('<', '-'))) && i - start - digits < 3 {
                    i += 1;
                }
                // `2>&1` is one word.
                if c[i - 1] == '&' && matches!(op, '<' | '>') {
                    while c.get(i).is_some_and(|x| x.is_ascii_digit() || *x == '-') {
                        i += 1;
                    }
                }
            }
            v.push(c[start..i].iter().collect());
            continue;
        }
        let mut q: Option<char> = None;
        while i < c.len() {
            let ch = c[i];
            match q {
                Some(qc) => {
                    if ch == '\\' && qc == '"' && i + 1 < c.len() {
                        i += 1;
                    } else if ch == qc {
                        q = None;
                    }
                }
                None => {
                    if inside(i) {
                        let mut depth = 0;
                        i += 1;
                        while i < c.len() {
                            depth += (c[i] == '(') as i32 - (c[i] == ')') as i32;
                            if depth == 0 {
                                break;
                            }
                            i += 1;
                        }
                        i = (i + 1).min(c.len());
                        continue;
                    }
                    if ch.is_whitespace() || "|&;<>()".contains(ch) {
                        break;
                    }
                    if ch == '\\' && i + 1 < c.len() {
                        i += 1;
                    } else if ch == '\'' || ch == '"' || ch == '`' {
                        q = Some(ch);
                    }
                }
            }
            i += 1;
        }
        v.push(c[start..i.min(c.len())].iter().collect());
    }
    v
}

fn find_event(hist: &[String], spec: &str, substring: bool) -> Option<String> {
    hist.iter().rev().find(|h| if substring { h.contains(spec) } else { h.starts_with(spec) }).cloned()
}

/// Apply one `s/old/new/` (or `&` repeat) to `text`.
fn substitute(text: &str, old: &str, new: &str, global: bool) -> Option<String> {
    if old.is_empty() || !text.contains(old) {
        return None;
    }
    let new = new.replace('&', old);
    Some(if global { text.replace(old, &new) } else { text.replacen(old, &new, 1) })
}

struct Cursor<'a> {
    c: &'a [char],
    i: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }
    fn num(&mut self) -> Option<usize> {
        let s = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        if self.i > s { self.c[s..self.i].iter().collect::<String>().parse().ok() } else { None }
    }
}

/// Parse `old/new/` after `s` with delimiter `d`; returns (old, new).
fn parse_subst(cur: &mut Cursor, d: char) -> (String, String) {
    let mut parts = [String::new(), String::new()];
    for part in parts.iter_mut() {
        while let Some(ch) = cur.peek() {
            cur.i += 1;
            if ch == d {
                break;
            }
            if ch == '\\' && cur.peek() == Some(d) {
                part.push(d);
                cur.i += 1;
                continue;
            }
            part.push(ch);
        }
    }
    let [a, b] = parts;
    (a, b)
}

/// Expand history references in `line`. `hist` is the history so far
/// (oldest first), not including `line`. `last_subst` keeps the previous
/// `s/old/new/` for `:&` and `^old^new`. `heredocs`: where their texts are
/// ([`super::parser::Parser::heredocs`]); a `!` in them is only a `!`.
/// `extglob`: `!(...)` is a pattern. `posix`: double quotes protect a `!`, too.
pub fn expand(line: &str, (extglob, posix): (bool, bool), heredocs: &[(usize, usize)], hist: &[String], last_subst: &mut Option<(String, String)>) -> Result<Expanded, String> {
    // For `%`.
    let mut searched: Option<String> = None;
    let c: Vec<char> = line.chars().collect();
    if !c.contains(&'!') && c.first() != Some(&'^') {
        return Ok(Expanded::Unchanged);
    }
    // Quick substitution: ^old^new^
    if c.first() == Some(&'^') {
        let mut cur = Cursor { c: &c, i: 1 };
        let (old, new) = parse_subst(&mut cur, '^');
        let rest: String = c[cur.i..].iter().collect();
        let prev = hist.last().ok_or("!!: event not found")?;
        let s = substitute(prev, &old, &new, false).ok_or(format!("^{old}^{new}: substitution failed"))?;
        *last_subst = Some((old, new));
        return Ok(Expanded::Line { text: s + &rest, print_only: false });
    }
    let mut out = String::new();
    let mut changed = false;
    let mut print_only = false;
    let mut i = 0;
    let mut squote = false;
    let mut dquote = false;
    // `$(` in double quotes: single ones count there.
    let mut subs = 0;
    // In $'...', where a backslash goes before a quote.
    let mut ansi = false;
    while i < c.len() {
        if let Some(&(_, end)) = heredocs.iter().find(|(s, e)| (*s..*e).contains(&i)) {
            out.extend(&c[i..end]);
            i = end;
            continue;
        }
        let ch = c[i];
        // A comment.
        if ch == '#' && !squote && !dquote && (i == 0 || c[i - 1].is_whitespace() || ";&|(".contains(c[i - 1])) {
            let end = c[i..].iter().position(|&x| x == '\n').map_or(c.len(), |n| i + n);
            out.extend(&c[i..end]);
            i = end;
            continue;
        }
        // (bash only looks at what is right before the `!`: `\\\\!x` is protected, too.)
        let run = c[i..].iter().take_while(|x| **x == '\\').count();
        if run > 1 && !squote && c.get(i + run) == Some(&'!') {
            out.extend(&c[i..i + run + 1]);
            i += run + 1;
            continue;
        }
        if ch == '\\' && (!squote || ansi) && i + 1 < c.len() {
            // A backslash protects the next character (`!` included) and
            // stays in the line for the parser to remove.
            out.push(ch);
            out.push(c[i + 1]);
            i += 2;
            continue;
        }
        if !squote && (ch == '(' && out.ends_with('$') || ch == ')' && subs > 0) {
            subs = if ch == '(' { subs + 1 } else { subs - 1 };
        }
        if ch == '\'' && (!dquote || subs > 0) {
            squote = !squote;
            ansi = squote && out.ends_with('$');
        } else if ch == '"' && !squote {
            dquote = !dquote;
        }
        if ch != '!' || squote || posix && dquote {
            out.push(ch);
            i += 1;
            continue;
        }
        let next = c.get(i + 1).copied();
        // $!, ${!name}, [!a-z]
        let before = |s: &str| out.ends_with(s);
        let other = before("$") || before("${") || before("[") && c[i..].iter().take_while(|x| !x.is_whitespace()).any(|&x| x == ']');
        if other || next.is_none_or(|n| n.is_whitespace() || n == '=' || n == '(' && extglob || (dquote || subs > 0) && n == '"') {
            out.push('!');
            i += 1;
            continue;
        }
        // Event designator.
        let mut cur = Cursor { c: &c, i: i + 1 };
        let spec_start = i;
        let event: String = match cur.peek() {
            Some('!') => {
                cur.i += 1;
                hist.last().cloned().ok_or("!!: event not found")?
            }
            Some('#') => {
                cur.i += 1;
                out.clone()
            }
            Some(d) if d.is_ascii_digit() => {
                let n = cur.num().unwrap_or(0);
                if n == 0 || n > hist.len() {
                    return Err(format!("!{n}: event not found"));
                }
                hist[n - 1].clone()
            }
            Some('-') if c.get(cur.i + 1).is_some_and(|d| d.is_ascii_digit()) => {
                cur.i += 1;
                let n = cur.num().unwrap_or(0);
                if n == 0 || n > hist.len() {
                    return Err(format!("!-{n}: event not found"));
                }
                hist[hist.len() - n].clone()
            }
            Some('?') => {
                cur.i += 1;
                let s = cur.i;
                while cur.peek().is_some_and(|c| c != '?') {
                    cur.i += 1;
                }
                let pat: String = c[s..cur.i].iter().collect();
                if cur.peek() == Some('?') {
                    cur.i += 1;
                }
                let found = find_event(hist, &pat, true).ok_or(format!("!{}: event not found", c[spec_start + 1..cur.i].iter().collect::<String>()))?;
                // (The last of them, since it searches backwards.)
                searched = words(&found).into_iter().rfind(|w| w.contains(&pat));
                found
            }
            Some('$' | '^' | '*' | ':' | '%') => {
                // `!$` etc.: designators on the previous command.
                hist.last().cloned().ok_or("!!: event not found")?
            }
            _ => {
                let s = cur.i;
                // (A `-` ends it, too, as if a range of words followed.)
                while cur.peek().is_some_and(|c| !c.is_whitespace() && !":;&|<>()$^*%".contains(c) && !(dquote && c == '"')) && (cur.i == s || cur.peek() != Some('-')) {
                    cur.i += 1;
                }
                let pat: String = c[s..cur.i].iter().collect();
                find_event(hist, &pat, false).filter(|_| !pat.is_empty()).ok_or(format!("!{pat}: event not found"))?
            }
        };
        // Word designators. (`!x-1` is `!x:0-1`.)
        let designator = cur.i;
        let w = words(&event);
        let last = w.len().saturating_sub(1);
        let range = |a: usize, b: usize| -> Result<String, String> {
            if a > b || b > last {
                return Err(format!("{}: bad word specifier", c[designator..cur_end(&c, designator)].iter().collect::<String>()));
            }
            Ok(w[a..=b].join(" "))
        };
        let mut text = event.clone();
        let at = cur.i + (cur.peek() == Some(':')) as usize;
        let sel = match cur.peek() {
            _ if c.get(at) == Some(&'%') => {
                cur.i = at + 1;
                text = searched.clone().unwrap_or_default();
                None
            }
            Some('-') if c.get(cur.i + 1).is_some_and(|d| d.is_ascii_digit() || *d == '$') => {
                cur.i += 1;
                let b = if cur.peek() == Some('$') {
                    cur.i += 1;
                    last
                } else {
                    cur.num().unwrap_or(0)
                };
                Some((0, b))
            }
            Some('$') => {
                cur.i += 1;
                Some((last, last))
            }
            Some('^') => {
                cur.i += 1;
                Some((1, 1))
            }
            Some('*') => {
                cur.i += 1;
                if last == 0 {
                    text = String::new();
                    None
                } else {
                    Some((1, last))
                }
            }
            Some(':') if c.get(cur.i + 1).is_some_and(|d| d.is_ascii_digit() || "$^*-".contains(*d)) => {
                cur.i += 1;
                let a = match cur.peek() {
                    Some('$') => {
                        cur.i += 1;
                        last
                    }
                    Some('^') => {
                        cur.i += 1;
                        1
                    }
                    Some('*') => {
                        cur.i += 1;
                        usize::MAX
                    }
                    Some('-') => 0,
                    _ => cur.num().unwrap_or(0),
                };
                if a == usize::MAX {
                    if last == 0 {
                        text = String::new();
                        None
                    } else {
                        Some((1, last))
                    }
                } else if cur.peek() == Some('-') {
                    cur.i += 1;
                    let b = match cur.peek() {
                        Some('$') => {
                            cur.i += 1;
                            last
                        }
                        Some(d) if d.is_ascii_digit() => cur.num().unwrap_or(0),
                        _ => last.saturating_sub(1),
                    };
                    Some((a, b))
                } else if cur.peek() == Some('*') {
                    cur.i += 1;
                    Some((a, last))
                } else {
                    Some((a, a))
                }
            }
            _ => None,
        };
        if let Some((a, b)) = sel {
            text = range(a, b)?;
        }
        // Modifiers.
        while cur.peek() == Some(':') {
            let m = c.get(cur.i + 1).copied();
            match m {
                Some('h') => {
                    cur.i += 2;
                    if let Some(p) = text.rfind('/') {
                        text.truncate(p);
                    }
                }
                Some('t') => {
                    cur.i += 2;
                    if let Some(p) = text.rfind('/') {
                        text = text[p + 1..].to_string();
                    }
                }
                Some('r') => {
                    cur.i += 2;
                    if let Some(p) = text.rfind('.') {
                        if !text[p..].contains('/') {
                            text.truncate(p);
                        }
                    }
                }
                Some('e') => {
                    cur.i += 2;
                    text = match text.rfind('.') {
                        Some(p) if !text[p..].contains('/') => text[p..].to_string(),
                        _ => String::new(),
                    };
                }
                Some('p') => {
                    cur.i += 2;
                    print_only = true;
                }
                // Each word in quotes.
                Some('x') => {
                    cur.i += 2;
                    text = text.split_whitespace().map(|w| format!("'{}'", w.replace('\'', "'\\''"))).collect::<Vec<_>>().join(" ");
                }
                Some('q') => {
                    cur.i += 2;
                    text = format!("'{}'", text.replace('\'', "'\\''"));
                }
                Some('s') | Some('g') | Some('&') => {
                    let global = m == Some('g');
                    cur.i += if global { 3 } else { 2 };
                    let op = if global { c.get(cur.i - 1).copied() } else { m };
                    if op == Some('&') {
                        let (o, n) = last_subst.clone().ok_or(":&: no previous substitution")?;
                        text = substitute(&text, &o, &n, global).ok_or(format!(":{}s/{o}/{n}/: substitution failed", if global { "g" } else { "" }))?;
                    } else if op == Some('s') {
                        let d = cur.peek().unwrap_or('/');
                        cur.i += 1;
                        let (mut o, n) = parse_subst(&mut cur, d);
                        if o.is_empty() {
                            o = last_subst.as_ref().map(|x| x.0.clone()).unwrap_or_default();
                        }
                        text = substitute(&text, &o, &n, global).ok_or(format!(":{}s{d}{o}{d}{n}{d}: substitution failed", if global { "g" } else { "" }))?;
                        *last_subst = Some((o, n));
                    } else {
                        return Err(format!("{}: unrecognized history modifier", c[spec_start..cur.i].iter().collect::<String>()));
                    }
                }
                Some(m) if m.is_alphabetic() => return Err(format!("{m}: unrecognized history modifier")),
                _ => break,
            }
        }
        out.push_str(&text);
        changed = true;
        i = cur.i;
    }
    if !changed {
        return Ok(Expanded::Unchanged);
    }
    Ok(Expanded::Line { text: out, print_only })
}

fn cur_end(c: &[char], start: usize) -> usize {
    let mut e = start + 1;
    while e < c.len() && !c[e].is_whitespace() {
        e += 1;
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    fn x(line: &str, h: &[&str]) -> Result<String, String> {
        let h: Vec<String> = h.iter().map(|s| s.to_string()).collect();
        let mut ls = None;
        match expand(line, (false, false), &[], &h, &mut ls)? {
            Expanded::Unchanged => Ok(format!("={line}")),
            Expanded::Line { text, .. } => Ok(text),
        }
    }

    #[test]
    fn events_and_words() {
        let h = ["make -j8 all", "gcc -O2 -o foo foo.c", "ls /usr/local/lib/libz.a"];
        assert_eq!(x("!!", &h).unwrap(), "ls /usr/local/lib/libz.a");
        assert_eq!(x("sudo !!", &h).unwrap(), "sudo ls /usr/local/lib/libz.a");
        assert_eq!(x("!1", &h).unwrap(), "make -j8 all");
        assert_eq!(x("!-2", &h).unwrap(), "gcc -O2 -o foo foo.c");
        assert_eq!(x("!gcc", &h).unwrap(), "gcc -O2 -o foo foo.c");
        assert_eq!(x("!?j8?", &h).unwrap(), "make -j8 all");
        assert_eq!(x("vi !$", &h).unwrap(), "vi /usr/local/lib/libz.a");
        assert_eq!(x("echo !^", &h).unwrap(), "echo /usr/local/lib/libz.a");
        assert_eq!(x("echo !gcc:2-3", &h).unwrap(), "echo -o foo");
        assert_eq!(x("echo !gcc:*", &h).unwrap(), "echo -O2 -o foo foo.c");
        assert_eq!(x("cd !$:h", &h).unwrap(), "cd /usr/local/lib");
        assert_eq!(x("echo !$:t:r", &h).unwrap(), "echo libz");
        assert_eq!(x("!gcc:s/foo/bar/", &h).unwrap(), "gcc -O2 -o bar foo.c");
        assert_eq!(x("!gcc:gs/foo/bar/", &h).unwrap(), "gcc -O2 -o bar bar.c");
        assert_eq!(x("^local^share^", &h).unwrap(), "ls /usr/share/lib/libz.a");
        assert!(x("!nope", &h).unwrap_err().contains("event not found"));
    }

    /// As bash has it: nothing in a heredoc, all around it.
    #[test]
    fn not_in_heredocs() {
        let src = "cat <<'PY' > !$; echo !!\nif !GetFileSizeEx(x): print('it''s', \"!!\")\nPY\ncat <<E; echo !!\n!a 'b\nE\necho !$";
        let mut p = super::super::parser::Parser::new(src, 1);
        p.parse_program().unwrap();
        let hist = ["echo hi".to_string()];
        let Expanded::Line { text, .. } = expand(src, (false, false), &p.heredocs, &hist, &mut None).unwrap() else { panic!() };
        assert_eq!(text, "cat <<'PY' > hi; echo echo hi\nif !GetFileSizeEx(x): print('it''s', \"!!\")\nPY\ncat <<E; echo echo hi\n!a 'b\nE\necho hi");
    }

    #[test]
    fn quoting_and_literals() {
        let h = ["echo hi"];
        assert_eq!(x("echo 'a!!b'", &h).unwrap(), "=echo 'a!!b'");
        assert_eq!(x("echo \"!!\"", &h).unwrap(), "echo \"echo hi\"");
        assert_eq!(x("echo \\!!", &h).unwrap(), "=echo \\!!");
        assert_eq!(x("echo \\! !!", &h).unwrap(), "echo \\! echo hi");
        assert_eq!(x("[ ! -f x ]", &h).unwrap(), "=[ ! -f x ]");
        assert_eq!(x("a!= b; x=!", &h).unwrap(), "=a!= b; x=!");
        for l in ["echo ${!v} $!x a[!b]", "foo # !nothere", "awk '!x[$0]++' f"] {
            assert_eq!(x(l, &h).unwrap(), format!("={l}"));
        }
        assert!(x("ls !(a|b)", &h).is_err() && x("echo !; echo", &h).is_err());
        let all = |l: &str, extglob, posix| matches!(expand(l, (extglob, posix), &[], &[String::from("echo hi")], &mut None), Ok(Expanded::Unchanged));
        assert!(all("ls !(a|b)", true, false) && all("echo \"!!\"", false, true) && !all("echo !!", true, true));
        assert_eq!(x("echo !!:x !echo-1 !?hi?:%", &h).unwrap(), "echo 'echo' 'hi' echo hi hi");
        assert_eq!(words("a 2> b $(c d)/e +(f|g) <(h i) 2>&1 >>j"), ["a", "2>", "b", "$(c d)/e", "+(f|g)", "<(h i)", "2>&1", ">>", "j"]);
        assert_eq!(x("echo a#!!", &h).unwrap(), "echo a#echo hi");
        assert_eq!(words("a|b && c 'd e'"), ["a", "|", "b", "&&", "c", "'d e'"]);
    }
}
