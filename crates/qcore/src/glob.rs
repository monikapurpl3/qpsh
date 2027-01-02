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
    /// bash's extended patterns: `@(a|b)`, `?(..)`, `*(..)`, `+(..)`, `!(..)`.
    pub extglob: bool,
}

/// Does the pattern use an extended group (`@(`, `?(`, `*(`, `+(`, `!(`)?
pub fn has_extglob(s: &str) -> bool {
    let c: Vec<char> = s.chars().collect();
    has_extglob_chars(&c)
}

fn has_extglob_chars(c: &[char]) -> bool {
    let mut i = 0;
    while i + 1 < c.len() {
        if c[i] == '\\' {
            i += 2;
            continue;
        }
        if matches!(c[i], '@' | '?' | '*' | '+' | '!') && c[i + 1] == '(' {
            return true;
        }
        i += 1;
    }
    false
}

/// Whether any of the ASCII characters `set` is in `s`. Looks at a block
/// at a time, which the compiler turns into vector instructions: most
/// strings have none, and are read to the end.
pub fn has_any<const N: usize>(s: &str, set: &[u8; N]) -> bool {
    s.as_bytes().chunks(64).any(|b| b.iter().fold(false, |found, c| found | set.iter().fold(false, |f, x| f | (c == x))))
}

/// Glob characters, and with `extglob` extended groups.
pub fn has_glob_meta_ext(s: &str, extglob: bool) -> bool {
    has_glob_meta(s) || (extglob && has_extglob(s))
}

