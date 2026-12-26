use super::*;
use std::time::{Duration, Instant};

const B: Syntax = Syntax::Basic;
const E: Syntax = Syntax::Extended;

fn re(p: &str, s: Syntax) -> Regex {
    Regex::new(p, s).unwrap_or_else(|e| panic!("compile {p:?}: {e}"))
}

fn find(p: &str, s: Syntax, t: &str) -> Option<(usize, usize)> {
    re(p, s).find_at(t.as_bytes(), 0)
}

fn fstr<'a>(p: &str, s: Syntax, t: &'a str) -> Option<&'a str> {
    find(p, s, t).map(|(a, b)| &t[a..b])
}

fn caps<'a>(p: &str, s: Syntax, t: &'a str) -> Option<Vec<Option<&'a str>>> {
    let r = re(p, s);
    let c = r.captures_at(t.as_bytes(), 0)?;
    assert_eq!(c.len(), r.groups() + 1);
    Some(c.into_iter().map(|m| m.map(|(a, b)| &t[a..b])).collect())
}

fn fl(icase: bool, newline: bool) -> Flags {
    Flags { icase, newline }
}

#[test]
fn literals() {
    assert_eq!(find("abc", B, "xxabcxx"), Some((2, 5)));
    assert_eq!(find("abc", B, "xxabxx"), None);
    assert_eq!(find("", B, "abc"), Some((0, 0)));
    assert!(re("hello", E).is_match(b"say hello world"));
    assert_eq!(re("abc", B).as_literal(), Some(&b"abc"[..]));
    assert_eq!(re("a.c", B).as_literal(), None);
    assert_eq!(re("ab", B).find_at(b"ababab", 1), Some((2, 4)));
}

#[test]
fn bre_operators() {
    assert_eq!(fstr("a*", B, "baaa"), Some(""));
    assert_eq!(fstr("ba*", B, "baaa"), Some("baaa"));
    assert_eq!(fstr("a\\{2,3\\}", B, "aaaa"), Some("aaa"));
    assert_eq!(fstr("a\\{2\\}", B, "aaaa"), Some("aa"));
    assert_eq!(fstr("a\\{2,\\}", B, "aaaaa"), Some("aaaaa"));
    assert_eq!(fstr("xa\\{,2\\}", B, "xaaaa"), Some("xaa"));
    assert_eq!(fstr("a\\+", B, "baab"), Some("aa"));
    assert_eq!(fstr("ba\\?c", B, "xbcx"), Some("bc"));
    assert_eq!(fstr("cat\\|dog", B, "hotdog"), Some("dog"));
    // Literal metacharacters in BRE.
    assert_eq!(fstr("a+b", B, "aa+b"), Some("a+b"));
    assert_eq!(fstr("a?", B, "a?"), Some("a?"));
    assert_eq!(fstr("a|b", B, "a|b"), Some("a|b"));
    assert_eq!(fstr("(a)", B, "(a)"), Some("(a)"));
    assert_eq!(fstr("a{1}", B, "a{1}"), Some("a{1}"));
    // `*` literal at the start / after `\(` / after `^` / after `\|`.
    assert_eq!(fstr("*a", B, "x*a"), Some("*a"));
    assert_eq!(fstr("^*a", B, "*a"), Some("*a"));
    assert_eq!(fstr("\\(*a\\)", B, "b*a"), Some("*a"));
    assert_eq!(fstr("x\\|*a", B, "*a"), Some("*a"));
    // `^`/`$` are literal when not in anchor position.
    assert_eq!(fstr("a^b", B, "a^b"), Some("a^b"));
    assert_eq!(fstr("a$b", B, "a$b"), Some("a$b"));
    assert_eq!(fstr("\\(^a\\)", B, "ab"), Some("a"));
    assert_eq!(find("\\(^a\\)", B, "ba"), None);
    assert_eq!(fstr("\\(a$\\)", B, "ba"), Some("a"));
    assert_eq!(find("a$\\|q", B, "ab"), None);
    assert_eq!(fstr("x\\|^a", B, "ab"), Some("a"));
    // Escaped specials.
    assert_eq!(fstr("a\\.c", B, "abc a.c"), Some("a.c"));
    assert_eq!(fstr("\\*", B, "a*"), Some("*"));
    assert_eq!(fstr("\\[x\\]", B, "[x]"), Some("[x]"));
    assert_eq!(fstr("\\/", B, "a/b"), Some("/"));
}

