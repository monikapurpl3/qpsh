//! qregex — POSIX BRE/ERE regular expressions with GNU extensions.
//!
//! * Matching is on bytes; `.` and bracket expressions consume a whole valid
//!   UTF-8 sequence as one character (otherwise a single byte).
//! * Searches return the **leftmost-longest** overall match (POSIX). Capture
//!   groups are then resolved inside that span with greedy, first-alternative
//!   priority (Perl-like); this differs from strict POSIX subexpression rules
//!   only for ambiguous patterns such as `(a|ab)(c|bcd)`.
//! * No exponential blowup without backreferences: a lazy DFA finds match
//!   boundaries, a Pike VM recovers captures. Patterns with backreferences
//!   use a backtracker (exponential in the worst case, like every engine).
//! * Literal prefilters: pure literals use a SIMD substring search; required
//!   literals reject non-matching texts early; the DFA skips to occurrences
//!   of a literal prefix.

mod class;
mod dfa;
mod nfa;
mod parse;
mod prog;

pub mod bytes;

use std::fmt;
use std::sync::{Arc, Mutex};

use bytes::Finder;
use dfa::{Dfa, DfaCache};
use nfa::{BtCache, PikeCache, NONE};
use parse::{Node, Opts, Parser};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Syntax {
    /// POSIX basic regular expressions (GNU flavour: `\+ \? \|`).
    Basic,
    /// POSIX extended regular expressions (with backreferences).
    Extended,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Flags {
    /// Case-insensitive (ASCII and simple Unicode case mapping).
    pub icase: bool,
    /// POSIX REG_NEWLINE: `.` and `[^...]` don't match `\n`; `^`/`$` also
    /// match after/before `\n`.
    pub newline: bool,
}

/// Extended compile options (superset of [`Flags`]) for tools like grep.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub syntax: Syntax,
    /// Patterns are literal strings.
    pub fixed: bool,
    pub icase: bool,
    pub newline: bool,
    /// Nothing in a match can match `\n` (line-oriented search over a
    /// multi-line buffer). Combine with `newline`.
    pub never_nl: bool,
    /// Match only whole words (grep `-w` semantics).
    pub word: bool,
    /// Match only whole lines (grep `-x`).
    pub line: bool,
    /// `^` and `$` also match after/before `\n`, without changing what
    /// `.` and `[^...]` match (GNU regex `newline_anchor`, used by m4).
    pub anchor_nl: bool,
    /// What separates lines for `newline`: 0 in `sed -z`.
    pub eol: u8,
    /// Each line is a text of its own: \\` and \\' are its ends (grep).
    pub lines: bool,
    /// `[:space:]` is an error, not a set of letters (grep, sed).
    pub check_brackets: bool,
    /// \\n, \\t and so on mean those characters, as in Perl. In POSIX and GNU
    /// syntax a backslash before a letter without a meaning is ignored.
    pub c_escapes: bool,
    /// In extended syntax `)` without a `(` is a letter (grep, awk).
    pub lone_paren: bool,
    /// A `*`, `+`, `?` or `{1}` in extended syntax with nothing to repeat.
    pub leading_repeat: LeadingRepeat,
}

/// See [`Config::leading_repeat`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum LeadingRepeat {
    /// Those characters (awk).
    #[default]
    Literal,
    /// Nothing (grep).
    Ignored,
    /// An error (sed, bash).
    Error,
}

impl Default for Config {
    fn default() -> Self {
        Config { syntax: Syntax::Basic, fixed: false, icase: false, newline: false, never_nl: false, word: false, line: false, anchor_nl: false, eol: b'\n', lines: false, check_brackets: false, c_escapes: false, lone_paren: false, leading_repeat: LeadingRepeat::Literal }
    }
}

