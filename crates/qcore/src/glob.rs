//! Shell-style pattern matching (`fnmatch`) and pathname expansion (`glob`).

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, Default)]
pub struct FnmatchFlags {
    /// `*`, `?` and brackets never match `/`.
    pub pathname: bool,
    /// A leading `.` must be matched explicitly.
    pub period: bool,
    /// Case-insensitive matching.
    pub casefold: bool,
    /// Backslash is an ordinary character (not an escape).
    pub noescape: bool,
}

/// True if `s` contains an unescaped glob metacharacter.
pub fn has_glob_meta(s: &str) -> bool {
    let mut esc = false;
    for c in s.chars() {
        if esc {
            esc = false;
            continue;
        }
        match c {
            '\\' => esc = true,
            '*' | '?' | '[' => return true,
            _ => {}
        }
    }
    false
}

fn fold(c: char, casefold: bool) -> char {
    if casefold {
        // Simple one-to-one lowercase mapping.
        let mut l = c.to_lowercase();
        let f = l.next().unwrap_or(c);
        if l.next().is_none() { f } else { c }
    } else {
        c
    }
}

/// Parse a bracket expression starting at `p[i] == '['`. Returns
/// (matches, index after `]`) or None if the bracket is unterminated.
fn match_bracket(p: &[char], i: usize, c: char, flags: FnmatchFlags) -> Option<(bool, usize)> {
    let mut j = i + 1;
    let mut negate = false;
    if j < p.len() && (p[j] == '!' || p[j] == '^') {
        negate = true;
        j += 1;
    }
    let cf = fold(c, flags.casefold);
    let mut matched = false;
    let mut first = true;
    while j < p.len() {
        let mut ch = p[j];
        if ch == ']' && !first {
            return Some((matched != negate, j + 1));
        }
        first = false;
        if ch == '[' && j + 1 < p.len() && p[j + 1] == ':' {
            // character class [:name:]
            if let Some(end) = (j + 2..p.len().saturating_sub(1)).find(|&k| p[k] == ':' && p[k + 1] == ']') {
                let name: String = p[j + 2..end].iter().collect();
                if class_match(&name, c) {
                    matched = true;
                }
                j = end + 2;
                continue;
            }
        }
        if ch == '\\' && !flags.noescape && j + 1 < p.len() {
            j += 1;
            ch = p[j];
        }
        // range?
        if j + 2 < p.len() && p[j + 1] == '-' && p[j + 2] != ']' {
            let mut hi = p[j + 2];
            let mut adv = 3;
            if hi == '\\' && !flags.noescape && j + 3 < p.len() {
                hi = p[j + 3];
                adv = 4;
            }
            let lo = ch;
            if (lo <= c && c <= hi)
                || (flags.casefold && fold(lo, true) <= cf && cf <= fold(hi, true))
            {
                matched = true;
            }
            j += adv;
            continue;
        }
        if fold(ch, flags.casefold) == cf {
            matched = true;
        }
        j += 1;
    }
    None
}

fn class_match(name: &str, c: char) -> bool {
    match name {
        "alpha" => c.is_alphabetic(),
        "digit" => c.is_ascii_digit(),
        "alnum" => c.is_alphanumeric(),
        "upper" => c.is_uppercase(),
        "lower" => c.is_lowercase(),
        "space" => c.is_whitespace(),
        "blank" => c == ' ' || c == '\t',
        "punct" => c.is_ascii_punctuation(),
        "print" => !c.is_control(),
        "graph" => !c.is_control() && !c.is_whitespace(),
        "cntrl" => c.is_control(),
        "xdigit" => c.is_ascii_hexdigit(),
        "word" => c.is_alphanumeric() || c == '_',
        _ => false,
    }
}

/// Match `text` against shell pattern `pat`.
pub fn fnmatch(pat: &str, text: &str, flags: FnmatchFlags) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    fnmatch_chars(&p, &t, flags)
}