#[test]
fn ere_operators() {
    assert_eq!(fstr("a+", E, "baab"), Some("aa"));
    assert_eq!(fstr("colou?r", E, "color"), Some("color"));
    assert_eq!(fstr("(ab)+", E, "xababx"), Some("abab"));
    assert_eq!(fstr("a{2,3}", E, "aaaa"), Some("aaa"));
    assert_eq!(fstr("xa{,2}", E, "xaaa"), Some("xaa"));
    assert_eq!(fstr("a{", E, "a{"), Some("a{"));
    assert_eq!(fstr("a{1", E, "a{1"), Some("a{1"));
    assert_eq!(fstr("a{x}", E, "a{x}"), Some("a{x}"));
    assert_eq!(fstr("{1}", E, "{1}"), Some("{1}"));
    assert_eq!(fstr("*a", E, "*a"), Some("*a"));
    assert_eq!(fstr("+a", E, "+a"), Some("+a"));
    assert_eq!(fstr("()b", E, "ab"), Some("b"));
    assert_eq!(fstr("(|a)b", E, "ab"), Some("ab"));
    assert_eq!(fstr("a||b", E, "b"), Some("b"));
    assert_eq!(fstr("a||b", E, "c"), Some(""));
    assert_eq!(fstr("x(a|)y", E, "xy"), Some("xy"));
    assert_eq!(fstr("\\(a\\)", E, "(a)"), Some("(a)"));
    assert_eq!(fstr("a\\{1\\}", E, "a{1}"), Some("a{1}"));
    assert_eq!(fstr("a\\|b", E, "a|b"), Some("a|b"));
    assert_eq!(fstr("a**", E, "aaa"), Some("aaa"));
    assert_eq!(find("a^b", E, "a^b"), None);
    assert_eq!(find("a$b", E, "a$b"), None);
}

#[test]
fn leftmost_longest() {
    assert_eq!(fstr("a|ab", E, "abc"), Some("ab"));
    assert_eq!(fstr("ab|abcd|abc", E, "abcde"), Some("abcd"));
    assert_eq!(fstr("(a|ab)(c|bcd)", E, "abcd"), Some("abcd"));
    assert_eq!(fstr("x*|b", E, "b"), Some("b"));
    assert_eq!(fstr("abcd|bc", E, "abcd"), Some("abcd"));
    assert_eq!(fstr("bc|abcd", E, "xabcd"), Some("abcd"));
    assert_eq!(fstr("(a+|b+)*", E, "aabba"), Some("aabba"));
    assert_eq!(fstr("[0-9]+|[0-9]+\\.[0-9]+", E, "v3.14"), Some("3.14"));
}

#[test]
fn captures() {
    assert_eq!(caps("\\(ab\\)*c", B, "ababc"), Some(vec![Some("ababc"), Some("ab")]));
    assert_eq!(caps("(a)|(b)", E, "b"), Some(vec![Some("b"), None, Some("b")]));
    assert_eq!(caps("(a*)b", E, "aab"), Some(vec![Some("aab"), Some("aa")]));
    assert_eq!(caps("(.*)-(.*)", E, "a-b-c"), Some(vec![Some("a-b-c"), Some("a-b"), Some("c")]));
    assert_eq!(caps("\\([a-z]*\\) \\([0-9]*\\)", B, "abc 123"), Some(vec![Some("abc 123"), Some("abc"), Some("123")]));
    assert_eq!(caps("x(y)?z", E, "xz"), Some(vec![Some("xz"), None]));
    assert_eq!(caps("((a)(b))", E, "zab"), Some(vec![Some("ab"), Some("ab"), Some("a"), Some("b")]));
    assert_eq!(re("\\(a\\)\\(b\\(c\\)\\)", B).groups(), 3);
    assert_eq!(re("abc", B).groups(), 0);
    let r = re("(b+)", E);
    assert_eq!(r.captures_at(b"abbcbb", 3), Some(vec![Some((4, 6)), Some((4, 6))]));
}