#[derive(Debug, Clone)]
pub struct Error {
    pub msg: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for Error {}

struct Inner {
    dfa: Dfa,
    /// Backreference patterns: DFA of the pattern with backrefs relaxed to
    /// "any string", used to reject texts quickly.
    relaxed: Option<Dfa>,
    ngroups: usize,
    has_backrefs: bool,
    /// The whole pattern is this literal (no groups/assertions).
    lit: Option<Finder>,
    /// Every match contains this literal.
    req: Option<Finder>,
    /// Every match starts with this literal.
    prefix: Option<Finder>,
    anchored_start: bool,
    /// A match is one ASCII character out of `prog.first`: `[aeiou]`.
    one: bool,
    pool: Mutex<Vec<Box<Cache>>>,
}

/// Per-search scratch space (DFA state cache etc.).
pub struct Cache {
    dfa: DfaCache,
    rdfa: Option<DfaCache>,
    pike: PikeCache,
    bt: Option<BtCache>,
}

/// A compiled regular expression. Cheap to clone (shared); `Send + Sync`.
#[derive(Clone)]
pub struct Regex {
    inner: Arc<Inner>,
}

impl fmt::Debug for Regex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Regex(groups={})", self.inner.ngroups)
    }
}

impl Regex {
    pub fn new(pat: &str, syn: Syntax) -> Result<Regex, Error> {
        Self::with_flags(pat, syn, Flags::default())
    }

    pub fn with_flags(pat: &str, syn: Syntax, flags: Flags) -> Result<Regex, Error> {
        let cfg = Config { syntax: syn, icase: flags.icase, newline: flags.newline, ..Config::default() };
        Self::with_config(&[pat.as_bytes()], &cfg)
    }

    /// Compile a list of patterns (an alternation of independently parsed
    /// patterns, like grep's `-e P1 -e P2`). Patterns may be arbitrary bytes.
    /// Group numbers continue across patterns.
    pub fn with_config<P: AsRef<[u8]>>(pats: &[P], cfg: &Config) -> Result<Regex, Error> {
        let o = Opts { syntax: cfg.syntax, icase: cfg.icase, newline: cfg.newline, never_nl: cfg.never_nl, anchor_nl: cfg.anchor_nl, eol: cfg.eol, lines: cfg.lines, check_brackets: cfg.check_brackets, c_escapes: cfg.c_escapes, lone_paren: cfg.lone_paren, leading_repeat: cfg.leading_repeat };
        let mut branches = Vec::with_capacity(pats.len());
        let mut ngroups = 0u32;
        let mut backrefs = false;
        for p in pats {
            let p = p.as_ref();
            if cfg.fixed {
                branches.push(parse::literal_node(p, &o));
            } else {
                let r = Parser::new(p, o, ngroups).parse()?;
                ngroups += r.ngroups;
                backrefs |= r.has_backrefs;
                branches.push(r.node);
            }
        }
        let mut node = match branches.len() {
            0 => Node::Class(Box::default()),
            1 => branches.pop().unwrap_or(Node::Empty),
            _ => Node::Alt(branches),
        };
        if cfg.line {
            let (s, e) = if cfg.newline || cfg.never_nl {
                (parse::Look::LineStart, parse::Look::LineEnd)
            } else {
                (parse::Look::Start, parse::Look::End)
            };
            node = Node::Cat(vec![Node::Look(s), node, Node::Look(e)]);
        } else if cfg.word {
            node = Node::Cat(vec![Node::Look(parse::Look::NotWordPrev), node, Node::Look(parse::Look::NotWordNext)]);
        }
        Self::from_node(node, ngroups, backrefs, cfg.icase, cfg.eol)
    }

    fn from_node(node: Node, ngroups: u32, backrefs: bool, icase: bool, eol: u8) -> Result<Regex, Error> {
        let info = prog::lit_info(&node);
        let mut lit = Vec::new();
        let lit = if !backrefs && prog::pure_literal(&node, &mut lit) { Some(Finder::new(&lit)) } else { None };
        let req = if lit.is_none() && !info.req.is_empty() { Some(Finder::new(&info.req)) } else { None };
        let prefix = if lit.is_none() && !info.prefix.is_empty() { Some(Finder::new(&info.prefix)) } else { None };
        let anchored_start = prog::anchored_start(&node);
        let p = prog::compile(&node, ngroups, icase, backrefs, eol)?;
        let one = lit.is_none() && p.one_ascii();
        let dfa = Dfa::new(p, &info.prefix);
        let relaxed = if backrefs {
            let r = prog::relax(&node);
            let rp = prog::compile(&r, ngroups, icase, false, eol)?;
            Some(Dfa::new(rp, &info.prefix))
        } else {
            None
        };
        Ok(Regex {
            inner: Arc::new(Inner {
                dfa,
                relaxed,
                ngroups: ngroups as usize,
                has_backrefs: backrefs,
                lit,
                req,
                prefix,
                anchored_start,
                one,
                pool: Mutex::new(Vec::new()),
            }),
        })
    }