/// `*`, `?`, or a `[` with a `]` after it: as in bash, a lone `[` (the
/// test command) is no pattern, and isn't looked up in the directory.
pub fn has_glob_meta(s: &str) -> bool {
    if !has_any(s, b"*?[") {
        return false;
    }
    let mut esc = false;
    let mut open = false;
    for c in s.chars() {
        if esc {
            esc = false;
            continue;
        }
        match c {
            '\\' => esc = true,
            '*' | '?' => return true,
            '[' => open = true,
            ']' if open => return true,
            // Each name of a path is a pattern of its own: `[a/b]` is none.
            '/' => open = false,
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
        // [=a=] (as a) and [.a.], [.hyphen.]
        let mut named = false;
        if ch == '[' && matches!(p.get(j + 1), Some('=' | '.')) {
            let sign = p[j + 1];
            if let Some((name, end)) = symbol(p, j) {
                j = end;
                match (named_char(&name), sign) {
                    (Some(x), '.') => (ch, named) = (x, true),
                    // (Nothing of that name begins no range either.)
                    (None, '.') if p.get(j + 1) == Some(&'-') && p.get(j + 2).is_some_and(|c| *c != ']') => {
                        j = symbol(p, j + 2).map_or(j + 2, |(_, e)| e) + 1;
                        continue;
                    }
                    (x, _) => {
                        matched |= x.is_some_and(|x| fold(x, flags.casefold) == cf);
                        j += 1;
                        continue;
                    }
                }
            }
        }
        if ch == '\\' && !named && !flags.noescape && j + 1 < p.len() {
            j += 1;
            ch = p[j];
        }
        // range?
        if j + 2 < p.len() && p[j + 1] == '-' && p[j + 2] != ']' {
            let mut hi = p[j + 2];
            let mut adv = 3;
            if let Some((name, end)) = (hi == '[').then(|| symbol(p, j + 2)).flatten().filter(|_| p.get(j + 3) == Some(&'.')) {
                adv = end + 1 - j;
                let Some(x) = named_char(&name) else {
                    j += adv;
                    continue;
                };
                hi = x;
            } else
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

/// The name in the `[.NAME.]` or `[=NAME=]` that begins at `j`, and where its last `]` is.
fn symbol(p: &[char], j: usize) -> Option<(String, usize)> {
    let sign = *p.get(j + 1).filter(|c| matches!(c, '.' | '='))?;
    let end = (j + 2..p.len().saturating_sub(1)).find(|&k| p[k] == sign && p[k + 1] == ']')?;
    Some((p[j + 2..end].iter().collect(), end + 1))
}

/// The character of `[.NAME.]`: itself, or its POSIX name.
fn named_char(name: &str) -> Option<char> {
    let mut c = name.chars();
    if let (Some(x), None) = (c.next(), c.next()) {
        return Some(x);
    }
    const NAMES: &[(&str, char)] = &[
        ("NUL", '\0'), ("alert", '\x07'), ("backspace", '\x08'), ("tab", '\t'), ("newline", '\n'), ("vertical-tab", '\x0b'), ("form-feed", '\x0c'), ("carriage-return", '\r'),
        ("ESC", '\x1b'), ("DEL", '\x7f'), ("space", ' '), ("exclamation-mark", '!'), ("quotation-mark", '"'), ("number-sign", '#'), ("dollar-sign", '$'), ("percent-sign", '%'),
        ("ampersand", '&'), ("apostrophe", '\''), ("left-parenthesis", '('), ("right-parenthesis", ')'), ("asterisk", '*'), ("plus-sign", '+'), ("comma", ','), ("hyphen", '-'),
        ("hyphen-minus", '-'), ("minus", '-'), ("dash", '-'), ("period", '.'), ("dot", '.'), ("full-stop", '.'), ("slash", '/'), ("solidus", '/'), ("zero", '0'), ("one", '1'), ("two", '2'), ("three", '3'), ("four", '4'),
        ("five", '5'), ("six", '6'), ("seven", '7'), ("eight", '8'), ("nine", '9'), ("colon", ':'), ("semicolon", ';'), ("less-than-sign", '<'), ("equals-sign", '='), ("greater-than-sign", '>'),
        ("question-mark", '?'), ("commercial-at", '@'), ("left-square-bracket", '['), ("backslash", '\\'), ("reverse-solidus", '\\'), ("right-square-bracket", ']'), ("circumflex", '^'),
        ("circumflex-accent", '^'), ("underscore", '_'), ("grave-accent", '`'), ("left-brace", '{'), ("left-curly-bracket", '{'), ("vertical-line", '|'), ("right-brace", '}'),
        ("right-curly-bracket", '}'), ("tilde", '~'),
    ];
    NAMES.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
}

fn class_match(name: &str, c: char) -> bool {
    match name {
        _ if crate::bytes::byte_of(c).is_some() => false,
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
        "ascii" => c.is_ascii(),
        _ => false,
    }
}

/// Is a `*` the only special thing in `pat`? The rest is compared byte by
/// byte then: UTF-8 text is found in other UTF-8 text at whole characters
/// only.
fn only_stars(pat: &str, flags: FnmatchFlags) -> bool {
    !flags.casefold && !flags.pathname && !flags.period && !pat.bytes().any(|c| matches!(c, b'?' | b'[' | b'\\' | b'('))
}

/// [`fnmatch`] for such a pattern.
fn stars_match(pat: &str, text: &str) -> bool {
    let Some((first, rest)) = pat.split_once('*') else { return pat == text };
    let Some(mut t) = text.strip_prefix(first) else { return false };
    let (middle, last) = rest.rsplit_once('*').unwrap_or(("", rest));
    match t.strip_suffix(last) {
        Some(r) => t = r,
        None => return false,
    }
    middle.split('*').filter(|p| !p.is_empty()).all(|p| match t.find(p) {
        Some(i) => {
            t = &t[i + p.len()..];
            true
        }
        None => false,
    })
}

/// `pat` when it is only text, for `flags`.
pub fn plain_text(pat: &str, flags: FnmatchFlags) -> Option<&str> {
    (only_stars(pat, flags) && !pat.contains('*')).then_some(pat)
}

/// What is left of `v` without the shortest or longest prefix or suffix that
/// matches, for `text`, `*text` and `text*`; None for other patterns.
pub fn quick_trim<'a>(v: &'a str, pat: &str, prefix: bool, long: bool, flags: FnmatchFlags) -> Option<&'a str> {
    if !only_stars(pat, flags) {
        return None;
    }
    let find = |t: &str, last: bool| if last { v.rfind(t) } else { v.find(t) };
    let (star, text) = match pat.as_bytes() {
        [b'*', ..] => (b'<', &pat[1..]),
        [.., b'*'] => (b'>', &pat[..pat.len() - 1]),
        _ => (b' ', pat),
    };
    if text.contains('*') {
        return None;
    }
    Some(match (star, prefix) {
        (b' ', true) => v.strip_prefix(text).unwrap_or(v),
        (b' ', _) => v.strip_suffix(text).unwrap_or(v),
        // The end of the first or last `text`.
        (b'<', true) => find(text, long).map_or(v, |i| &v[i + text.len()..]),
        (b'>', false) => find(text, !long).map_or(v, |i| &v[..i]),
        // `text*` at the start and `*text` at the end: just the text, or all.
        (_, true) => v.strip_prefix(text).map_or(v, |r| if long { "" } else { r }),
        _ => v.strip_suffix(text).map_or(v, |r| if long { "" } else { r }),
    })
}

/// Match `text` against shell pattern `pat`.
pub fn fnmatch(pat: &str, text: &str, flags: FnmatchFlags) -> bool {
    if only_stars(pat, flags) {
        return stars_match(pat, text);
    }
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    if flags.extglob && has_extglob_chars(&p) {
        return ext::matches(&p, &t, flags);
    }
    fnmatch_chars(&p, &t, flags)
}

/// Extended patterns. The pattern becomes a tree of nodes; matching works
/// on the set of text positions each node can end at, which handles
/// alternation, repetition and negation without exponential backtracking.
mod ext {
    use super::{fold, match_bracket, FnmatchFlags};

    enum Node {
        Lit(char),
        Any,
        Star,
        Class(usize),
        Group(char, Vec<Vec<Node>>),
    }

    /// Nodes up to `|` or `)` (in a group) or the end.
    fn parse_seq(p: &[char], i: &mut usize, in_group: bool, flags: FnmatchFlags) -> Vec<Node> {
        let mut v = Vec::new();
        while *i < p.len() {
            let c = p[*i];
            if in_group && (c == '|' || c == ')') {
                break;
            }
            if c == '\\' && !flags.noescape && *i + 1 < p.len() {
                v.push(Node::Lit(p[*i + 1]));
                *i += 2;
                continue;
            }
            if flags.extglob && matches!(c, '@' | '?' | '*' | '+' | '!') && p.get(*i + 1) == Some(&'(') {
                let save = *i;
                *i += 2;
                let mut alts = Vec::new();
                loop {
                    alts.push(parse_seq(p, i, true, flags));
                    match p.get(*i) {
                        Some('|') => *i += 1,
                        Some(')') => {
                            *i += 1;
                            break;
                        }
                        _ => {
                            // Unclosed: the characters are literal.
                            *i = save;
                            alts.clear();
                            break;
                        }
                    }
                }
                if !alts.is_empty() {
                    v.push(Node::Group(c, alts));
                    continue;
                }
                v.push(Node::Lit(c));
                *i += 1;
                continue;
            }
            match c {
                '*' => v.push(Node::Star),
                '?' => v.push(Node::Any),
                '[' => {
                    if let Some((_, next)) = match_bracket(p, *i, 'a', flags) {
                        v.push(Node::Class(*i));
                        *i = next;
                        continue;
                    }
                    if in_group {
                        // It takes the `)` too: no group.
                        *i = p.len();
                        break;
                    }
                    v.push(Node::Lit('['));
                }
                _ => v.push(Node::Lit(c)),
            }
            *i += 1;
        }
        v
    }

    struct M<'a> {
        p: &'a [char],
        t: &'a [char],
        flags: FnmatchFlags,
    }

    impl M<'_> {
        fn leading(&self, j: usize) -> bool {
            self.flags.period && self.t.get(j) == Some(&'.') && (j == 0 || (self.flags.pathname && self.t[j - 1] == '/'))
        }
        fn slash(&self, j: usize) -> bool {
            self.flags.pathname && self.t[j] == '/'
        }

        /// Positions where `nodes` can end, starting from any position set
        /// in `from`.
        fn seq(&self, nodes: &[Node], from: Vec<bool>) -> Vec<bool> {
            let mut cur = from;
            for n in nodes {
                if !cur.iter().any(|&b| b) {
                    break;
                }
                cur = self.node(n, &cur);
            }
            cur
        }

        fn node(&self, n: &Node, s: &[bool]) -> Vec<bool> {
            let len = self.t.len();
            let mut out = vec![false; len + 1];
            match n {
                Node::Lit(c) => {
                    for j in 0..len {
                        if s[j] && fold(*c, self.flags.casefold) == fold(self.t[j], self.flags.casefold) {
                            out[j + 1] = true;
                        }
                    }
                }
                Node::Any => {
                    for j in 0..len {
                        if s[j] && !self.slash(j) && !self.leading(j) {
                            out[j + 1] = true;
                        }
                    }
                }
                Node::Class(at) => {
                    for j in 0..len {
                        if s[j] && !self.slash(j) && !self.leading(j) && match_bracket(self.p, *at, self.t[j], self.flags).is_some_and(|(m, _)| m) {
                            out[j + 1] = true;
                        }
                    }
                }
                Node::Star => {
                    for j in 0..=len {
                        // (A leading dot needs a dot in the pattern.)
                        if !s[j] || self.leading(j) {
                            continue;
                        }
                        out[j] = true;
                        let mut k = j;
                        while k < len && !self.slash(k) {
                            k += 1;
                            out[k] = true;
                        }
                    }
                }
                Node::Group(kind, alts) => {
                    let one = |from: &[bool]| -> Vec<bool> {
                        let mut r = vec![false; len + 1];
                        for a in alts {
                            for (k, b) in self.seq(a, from.to_vec()).into_iter().enumerate() {
                                r[k] |= b;
                            }
                        }
                        r
                    };
                    let plus = |from: &[bool]| -> Vec<bool> {
                        let mut acc = one(from);
                        loop {
                            let next = one(&acc);
                            let mut grew = false;
                            for k in 0..=len {
                                if next[k] && !acc[k] {
                                    acc[k] = true;
                                    grew = true;
                                }
                            }
                            if !grew {
                                return acc;
                            }
                        }
                    };
                    match kind {
                        '@' => out = one(s),
                        '?' => {
                            out = one(s);
                            for k in 0..=len {
                                out[k] |= s[k];
                            }
                        }
                        '+' => out = plus(s),
                        '*' => {
                            out = plus(s);
                            for k in 0..=len {
                                out[k] |= s[k];
                            }
                        }
                        _ => {
                            // !(..): any span the alternatives don't match.
                            for j in 0..=len {
                                if !s[j] || self.leading(j) {
                                    continue;
                                }
                                let mut start = vec![false; len + 1];
                                start[j] = true;
                                let hit = one(&start);
                                let mut end = j;
                                while end < len && !self.slash(end) {
                                    end += 1;
                                }
                                for k in j..=end {
                                    if !hit[k] && !(k > j && self.leading(j)) {
                                        out[k] = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            out
        }
    }

    pub fn matches(p: &[char], t: &[char], flags: FnmatchFlags) -> bool {
        let mut i = 0;
        let nodes = parse_seq(p, &mut i, false, flags);
        let m = M { p, t, flags };
        let mut from = vec![false; t.len() + 1];
        from[0] = true;
        m.seq(&nodes, from)[t.len()]
    }

    /// A pattern compiled once, for matching at many positions.
    pub struct Compiled {
        p: Vec<char>,
        nodes: Vec<Node>,
        flags: FnmatchFlags,
    }

    impl Compiled {
        pub fn new(pat: &str, flags: FnmatchFlags) -> Compiled {
            let p: Vec<char> = pat.chars().collect();
            let mut i = 0;
            let nodes = parse_seq(&p, &mut i, false, flags);
            Compiled { p, nodes, flags }
        }

        /// The length every match has, when the pattern has no `*` or group.
        pub fn fixed_len(&self) -> Option<usize> {
            self.nodes.iter().all(|n| matches!(n, Node::Lit(_) | Node::Any | Node::Class(_))).then_some(self.nodes.len())
        }

        /// The literal character every match starts with, if any.
        pub fn first_lit(&self) -> Option<char> {
            match self.nodes.first() {
                Some(Node::Lit(c)) if !self.flags.casefold => Some(*c),
                _ => None,
            }
        }

        /// For each n in 0..=t.len(): does the pattern match t[..n]?
        pub fn prefix_ends(&self, t: &[char]) -> Vec<bool> {
            let m = M { p: &self.p, t, flags: self.flags };
            let mut from = vec![false; t.len() + 1];
            from[0] = true;
            m.seq(&self.nodes, from)
        }

        /// Does the pattern match all of t?
        pub fn whole(&self, t: &[char]) -> bool {
            if let Some(n) = self.fixed_len() {
                if n != t.len() {
                    return false;
                }
            }
            self.prefix_ends(t)[t.len()]
        }
    }
}

pub use ext::Compiled;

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
    /// Extended groups (bash `extglob`).
    pub extglob: bool,
    /// `.*` finds `.` and `..` too (bash without `globskipdots`).
    pub dots: bool,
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

/// The end of the leading folders written as a Windows path
/// (`"$LOCALAPPDATA"/*`), where a backslash is a separator: no file name on
/// Windows has one. Quoted text comes with its backslashes doubled; after a
/// drive, a single one from an unquoted variable is a separator as well.
fn windows_root(pat: &str, extglob: bool) -> Option<usize> {
    if !pat.contains('\\') {
        return None;
    }
    let b = pat.as_bytes();
    let drive = b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
    let (mut start, mut end, mut i, mut backslash) = (0, 0, 0, false);
    while i < b.len() {
        let sep = match (b[i], b.get(i + 1)) {
            (b'/', _) => 1,
            (b'\\', Some(b'\\')) => 2,
            (b'\\', Some(c)) if drive && (c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'$' | b'~' | b'{')) => 1,
            (b'\\', _) => {
                i += 2;
                continue;
            }
            _ => {
                i += 1;
                continue;
            }
        };
        if has_glob_meta_ext(&pat[start..i], extglob) {
            break;
        }
        backslash |= b[i] == b'\\';
        i += sep;
        (start, end) = (i, i);
    }
    (backslash && end > 0).then_some(end)
}

/// [`windows_root`] as the path it stands for.
fn windows_path(root: &str) -> String {
    let mut out = String::with_capacity(root.len());
    let mut it = root.chars().peekable();
    while let Some(c) = it.next() {
        match it.peek() {
            Some(n) if c == '\\' && !n.is_ascii_alphanumeric() && !matches!(n, '.' | '_' | '$' | '~' | '{') => out.extend(it.next()),
            _ => out.push(c),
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
    if !has_glob_meta_ext(pattern, opts.extglob) {
        return Vec::new();
    }
    let pat = pattern;
    // Separate root prefix.
    let windows = windows_root(pat, opts.extglob).map(|end| (windows_path(&pat[..end]), end));
    let (root, rest) = {
        let b = pat.as_bytes();
        if let Some((root, end)) = &windows {
            (root.as_str(), &pat[*end..])
        } else if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/' {
            (&pat[..3], &pat[3..])
        } else if pat.starts_with('/') {
            // The leading literal components are the root, resolved as a
            // path: /c/x/*.h is C:/x/*.h, /tmp/* the temp directory.
            let mut end = pat.len() - pat.trim_start_matches('/').len();
            while let Some(k) = pat[end..].find('/') {
                let comp = &pat[end..end + k];
                if comp.contains('\\') || has_glob_meta_ext(comp, opts.extglob) {
                    break;
                }
                end += k;
                end += pat[end..].len() - pat[end..].trim_start_matches('/').len();
            }
            (&pat[..end], &pat[end..])
        } else {
            ("", pat)
        }
    };
    let trailing_slash = rest.ends_with('/');
    let mut comps: Vec<&str> = rest.split('/').filter(|c| !c.is_empty()).collect();
    // `**/**` is `**`.
    let twice = comps.ends_with(&["**", "**"]);
    if opts.globstar {
        comps.dedup_by(|a, b| *a == "**" && *b == "**");
    }
    let base_fs = if root.is_empty() { cwd.to_path_buf() } else { crate::resolve(cwd, root) };
    let mut cur: Vec<(String, PathBuf)> = vec![(root.to_string(), base_fs)];
    for (idx, comp) in comps.iter().enumerate() {
        let last = idx + 1 == comps.len();
        let mut next: Vec<(String, PathBuf)> = Vec::new();
        if opts.globstar && *comp == "**" {
            // (A name that was only put together so far may not exist.)
            cur.retain(|(_, fs)| fs.is_dir());
            let named = !twice && comps[..idx].iter().all(|c| !has_glob_meta_ext(c, opts.extglob));
            if last && !trailing_slash {
                // `**` at the end: every file and directory below, and the
                // directory itself, as `dir/` if the pattern names it (bash).
                for (disp, fs) in &cur {
                    if !disp.is_empty() {
                        next.push((if !named || disp.ends_with('/') { disp.clone() } else { format!("{disp}/") }, fs.clone()));
                    }
                    walk_all(disp, fs, opts.dotglob, &mut next);
                }
                cur = next;
                continue;
            }
            for (disp, fs) in &cur {
                // zero dirs
                next.push((disp.clone(), fs.clone()));
                walk_dirs(disp, fs, opts.dotglob, last, &mut next);
            }
            cur = next;
            continue;
        }
        if !has_glob_meta_ext(comp, opts.extglob) {
            let lit = unescape(comp);
            for (disp, fs) in &cur {
                let p = crate::join_name(fs, &lit);
                let d = join_disp(disp, &lit);
                if last {
                    if if trailing_slash { p.is_dir() } else { std::fs::symlink_metadata(&p).is_ok() } {
                        next.push((d, p));
                    }
                } else {
                    next.push((d, p));
                }
            }
            cur = next;
            continue;
        }
        let flags = FnmatchFlags { pathname: true, period: !opts.dotglob, casefold: opts.nocase, noescape: false, extglob: opts.extglob };
        for (disp, fs) in &cur {
            let rd = match std::fs::read_dir(fs) {
                Ok(r) => r,
                Err(_) => continue,
            };
            let mut names: Vec<(String, PathBuf, bool)> = Vec::new();
            if opts.dots {
                let flags = FnmatchFlags { period: true, ..flags };
                names.extend([".", ".."].iter().filter(|n| fnmatch(comp, n, flags)).map(|n| (n.to_string(), fs.join(n), true)));
            }
            for e in rd.flatten() {
                let name = crate::from_fs_name(&e.file_name().to_string_lossy()).into_owned();
                if fnmatch(comp, &name, flags) {
                    let is_dir = e.file_type().map(|t| t.is_dir() || (t.is_symlink() && e.path().is_dir())).unwrap_or(false);
                    names.push((name, e.path(), is_dir));
                }
            }
            for (name, path, is_dir) in names {
                if (!last || trailing_slash) && !is_dir {
                    continue;
                }
                next.push((join_disp(disp, &name), path));
            }
        }
        cur = next;
        if cur.is_empty() {
            break;
        }
    }
    let mut out: Vec<String> = cur
        .into_iter()
        .filter(|(d, _)| !d.is_empty())
        .map(|(d, _)| if trailing_slash && !d.ends_with('/') { format!("{d}/") } else { d })
        .collect();
    // (What two `**` lead to in several ways is there several times, as in bash.)
    out.sort();
    out
}

fn join_disp(disp: &str, name: &str) -> String {
    if disp.is_empty() {
        name.to_string()
    } else if disp.ends_with(['/', '\\']) {
        format!("{disp}{name}")
    } else {
        format!("{disp}/{name}")
    }
}

/// Directories below `fs`. `links`: links to some, too, but not what is in them.
fn walk_dirs(disp: &str, fs: &Path, dotglob: bool, links: bool, out: &mut Vec<(String, PathBuf)>) {
    let rd = match std::fs::read_dir(fs) {
        Ok(r) => r,
        Err(_) => return,
    };
    for e in rd.flatten() {
        let name = crate::from_fs_name(&e.file_name().to_string_lossy()).into_owned();
        if !dotglob && name.starts_with('.') {
            continue;
        }
        if let Ok(t) = e.file_type() {
            if t.is_dir() {
                let d = join_disp(disp, &name);
                let p = e.path();
                out.push((d.clone(), p.clone()));
                walk_dirs(&d, &p, dotglob, links, out);
            } else if links && t.is_symlink() && e.path().is_dir() {
                out.push((join_disp(disp, &name), e.path()));
            }
        }
    }
}

/// Files and directories below `fs`, recursively (not into links).
fn walk_all(disp: &str, fs: &Path, dotglob: bool, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(fs) else { return };
    for e in rd.flatten() {
        let name = crate::from_fs_name(&e.file_name().to_string_lossy()).into_owned();
        if !dotglob && name.starts_with('.') {
            continue;
        }
        let d = join_disp(disp, &name);
        let p = e.path();
        out.push((d.clone(), p.clone()));
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            walk_all(&d, &p, dotglob, out);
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
    fn windows_paths() {
        let d = std::env::temp_dir().join(format!("qcore glob (x) {}", std::process::id()));
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("sub").join("f.txt"), "").unwrap();
        let w = d.to_string_lossy().replace('/', "\\");
        // As the shell passes quoted text: special characters escaped.
        let q: String = w.chars().flat_map(|c| if "\\()".contains(c) { vec!['\\', c] } else { vec![c] }).collect();
        let g = |p: String| glob(Path::new("C:/"), &p);
        assert_eq!(g(format!("{q}/*")), [format!("{w}/sub")]);
        assert_eq!(g(format!("{q}\\\\s*/f*")), [format!("{w}\\sub/f.txt")]);
        // An unquoted variable's.
        let dir = std::env::temp_dir().join(format!("qcore-glob-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.c"), "").unwrap();
        let u = dir.to_string_lossy().replace('/', "\\");
        assert_eq!(g(format!("{u}/*.c")), [format!("{u}/a.c")]);
        assert_eq!(windows_root("a\\*b/*", false), None);
        assert_eq!(windows_root("a/b/*", false), None);
        std::fs::remove_dir_all(&d).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The quick ways do what the matcher does.
    #[test]
    fn quick_is_the_same() {
        let slow = |p: &str, t: &str| fnmatch_chars(&p.chars().collect::<Vec<_>>(), &t.chars().collect::<Vec<_>>(), FnmatchFlags::default());
        let texts = ["", "a", "ab", "aa", "aab", "aba", "abab", "bab", "\u{10d}a\u{10d}", "a\u{10d}b", "b\na"];
        let pats = ["", "*", "**", "a", "a*", "*a", "*a*", "a*b", "a*a", "*ab*b", "a**b*", "\u{10d}*", "*\u{10d}", "ab", "*ab", "ab*", "aa*a", "*a*b*a*"];
        for p in pats {
            for t in texts {
                assert_eq!(fnmatch(p, t, FnmatchFlags::default()), slow(p, t), "{p} {t}");
                let cuts: Vec<usize> = t.char_indices().map(|(i, _)| i).chain([t.len()]).collect();
                for (prefix, long) in [(true, true), (true, false), (false, true), (false, false)] {
                    let Some(got) = quick_trim(t, p, prefix, long, FnmatchFlags::default()) else { continue };
                    let hit = |&&i: &&usize| slow(p, if prefix { &t[..i] } else { &t[i..] });
                    let at = if prefix == long { cuts.iter().rev().find(hit) } else { cuts.iter().find(hit) };
                    let want = at.map_or(t, |&i| if prefix { &t[i..] } else { &t[..i] });
                    assert_eq!(got, want, "{p} {t} {prefix} {long}");
                }
            }
        }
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