#[test]
fn backrefs() {
    assert_eq!(fstr("\\(a*\\)b\\1", B, "aabaa"), Some("aabaa"));
    assert_eq!(find("\\(a*\\)b\\1", B, "aaba"), Some((1, 4)));
    assert_eq!(fstr("\\(.\\)\\1", B, "abccd"), Some("cc"));
    assert_eq!(fstr("(.)\\1", E, "abccd"), Some("cc"));
    assert_eq!(find("^\\(.*\\)\\1$", B, "abcabc"), Some((0, 6)));
    assert_eq!(find("^\\(.*\\)\\1$", B, "abcab"), None);
    assert_eq!(caps("\\([a-z]*\\) \\1", B, "foo foo"), Some(vec![Some("foo foo"), Some("foo")]));
    assert_eq!(caps("\\([a-z]*\\) \\1", B, "xx foo foo"), Some(vec![Some(" "), Some("")]));
    let r = Regex::with_flags("(a)\\1", E, fl(true, false)).unwrap();
    assert!(r.is_match(b"aA"));
    assert!(re("\\(a\\)\\1", B).has_backrefs());
    // Longest among backtracking alternatives.
    assert_eq!(fstr("\\(a\\|ab\\)\\1", B, "ababx"), Some("abab"));
}

#[test]
fn brackets() {
    assert_eq!(fstr("[]a]*", B, "]a]b"), Some("]a]"));
    assert_eq!(fstr("[^]a]", B, "]ab"), Some("b"));
    assert_eq!(fstr("[a-]*", B, "a-a-b"), Some("a-a-"));
    assert_eq!(fstr("[[:digit:]]\\+", B, "ab123c"), Some("123"));
    assert_eq!(fstr("[[:alpha:]_][[:alnum:]_]*", E, "1 foo_9 x"), Some("foo_9"));
    assert_eq!(fstr("[[:space:]]+", E, "a \t b"), Some(" \t "));
    assert_eq!(fstr("[[:upper:]]+", E, "abCDe"), Some("CD"));
    assert_eq!(fstr("[[:punct:]]+", E, "ab!?c"), Some("!?"));
    assert_eq!(fstr("[[:xdigit:]]+", E, "zz0fAgz"), Some("0fA"));
    assert_eq!(fstr("[\\]+", E, "a\\\\b"), Some("\\\\"));
    assert_eq!(fstr("[.a.]", E, "ba"), Some("a"));
    assert_eq!(fstr("[[.-.]a]+", E, "x-a-"), Some("-a-"));
    assert_eq!(fstr("[[=e=]]", E, "xe"), Some("e"));
    assert_eq!(fstr("[a-c]+", E, "xabcd"), Some("abc"));
    assert_eq!(fstr("[^a-c]+", E, "abxyc"), Some("xy"));
    assert_eq!(fstr("[*.]\\+", B, "a*.b"), Some("*."));
}