    fn get_cache(&self) -> Box<Cache> {
        let c = self.inner.pool.lock().unwrap_or_else(|e| e.into_inner()).pop();
        c.unwrap_or_else(|| Box::new(self.new_cache()))
    }

    fn put_cache(&self, c: Box<Cache>) {
        let mut p = self.inner.pool.lock().unwrap_or_else(|e| e.into_inner());
        if p.len() < 64 {
            p.push(c);
        }
    }

    /// Fresh scratch space for use with the `*_with` methods.
    pub fn new_cache(&self) -> Cache {
        let i = &self.inner;
        Cache {
            dfa: i.dfa.new_cache(),
            rdfa: i.relaxed.as_ref().map(|d| d.new_cache()),
            pike: PikeCache::new(&i.dfa.prog),
            bt: if i.has_backrefs { Some(BtCache::new(&i.dfa.prog)) } else { None },
        }
    }

    /// A searcher owning a cache (avoids the internal pool lock per call).
    pub fn searcher(&self) -> Searcher<'_> {
        Searcher { re: self, cache: Some(self.get_cache()) }
    }

    pub fn is_match(&self, text: &[u8]) -> bool {
        let mut c = self.get_cache();
        let r = self.inner.is_match(&mut c, text);
        self.put_cache(c);
        r
    }

    /// Leftmost match starting the search at byte `start`.
    pub fn find_at(&self, text: &[u8], start: usize) -> Option<(usize, usize)> {
        let mut c = self.get_cache();
        let r = self.inner.find_at(&mut c, text, start);
        self.put_cache(c);
        r
    }

    /// Like find_at, with capture groups; v[0] is the whole match.
    pub fn captures_at(&self, text: &[u8], start: usize) -> Option<Vec<Option<(usize, usize)>>> {
        let mut c = self.get_cache();
        let r = self.inner.captures_at(&mut c, text, start);
        self.put_cache(c);
        r
    }

    /// End of the match that ends first among matches starting at or after
    /// `start` (cheapest search; enough for "is there a match and where is
    /// its line"). For backreference patterns this is the end of the
    /// leftmost-longest match.
    pub fn shortest_match_at(&self, text: &[u8], start: usize) -> Option<usize> {
        let mut c = self.get_cache();
        let r = self.inner.shortest_match_at(&mut c, text, start);
        self.put_cache(c);
        r
    }

    pub fn is_match_with(&self, c: &mut Cache, text: &[u8]) -> bool {
        self.inner.is_match(c, text)
    }

    #[inline]
    pub fn find_at_with(&self, c: &mut Cache, text: &[u8], start: usize) -> Option<(usize, usize)> {
        self.inner.find_at(c, text, start)
    }

    pub fn captures_at_with(&self, c: &mut Cache, text: &[u8], start: usize) -> Option<Vec<Option<(usize, usize)>>> {
        self.inner.captures_at(c, text, start)
    }

    pub fn shortest_match_at_with(&self, c: &mut Cache, text: &[u8], start: usize) -> Option<usize> {
        self.inner.shortest_match_at(c, text, start)
    }

    /// Number of capture groups, excluding group 0.
    pub fn groups(&self) -> usize {
        self.inner.ngroups
    }

    /// A literal every match starts with (possibly empty).
    pub fn literal_prefix(&self) -> &[u8] {
        match (&self.inner.lit, &self.inner.prefix) {
            (Some(l), _) => l.needle(),
            (None, Some(p)) => p.needle(),
            _ => &[],
        }
    }

    /// A literal every match contains (possibly empty).
    pub fn required_literal(&self) -> &[u8] {
        match (&self.inner.lit, &self.inner.req) {
            (Some(l), _) => l.needle(),
            (None, Some(r)) => r.needle(),
            _ => &[],
        }
    }

    /// The pattern is exactly this literal string (no assertions/groups).
    pub fn as_literal(&self) -> Option<&[u8]> {
        self.inner.lit.as_ref().map(|f| f.needle())
    }

    pub fn has_backrefs(&self) -> bool {
        self.inner.has_backrefs
    }
}