fn fnmatch_chars(p: &[char], t: &[char], flags: FnmatchFlags) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    // Backtrack point for the most recent '*': (pattern idx after *, text idx).
    let mut star: Option<(usize, usize)> = None;
    let leading_ok = |ti: usize| -> bool {
        // Leading-period rule: at text start (or after '/' with pathname).
        !(flags.period && t.get(ti) == Some(&'.') && (ti == 0 || (flags.pathname && t[ti - 1] == '/')))
    };
    while ti < t.len() {
        let mut advanced = false;
        if pi < p.len() {
            match p[pi] {
                '*' => {
                    if !leading_ok(ti) {
                        // fall through to backtrack
                    } else {
                        // collapse consecutive stars
                        let mut q = pi;
                        while q < p.len() && p[q] == '*' {
                            q += 1;
                        }
                        star = Some((q, ti));
                        pi = q;
                        continue;
                    }
                }
                '?' => {
                    if !(flags.pathname && t[ti] == '/') && leading_ok(ti) {
                        pi += 1;
                        ti += 1;
                        advanced = true;
                    }
                }
                '[' => {
                    if flags.pathname && t[ti] == '/' {
                        // never matches
                    } else if !leading_ok(ti) {
                    } else if let Some((m, next)) = match_bracket(p, pi, t[ti], flags) {
                        if m {
                            pi = next;
                            ti += 1;
                            advanced = true;
                        }
                    } else if t[ti] == '[' {
                        pi += 1;
                        ti += 1;
                        advanced = true;
                    }
                }
                '\\' if !flags.noescape && pi + 1 < p.len() => {
                    if fold(p[pi + 1], flags.casefold) == fold(t[ti], flags.casefold) {
                        pi += 2;
                        ti += 1;
                        advanced = true;
                    }
                }
                c => {
                    if fold(c, flags.casefold) == fold(t[ti], flags.casefold) {
                        pi += 1;
                        ti += 1;
                        advanced = true;
                    }
                }
            }
        }
        if advanced {
            continue;
        }
        // Mismatch: extend the last star by one char, if allowed.
        match star {
            Some((sp, st)) if !(flags.pathname && t[st] == '/') => {
                star = Some((sp, st + 1));
                pi = sp;
                ti = st + 1;
            }
            _ => return false,
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Options for [`glob`].
#[derive(Debug, Clone, Copy, Default)]
pub struct GlobOpts {
    /// Match names starting with `.` (bash `dotglob`).
    pub dotglob: bool,
    /// Case-insensitive (bash `nocaseglob`).
    pub nocase: bool,
    /// `**` matches any number of directories (bash `globstar`).
    pub globstar: bool,
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            if let Some(n) = it.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Expand `pattern` relative to `cwd`. Returns matches sorted in byte order,
/// spelled like the pattern (relative stays relative; `/c/x` stays `/c/x`).
/// Empty result means "no match" (the shell then keeps the word literally).
pub fn glob(cwd: &Path, pattern: &str) -> Vec<String> {
    glob_with(cwd, pattern, GlobOpts::default())
}

pub fn glob_with(cwd: &Path, pattern: &str, opts: GlobOpts) -> Vec<String> {
    if !has_glob_meta(pattern) {
        return Vec::new();
    }
    let pat = pattern;
    // Separate root prefix.
    let (root, rest) = {
        let b = pat.as_bytes();
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/' {
            (&pat[..3], &pat[3..])
        } else if pat.starts_with('/') {
            let n = pat.len() - pat.trim_start_matches('/').len();
            (&pat[..n], &pat[n..])
        } else {
            ("", pat)
        }
    };
    let trailing_slash = rest.ends_with('/');
    let comps: Vec<&str> = rest.split('/').filter(|c| !c.is_empty()).collect();
    let base_fs = if root.is_empty() { cwd.to_path_buf() } else { crate::resolve(cwd, root) };
    let mut cur: Vec<(String, PathBuf)> = vec![(root.to_string(), base_fs)];
    for (idx, comp) in comps.iter().enumerate() {
        let last = idx + 1 == comps.len();
        let mut next: Vec<(String, PathBuf)> = Vec::new();
        if opts.globstar && *comp == "**" {
            for (disp, fs) in &cur {
                // zero dirs
                next.push((disp.clone(), fs.clone()));
                walk_dirs(disp, fs, opts.dotglob, &mut next);
            }
            if last {
                // `**` alone at the end: list everything below
                let mut all = Vec::new();
                for (disp, fs) in &next {
                    all.push((disp.clone(), fs.clone()));
                }
                next = all;
            }
            cur = next;
            continue;
        }
        if !has_glob_meta(comp) {
            let lit = unescape(comp);
            for (disp, fs) in &cur {
                let p = fs.join(&lit);
                let d = join_disp(disp, &lit);
                if last {
                    if std::fs::symlink_metadata(&p).is_ok() {
                        next.push((d, p));
                    }
                } else {
                    next.push((d, p));
                }
            }
            cur = next;
            continue;
        }
        let flags = FnmatchFlags { pathname: true, period: !opts.dotglob, casefold: opts.nocase, noescape: false };
        for (disp, fs) in &cur {
            let rd = match std::fs::read_dir(fs) {
                Ok(r) => r,
                Err(_) => continue,
            };
            let mut names: Vec<(String, bool)> = Vec::new();
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if fnmatch(comp, &name, flags) {
                    let is_dir = e.file_type().map(|t| t.is_dir() || (t.is_symlink() && e.path().is_dir())).unwrap_or(false);
                    names.push((name, is_dir));
                }
            }
            for (name, is_dir) in names {
                if (!last || trailing_slash) && !is_dir {
                    continue;
                }
                next.push((join_disp(disp, &name), fs.join(&name)));
            }
        }
        cur = next;
        if cur.is_empty() {
            break;
        }
    }
    let mut out: Vec<String> = cur
        .into_iter()
        .map(|(d, _)| if trailing_slash && !d.ends_with('/') { format!("{d}/") } else { d })
        .filter(|d| !d.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

fn join_disp(disp: &str, name: &str) -> String {
    if disp.is_empty() {
        name.to_string()
    } else if disp.ends_with('/') {
        format!("{disp}{name}")
    } else {
        format!("{disp}/{name}")
    }
}

fn walk_dirs(disp: &str, fs: &Path, dotglob: bool, out: &mut Vec<(String, PathBuf)>) {
    let rd = match std::fs::read_dir(fs) {
        Ok(r) => r,
        Err(_) => return,
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !dotglob && name.starts_with('.') {
            continue;
        }
        if let Ok(t) = e.file_type() {
            if t.is_dir() {
                let d = join_disp(disp, &name);
                let p = fs.join(&name);
                out.push((d.clone(), p.clone()));
                walk_dirs(&d, &p, dotglob, out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(p: &str, t: &str) -> bool {
        fnmatch(p, t, FnmatchFlags::default())
    }

    #[test]
    fn basics() {
        assert!(m("*.c", "foo.c"));
        assert!(!m("*.c", "foo.h"));
        assert!(m("f?o", "foo"));
        assert!(m("[a-c]x", "bx"));
        assert!(!m("[!a-c]x", "bx"));
        assert!(m("[]]", "]"));
        assert!(m("[[:digit:]]*", "9lives"));
        assert!(m("\\*", "*"));
        assert!(!m("\\*", "a"));
        assert!(m("*", ""));
        assert!(m("a*b*c", "aXXbYYc"));
        assert!(!m("a*b*c", "aXXbYY"));
        assert!(m("[", "["));
        let pf = FnmatchFlags { pathname: true, period: true, ..Default::default() };
        assert!(!fnmatch("*", ".hidden", pf));
        assert!(!fnmatch("a*", "a/b", pf));
        assert!(fnmatch("a/*", "a/b", pf));
    }
}