#[test]
fn utf8() {
    assert_eq!(fstr(".", B, "é"), Some("é"));
    assert_eq!(find("..", B, "é"), None);
    assert_eq!(fstr("[^a]", B, "é"), Some("é"));
    assert_eq!(find("[^é]", B, "é"), None);
    assert_eq!(fstr("[é]", B, "aé"), Some("é"));
    assert_eq!(fstr("[à-ü]+", E, "xéèü!"), Some("éèü"));
    assert_eq!(fstr("é+", E, "ééé"), Some("ééé"));
    assert_eq!(fstr("[[:alpha:]]+", E, "1café2"), Some("café"));
    assert_eq!(fstr("x.y", E, "x€y"), Some("x€y"));
    assert_eq!(fstr("x.y", E, "x😀y"), Some("x😀y"));
    assert_eq!(fstr("^.$", E, "😀"), Some("😀"));
    // Invalid bytes are single units.
    let r = re("a.c", B);
    assert_eq!(r.find_at(b"a\xffc", 0), Some((0, 3)));
    assert_eq!(re("[^a]", B).find_at(b"\xe9 ", 0), Some((0, 1)));
    assert_eq!(re(".", B).find_at(b"\x80", 0), Some((0, 1)));
    assert_eq!(re("^.*$", B).find_at(b"caf\xe9 au lait", 0), Some((0, 12)));
    // A truncated sequence (lead + 1 continuation) is one unit.
    assert_eq!(re("x[^a]y", B).find_at(b"x\xe9\xa9y", 0), Some((0, 4)));
    assert_eq!(re("x[^a][^a]y", B).find_at(b"x\xe9\xa9y", 0), None);
    // Patterns from raw bytes.
    let r = Regex::with_config(&[&b"caf\xe9"[..]], &Config::default()).unwrap();
    assert_eq!(r.find_at(b"un caf\xe9!", 0), Some((3, 7)));
}

#[test]
fn icase() {
    let r = Regex::with_flags("abc", B, fl(true, false)).unwrap();
    assert_eq!(r.find_at(b"xABcx", 0), Some((1, 4)));
    let r = Regex::with_flags("[a-c]+", E, fl(true, false)).unwrap();
    assert_eq!(r.find_at(b"xABCd", 0), Some((1, 4)));
    let r = Regex::with_flags("[^a]", E, fl(true, false)).unwrap();
    assert_eq!(r.find_at(b"Ab", 0), Some((1, 2)));
    let r = Regex::with_flags("é", E, fl(true, false)).unwrap();
    assert_eq!(r.find_at("É".as_bytes(), 0), Some((0, 2)));
    let r = Regex::with_flags("[[:lower:]]+", E, fl(true, false)).unwrap();
    assert_eq!(r.find_at(b"ABC", 0), Some((0, 3)));
    let r = Regex::with_flags("straße", E, fl(true, false)).unwrap();
    assert!(r.is_match("STRAßE".as_bytes()));
}

#[test]
fn gnu_escapes() {
    assert_eq!(fstr("\\w\\+", B, "  foo_1 "), Some("foo_1"));
    assert_eq!(fstr("\\w+", B, "a  w+ "), Some("w+"));
    assert_eq!(fstr("\\W+", E, "ab, cd"), Some(", "));
    assert_eq!(fstr("\\s+", E, "a \t b"), Some(" \t "));
    assert_eq!(fstr("\\S+", E, "  ab "), Some("ab"));
    assert_eq!(find("\\bfoo\\b", B, "a foo b"), Some((2, 5)));
    assert_eq!(find("\\bfoo\\b", B, "afoob"), None);
    assert_eq!(find("\\<foo", B, "foo"), Some((0, 3)));
    assert_eq!(find("\\<foo", B, "xfoo"), None);
    assert_eq!(find("foo\\>", B, "foo bar"), Some((0, 3)));
    assert_eq!(find("foo\\>", B, "foobar"), None);
    assert_eq!(find("o\\B", B, "foo"), Some((1, 2)));
    assert_eq!(find("\\`a", B, "aa"), Some((0, 1)));
    assert_eq!(find("a\\'", B, "aa"), Some((1, 2)));
    assert_eq!(re("\\`a", B).find_at(b"aa", 1), None);
    // A backslash before a letter without a meaning is ignored: sed and awk
    // translate \\t and \\n before they get here.
    assert_eq!(fstr("a\\tb", B, "a\tb"), None);
    assert_eq!(fstr("a\\tb", B, "atb"), Some("atb"));
    let c = Config { c_escapes: true, ..Config::default() };
    assert!(Regex::with_config(&["a\\tb"], &c).unwrap().is_match(b"a\tb"));
    assert_eq!(fstr("\\q", B, "q"), Some("q"));
}