/// A [`Regex`] paired with its own scratch cache.
pub struct Searcher<'r> {
    re: &'r Regex,
    cache: Option<Box<Cache>>,
}

impl Searcher<'_> {
    fn c(&mut self) -> &mut Cache {
        if self.cache.is_none() {
            self.cache = Some(Box::new(self.re.new_cache()));
        }
        self.cache.as_mut().map(|b| &mut **b).unwrap_or_else(|| unreachable!())
    }
    pub fn is_match(&mut self, text: &[u8]) -> bool {
        let re = self.re;
        re.inner.is_match(self.c(), text)
    }
    pub fn find_at(&mut self, text: &[u8], start: usize) -> Option<(usize, usize)> {
        let re = self.re;
        re.inner.find_at(self.c(), text, start)
    }
    pub fn captures_at(&mut self, text: &[u8], start: usize) -> Option<Vec<Option<(usize, usize)>>> {
        let re = self.re;
        re.inner.captures_at(self.c(), text, start)
    }
    pub fn shortest_match_at(&mut self, text: &[u8], start: usize) -> Option<usize> {
        let re = self.re;
        re.inner.shortest_match_at(self.c(), text, start)
    }
}

impl Drop for Searcher<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.cache.take() {
            self.re.put_cache(c);
        }
    }
}

/// Length of the character unit at `text[i]` as the matcher sees it: a
/// whole valid UTF-8 sequence, else one byte (a truncated sequence counts as
/// one unit). Use it to advance past empty matches (`s///g`, `gsub`).
pub fn char_len_at(text: &[u8], i: usize) -> usize {
    if i >= text.len() { 1 } else { nfa::unit_len(text, i) }
}

fn slots_to_caps(v: &[usize]) -> Vec<Option<(usize, usize)>> {
    v.chunks(2).map(|p| if p[0] == NONE || p[1] == NONE || p[1] < p[0] { None } else { Some((p[0], p[1])) }).collect()
}

impl Inner {
    fn is_match(&self, c: &mut Cache, text: &[u8]) -> bool {
        if let Some(l) = &self.lit {
            return l.find(text).is_some();
        }
        if let Some(r) = &self.req {
            if r.find(text).is_none() {
                return false;
            }
        }
        if self.has_backrefs {
            if let (Some(rd), Some(rc)) = (&self.relaxed, c.rdfa.as_mut()) {
                if let Ok(None) = rd.earliest(rc, text, 0, self.anchored_start) {
                    return false;
                }
            }
            return match c.bt.as_mut() {
                Some(bt) => nfa::backtrack(&self.dfa.prog, bt, text, 0, false).is_some(),
                None => false,
            };
        }
        match self.dfa.earliest(&mut c.dfa, text, 0, self.anchored_start) {
            Ok(r) => r.is_some(),
            Err(_) => nfa::pike(&self.dfa.prog, &mut c.pike, text, 0, self.anchored_start, None).is_some(),
        }
    }

    fn shortest_match_at(&self, c: &mut Cache, text: &[u8], start: usize) -> Option<usize> {
        if start > text.len() {
            return None;
        }
        if let Some(l) = &self.lit {
            return l.find(&text[start..]).map(|i| start + i + l.needle().len());
        }
        if self.has_backrefs {
            return self.find_at(c, text, start).map(|m| m.1);
        }
        if self.anchored_start && start > 0 {
            return None;
        }
        match self.dfa.earliest(&mut c.dfa, text, start, self.anchored_start) {
            Ok(r) => r,
            Err(_) => nfa::pike(&self.dfa.prog, &mut c.pike, text, start, self.anchored_start, None).map(|v| v[1]),
        }
    }