#[test]
fn anchors_and_start() {
    let r = re("^a", B);
    assert_eq!(r.find_at(b"aaa", 0), Some((0, 1)));
    assert_eq!(r.find_at(b"aaa", 1), None);
    let r = re("a$", E);
    assert_eq!(r.find_at(b"aaa", 0), Some((2, 3)));
    let r = re("$", E);
    assert_eq!(r.find_at(b"abc", 1), Some((3, 3)));
    let r = re("^", E);
    assert_eq!(r.find_at(b"abc", 1), None);
    let r = re("\\bb", E);
    assert_eq!(r.find_at(b"ab b", 1), Some((3, 4)));
    // newline mode
    let r = Regex::with_flags("^b", E, fl(false, true)).unwrap();
    assert_eq!(r.find_at(b"a\nb", 0), Some((2, 3)));
    assert_eq!(r.find_at(b"a\nb", 1), Some((2, 3)));
    let r = Regex::with_flags("a$", E, fl(false, true)).unwrap();
    assert_eq!(r.find_at(b"a\nb", 0), Some((0, 1)));
    assert_eq!(re("a$", E).find_at(b"a\nb", 0), None);
    let r = Regex::with_flags("a.b", E, fl(false, true)).unwrap();
    assert_eq!(r.find_at(b"a\nb", 0), None);
    assert_eq!(re("a.b", E).find_at(b"a\nb", 0), Some((0, 3)));
    let r = Regex::with_flags("a[^x]b", E, fl(false, true)).unwrap();
    assert_eq!(r.find_at(b"a\nb", 0), None);
    let r = Regex::with_flags("a[\n]b", E, fl(false, true)).unwrap();
    assert_eq!(r.find_at(b"a\nb", 0), Some((0, 3)));
}

#[test]
fn global_iteration() {
    // Simulate sed s/x*/-/g on "abc": matches at 0,1,2,3 (empty).
    let r = re("x*", B);
    let t = b"abc";
    let mut pos = 0;
    let mut v = Vec::new();
    while pos <= t.len() {
        match r.find_at(t, pos) {
            Some((s, e)) => {
                v.push((s, e));
                pos = if e == s { e + 1 } else { e };
            }
            None => break,
        }
    }
    assert_eq!(v, vec![(0, 0), (1, 1), (2, 2), (3, 3)]);
    let r = re("[0-9]+", E);
    let t = b"a1b22c333";
    let mut pos = 0;
    let mut v = Vec::new();
    while let Some((s, e)) = r.find_at(t, pos) {
        v.push(&t[s..e]);
        pos = e;
    }
    assert_eq!(v, vec![&b"1"[..], b"22", b"333"]);
    assert_eq!(char_len_at("é".as_bytes(), 0), 2);
}

#[test]
fn errors() {
    for (p, s) in [
        ("a\\{1", B),
        ("[a", B),
        ("a\\)", B),
        ("\\(a", B),
        ("(a", E),
        ("a)", E),
        ("[[:foo:]]", E),
        ("[z-a]", E),
        ("\\1", B),
        ("(a)\\2", E),
        ("a\\", B),
        ("\\{1\\}", B),
        ("a\\{2,1\\}", B),
        ("a{2,1}", E),
        ("a{99999}", E),
    ] {
        assert!(Regex::new(p, s).is_err(), "{p:?} should fail");
    }
    let e = Regex::new("[a", B).unwrap_err();
    assert_eq!(e.to_string(), "Unmatched [, [^, [:, [., or [=");
}

#[test]
fn pathological_no_blowup() {
    let a30 = "a".repeat(30);
    let t0 = Instant::now();
    assert!(!re("(a*)*b", E).is_match(a30.as_bytes()));
    assert_eq!(re("(a*)*b", E).find_at(a30.as_bytes(), 0), None);
    assert_eq!(re("(a*)*b", E).captures_at(a30.as_bytes(), 0), None);
    assert!(!re("(a|aa)*c", E).is_match(a30.as_bytes()));
    assert!(!re("(x+x+)+y", E).is_match("x".repeat(40).as_bytes()));
    assert!(!re("\\(a*\\)*b", B).is_match(a30.as_bytes()));
    let r = re("(a*)*b", E);
    let mut t = a30.clone();
    t.push('b');
    assert_eq!(r.captures_at(t.as_bytes(), 0).map(|v| v[0]), Some(Some((0, 31))));
    // Large text with an expensive-to-find leftmost start.
    let big = "a".repeat(20000) + "c";
    assert_eq!(re("a.*b|c", E).find_at(big.as_bytes(), 0), Some((20000, 20001)));
    // DFA state explosion pattern falls back gracefully.
    let r = re("(a|b)*a(a|b){12}", E);
    let s: String = (0..5000).map(|i| if (i * 7 + i / 3) % 3 == 0 { 'a' } else { 'b' }).collect();
    let _ = r.find_at(s.as_bytes(), 0);
    assert!(t0.elapsed() < Duration::from_secs(5), "too slow: {:?}", t0.elapsed());
}

#[test]
fn multi_pattern_config() {
    let cfg = Config { syntax: B, ..Config::default() };
    let r = Regex::with_config(&["foo", "ba\\(r\\)\\1"], &cfg).unwrap();
    assert_eq!(r.groups(), 1);
    assert_eq!(r.find_at(b"xx barr", 0), Some((3, 7)));
    assert_eq!(r.find_at(b"xx foo", 0), Some((3, 6)));
    let cfg = Config { syntax: E, fixed: true, ..Config::default() };
    let r = Regex::with_config(&["a.b", "(x)"], &cfg).unwrap();
    assert_eq!(r.find_at(b"zz(x)", 0), Some((2, 5)));
    assert_eq!(r.find_at(b"axb", 0), None);
    let none: [&str; 0] = [];
    let r = Regex::with_config(&none, &cfg).unwrap();
    assert!(!r.is_match(b"anything"));
    // Many fixed strings (trie).
    let words: Vec<String> = (0..2000).map(|i| format!("w{i}x")).collect();
    let r = Regex::with_config(&words, &Config { fixed: true, ..Config::default() }).unwrap();
    assert_eq!(r.find_at(b"aaa w1999x", 0), Some((4, 10)));
    assert!(!r.is_match(b"w2000x"));
}

#[test]
fn word_and_line_config() {
    let cfg = Config { word: true, ..Config::default() };
    let r = Regex::with_config(&["foo"], &cfg).unwrap();
    assert_eq!(r.find_at(b"foobar foo", 0), Some((7, 10)));
    assert!(!r.is_match(b"foobar"));
    let r = Regex::with_config(&["@foo"], &cfg).unwrap();
    assert!(!r.is_match(b"a@foo"));
    assert!(r.is_match(b" @foo"));
    let r = Regex::with_config(&["fo*"], &cfg).unwrap();
    assert_eq!(r.find_at(b"foox fo", 0), Some((5, 7)));
    let cfg = Config { line: true, newline: true, never_nl: true, ..Config::default() };
    let r = Regex::with_config(&["b.*"], &cfg).unwrap();
    assert_eq!(r.find_at(b"ab\nbc\n", 0), Some((3, 5)));
    let cfg = Config { newline: true, never_nl: true, ..Config::default() };
    let r = Regex::with_config(&["a\\sb"], &cfg).unwrap();
    assert!(!r.is_match(b"a\nb"));
    assert!(r.is_match(b"a b"));
}