    #[inline]
    fn find_at(&self, c: &mut Cache, text: &[u8], start: usize) -> Option<(usize, usize)> {
        if start > text.len() {
            return None;
        }
        if self.one {
            let first = &self.dfa.prog.first;
            return text[start..].iter().position(|&b| first[b as usize]).map(|i| (start + i, start + i + 1));
        }
        if let Some(l) = &self.lit {
            return l.find(&text[start..]).map(|i| (start + i, start + i + l.needle().len()));
        }
        if let Some(r) = &self.req {
            if r.find(&text[start..]).is_none() {
                return None;
            }
        }
        if self.has_backrefs {
            if let (Some(rd), Some(rc)) = (&self.relaxed, c.rdfa.as_mut()) {
                if let Ok(None) = rd.earliest(rc, text, start, self.anchored_start) {
                    return None;
                }
            }
            let bt = c.bt.as_mut()?;
            return nfa::backtrack(&self.dfa.prog, bt, text, start, true).map(|v| (v[0], v[1]));
        }
        let prog = &self.dfa.prog;
        if self.anchored_start {
            if start > 0 {
                return None;
            }
            let mut budget = usize::MAX;
            return match self.dfa.longest(&mut c.dfa, text, 0, &mut budget) {
                Ok(r) => r.map(|e| (0, e)),
                Err(_) => nfa::pike(prog, &mut c.pike, text, 0, true, None).map(|v| (v[0], v[1])),
            };
        }
        let e1 = match self.dfa.earliest(&mut c.dfa, text, start, false) {
            Ok(None) => return None,
            Ok(Some(e)) => e,
            Err(_) => return nfa::pike(prog, &mut c.pike, text, start, false, None).map(|v| (v[0], v[1])),
        };
        // The leftmost match starts at or before e1: try candidate starts.
        let mut budget = 4 * (text.len() - start) + 4096;
        let mut p = start;
        while p <= e1 {
            if let Some(f) = &self.prefix {
                match f.find(&text[p..]) {
                    Some(k) => p += k,
                    None => break,
                }
                if p > e1 {
                    break;
                }
            }
            let cand = prog.nullable || (p < text.len() && prog.first[text[p] as usize]);
            if cand {
                match self.dfa.longest(&mut c.dfa, text, p, &mut budget) {
                    Ok(Some(e)) => return Some((p, e)),
                    Ok(None) => {}
                    Err(_) => break,
                }
                if budget == 0 {
                    break;
                }
            }
            if p >= text.len() {
                break;
            }
            p += nfa::unit_len(text, p);
        }
        // Budget exhausted (or an inconsistency): linear-time fallback.
        nfa::pike(prog, &mut c.pike, text, p.min(text.len()), false, None).map(|v| (v[0], v[1]))
    }

    fn captures_at(&self, c: &mut Cache, text: &[u8], start: usize) -> Option<Vec<Option<(usize, usize)>>> {
        if start > text.len() {
            return None;
        }
        if self.has_backrefs {
            if let (Some(rd), Some(rc)) = (&self.relaxed, c.rdfa.as_mut()) {
                if let Ok(None) = rd.earliest(rc, text, start, self.anchored_start) {
                    return None;
                }
            }
            let bt = c.bt.as_mut()?;
            return nfa::backtrack(&self.dfa.prog, bt, text, start, true).map(|v| slots_to_caps(&v));
        }
        let (s, e) = self.find_at(c, text, start)?;
        if self.ngroups == 0 {
            return Some(vec![Some((s, e))]);
        }
        match nfa::pike(&self.dfa.prog, &mut c.pike, text, s, true, Some(e)) {
            Some(v) => Some(slots_to_caps(&v)),
            None => {
                let mut v = vec![None; self.ngroups + 1];
                v[0] = Some((s, e));
                Some(v)
            }
        }
    }
}

#[cfg(test)]
mod tests;