#[test]
fn anchor_nl_only_moves_anchors() {
    // GNU regex newline_anchor (m4): ^ and $ match at line boundaries,
    // while . and [^x] still match a newline.
    let cfg = Config { anchor_nl: true, ..Config::default() };
    let r = Regex::with_config(&["^b"], &cfg).unwrap();
    assert_eq!(r.find_at(b"a\nb", 0), Some((2, 3)));
    let r = Regex::with_config(&["a$"], &cfg).unwrap();
    assert_eq!(r.find_at(b"a\nb", 0), Some((0, 1)));
    let r = Regex::with_config(&["a.b"], &cfg).unwrap();
    assert!(r.is_match(b"a\nb"));
    let r = Regex::with_config(&["a[^x]b"], &cfg).unwrap();
    assert!(r.is_match(b"a\nb"));
    let r = Regex::with_config(&["\\`b"], &cfg).unwrap();
    assert!(!r.is_match(b"a\nb"));
}

#[test]
fn prefix_and_required() {
    assert_eq!(re("foo[0-9]", B).literal_prefix(), b"foo");
    assert_eq!(re("[0-9]+ERROR[a-z]", E).required_literal(), b"ERROR");
    assert_eq!(re("x(abc|abd)", E).literal_prefix(), b"xab");
    let r = re("[a-z]+@example\\.com", E);
    assert_eq!(r.required_literal(), b"@example.com");
    assert_eq!(r.find_at(b"mail bob@example.com now", 0), Some((5, 20)));
    let r = re("foo.*bar", E);
    let mut t = "x".repeat(10000);
    t.push_str("foo123bar");
    assert_eq!(r.find_at(t.as_bytes(), 0), Some((10000, 10009)));
    assert_eq!(r.shortest_match_at(t.as_bytes(), 0), Some(10009));
}

#[test]
fn searcher_and_threads() {
    let r = re("[0-9]+", E);
    let mut s = r.searcher();
    assert_eq!(s.find_at(b"ab12", 0), Some((2, 4)));
    assert!(s.is_match(b"7"));
    drop(s);
    let hs: Vec<_> = (0..8)
        .map(|i| {
            let r = r.clone();
            std::thread::spawn(move || {
                let t = format!("abc{}def", i * 1000);
                r.find_at(t.as_bytes(), 0)
            })
        })
        .collect();
    for h in hs {
        assert!(h.join().unwrap().is_some());
    }
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Regex>();
}

#[test]
fn random_cross_check() {
    // Compare DFA-based find_at against the Pike VM on random inputs.
    let pats = [
        "a(b|c)*d", "(ab|a)(bc|c)", "[a-c]+b", "a?b?c?", "(a|b)*abb", "x*", "b+$", "^a*", "(a|ab)(c|bcd)(d*)", "\\<a", "a\\>", ".b.",
        "[^a]c",
    ];
    let mut seed = 12345u64;
    let mut rnd = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for p in pats {
        let r = re(p, E);
        let inner = &r.inner;
        let mut c = r.new_cache();
        for _ in 0..300 {
            let len = (rnd() % 12) as usize;
            let t: Vec<u8> = (0..len).map(|_| b"abcd x"[(rnd() % 6) as usize]).collect();
            for start in 0..=t.len() {
                let a = inner.find_at(&mut c, &t, start);
                let b = nfa::pike(&inner.dfa.prog, &mut c.pike, &t, start, false, None).map(|v| (v[0], v[1]));
                assert_eq!(a, b, "pattern {p:?} text {:?} start {start}", String::from_utf8_lossy(&t));
            }
        }
    }
}

/// A random pattern of a few pieces.
fn pattern(rnd: &mut impl FnMut(usize) -> usize, depth: usize) -> String {
    const ATOMS: [&str; 22] = [
        "a", "b", "c", "ab", "d", " ", ".", "[ab]", "[^a]", "\\w", "\\W", "\\b", "\\B", "\\<", "\\>", "^", "$", "\\`", "\\'", "\n", "é", "x",
    ];
    let mut out = String::new();
    for _ in 0..1 + rnd(3) {
        let atom = ATOMS[rnd(ATOMS.len())];
        let group = depth < 2 && rnd(4) == 0;
        match group {
            true => out += &format!("({})", pattern(rnd, depth + 1)),
            false => out += atom,
        }
        if (group || atom.len() == 1 && !"^$".contains(atom) || atom.starts_with('[')) && rnd(3) == 0 {
            out += ["*", "+", "?", "{2}", "{0,2}"][rnd(5)];
        }
    }
    if depth < 2 && rnd(3) == 0 {
        out += "|";
        out += &pattern(rnd, depth + 1);
    }
    out
}

#[test]
fn fast_paths_against_the_plain_matcher() {
    let mut seed = 88172645463325252u64;
    let mut rnd = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 20) as usize % n
    };
    for _ in 0..if cfg!(debug_assertions) { 4000 } else { 40000 } {
        let p = pattern(&mut rnd, 0);
        let cfg = Config { syntax: E, icase: rnd(5) == 0, newline: rnd(4) == 0, anchor_nl: rnd(8) == 0, ..Config::default() };
        let r = Regex::with_config(&[&p], &cfg).unwrap_or_else(|e| panic!("{p:?}: {e}"));
        let inner = &r.inner;
        let mut c = r.new_cache();
        for _ in 0..12 {
            let t: String = (0..rnd(10)).map(|_| ['a', 'b', 'c', 'd', ' ', 'x', '\n', 'é', 'A'][rnd(9)]).collect();
            let start = if rnd(3) == 0 { t.char_indices().nth(1).map_or(0, |x| x.0) } else { 0 };
            let b = t.as_bytes();
            let plain = nfa::pike(&inner.dfa.prog, &mut c.pike, b, start, false, None).map(|v| (v[0], v[1]));
            let about = || format!("pattern {p:?} {cfg:?} text {t:?} start {start}");
            assert_eq!(inner.find_at(&mut c, b, start), plain, "find: {}", about());
            assert_eq!(inner.shortest_match_at(&mut c, b, start).is_some(), plain.is_some(), "shortest: {}", about());
            assert_eq!(inner.captures_at(&mut c, b, start).and_then(|v| v[0]), plain, "captures: {}", about());
            if start == 0 {
                assert_eq!(inner.is_match(&mut c, b), plain.is_some(), "is_match: {}", about());
            }
        }
    }
}

#[test]
fn start_only_at_the_start() {
    for (p, t, want) in [("^b|z", "abc", false), ("z|^x?b", "abc", false), ("^b|z", "bc", true), ("^b|z", "az", true)] {
        assert_eq!(re(p, E).is_match(t.as_bytes()), want, "{p} {t}");
    }
}

#[test]
fn one_character() {
    // These take a shorter way than the others; the same matches come out.
    for p in ["[aeiou]", "[[:digit:]]", "[0-9]", "([x-z])", "[a]"] {
        let (short, long) = (re(p, E), re(&format!("({p}|{p})"), E));
        assert!(short.inner.one && !long.inner.one, "{p}");
        let t = "héllo wörld 12\nxyz €a".as_bytes();
        for at in 0..=t.len() + 1 {
            assert_eq!(short.find_at(t, at), long.find_at(t, at), "{p} {at}");
        }
        assert_eq!(short.captures_at(t, 0).map(|c| c[0]), long.captures_at(t, 0).map(|c| c[0]));
    }
    for p in ["[^a]", "[[:space:]]", ".", "[aé]", "a?", "^[ab]", "[ab]$", "[ab]c", "\\<[ab]"] {
        assert!(!re(p, E).inner.one, "{p}");
    }
}
