use std::path::{Path, PathBuf};

fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("qtext_test_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run_in(cwd: &Path, applet: &str, args: &[&str], input: &[u8]) -> (i32, String, String) {
    let f = crate::APPLETS.iter().find(|(n, _)| *n == applet).unwrap().1;
    let mut argv = vec![applet.to_string()];
    argv.extend(args.iter().map(|s| s.to_string()));
    let mut stdin: &[u8] = input;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let env: Vec<(String, String)> = Vec::new();
    let code = {
        let mut ctx = qcore::Ctx {
            stdin: &mut stdin,
            stdout: &mut out,
            stderr: &mut err,
            cwd,
            env: &env,
            stdout_tty: false,
            stdin_tty: false,
            host: &qcore::NullHost,
        };
        f(&argv, &mut ctx)
    };
    (code, String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned())
}

fn run(applet: &str, args: &[&str], input: &str) -> (i32, String) {
    let (c, o, _) = run_in(&std::env::temp_dir(), applet, args, input.as_bytes());
    (c, o)
}

fn grep(args: &[&str], input: &str) -> (i32, String) {
    run("grep", args, input)
}

fn sed(args: &[&str], input: &str) -> String {
    let (c, o) = run("sed", args, input);
    assert_eq!(c, 0, "sed {args:?} failed");
    o
}

const TXT: &str = "apple\nbanana\ncherry\napple pie\nDate\n";

#[test]
fn grep_basic() {
    assert_eq!(grep(&["apple"], TXT), (0, "apple\napple pie\n".into()));
    assert_eq!(grep(&["zzz"], TXT), (1, "".into()));
    assert_eq!(grep(&["-v", "a"], TXT), (0, "cherry\n".into()));
    assert_eq!(grep(&["-c", "an"], TXT), (0, "1\n".into()));
    assert_eq!(grep(&["-i", "date"], TXT), (0, "Date\n".into()));
    assert_eq!(grep(&["-y", "DATE"], TXT), (0, "Date\n".into()));
    assert_eq!(grep(&["-w", "apple"], "apple\napples\nan apple.\n"), (0, "apple\nan apple.\n".into()));
    assert_eq!(grep(&["-x", "apple"], TXT), (0, "apple\n".into()));
    assert_eq!(grep(&["-n", "e"], "a\nbe\nc\nde\n"), (0, "2:be\n4:de\n".into()));
    assert_eq!(grep(&["-b", "c"], "ab\ncd\n"), (0, "3:cd\n".into()));
    assert_eq!(grep(&["-o", "[0-9]\\+"], "a1b22\nc\n333\n"), (0, "1\n22\n333\n".into()));
    assert_eq!(grep(&["-ob", "b"], "abcb\n"), (0, "1:b\n3:b\n".into()));
    assert_eq!(grep(&["-q", "apple"], TXT), (0, "".into()));
    assert_eq!(grep(&["-q", "nope"], TXT), (1, "".into()));
    assert_eq!(grep(&["-e", "apple", "-e", "cherry"], TXT), (0, "apple\ncherry\napple pie\n".into()));
    assert_eq!(grep(&["-E", "ban|che"], TXT), (0, "banana\ncherry\n".into()));
    assert_eq!(grep(&["-F", "a.p"], "a.p\naxp\n"), (0, "a.p\n".into()));
    assert_eq!(grep(&["-m", "1", "apple"], TXT), (0, "apple\n".into()));
    assert_eq!(grep(&["-c", "-v", "apple"], TXT), (0, "3\n".into()));
    assert_eq!(grep(&["-in", "APPLE"], TXT), (0, "1:apple\n4:apple pie\n".into()));
    assert_eq!(grep(&["", "-c"], TXT), (0, "5\n".into()));
    assert_eq!(grep(&["--", "-x"], "a-x\nb\n"), (0, "a-x\n".into()));
    assert_eq!(grep(&["\\(a\\)\\1"], "aa\nab\n"), (0, "aa\n".into()));
    assert_eq!(grep(&["$'a\\nb'"], "x\n").0, 1);
    assert_eq!(grep(&["-e", "a\nc"], "a\nb\nc\n"), (0, "a\nc\n".into()));
    assert_eq!(grep(&["x"], "a\nx"), (0, "x\n".into()));
    assert_eq!(grep(&["-v", "x"], "x\na"), (0, "a\n".into()));
    assert_eq!(grep(&["^$"], "a\n\nb\n"), (0, "\n".into()));
    assert_eq!(grep(&["-c", "^"], "a\n\nb\n"), (0, "3\n".into()));
    assert_eq!(grep(&["-c", "$"], "a\nb"), (0, "2\n".into()));
    assert_eq!(grep(&["-z", "b"], "a\0b\0"), (0, "b\0".into()));
    assert_eq!(grep(&["--max-count=1", "--line-number", "a"], TXT), (0, "1:apple\n".into()));
    assert_eq!(grep(&["-P", "\\d+"], "a1\nb\n"), (0, "a1\n".into()));
    assert_eq!(grep(&["[", "x"], "").0, 2);
}

#[test]
fn grep_aliases() {
    assert_eq!(run("egrep", &["a|b"], "a\nb\nc\n"), (0, "a\nb\n".into()));
    assert_eq!(run("fgrep", &["a|b"], "a|b\nb\n"), (0, "a|b\n".into()));
}

#[test]
fn grep_context() {
    let t = "1\n2\nx3\n4\n5\n6\nx7\n8\n";
    assert_eq!(grep(&["-A1", "x"], t).1, "x3\n4\n--\nx7\n8\n");
    assert_eq!(grep(&["-B1", "x"], t).1, "2\nx3\n--\n6\nx7\n");
    assert_eq!(grep(&["-C1", "-n", "x"], t).1, "2-2\n3:x3\n4-4\n--\n6-6\n7:x7\n8-8\n");
    assert_eq!(grep(&["-2", "x"], t).1, "1\n2\nx3\n4\n5\n6\nx7\n8\n");
    assert_eq!(grep(&["-A1", "--no-group-separator", "x"], t).1, "x3\n4\nx7\n8\n");
    assert_eq!(grep(&["-vA1", "[0-9]"], "a\n1\n2\nb\n").1, "a\n1\n--\nb\n");
}

#[test]
fn grep_color() {
    let (_, o) = grep(&["--color=always", "b"], "abc\n");
    assert_eq!(o, "a\x1b[01;31m\x1b[Kb\x1b[m\x1b[Kc\n");
    let (_, o) = grep(&["--color=always", "-n", "b"], "abc\n");
    assert_eq!(o, "\x1b[32m\x1b[K1\x1b[m\x1b[K\x1b[36m\x1b[K:\x1b[m\x1b[Ka\x1b[01;31m\x1b[Kb\x1b[m\x1b[Kc\n");
    assert_eq!(grep(&["--color=never", "b"], "abc\n").1, "abc\n");
}

#[test]
fn grep_files() {
    let d = tmpdir("grepfiles");
    std::fs::write(d.join("a.txt"), "hello\nworld\n").unwrap();
    std::fs::write(d.join("b.txt"), "nothing\n").unwrap();
    std::fs::create_dir_all(d.join("sub/deep")).unwrap();
    std::fs::write(d.join("sub/c.log"), "hello log\n").unwrap();
    std::fs::write(d.join("sub/deep/d.txt"), "hello deep\n").unwrap();
    std::fs::write(d.join("bin.dat"), b"hello\0binary\n").unwrap();
    std::fs::write(d.join("pats"), "world\nnothing\n").unwrap();
    let g = |args: &[&str]| run_in(&d, "grep", args, b"");
    assert_eq!(g(&["hello", "a.txt"]).1, "hello\n");
    assert_eq!(g(&["hello", "a.txt", "b.txt"]), (0, "a.txt:hello\n".into(), String::new()));
    assert_eq!(g(&["-h", "o", "a.txt", "b.txt"]).1, "hello\nworld\nnothing\n");
    assert_eq!(g(&["-H", "hello", "a.txt"]).1, "a.txt:hello\n");
    assert_eq!(g(&["-l", "o", "a.txt", "b.txt"]).1, "a.txt\nb.txt\n");
    assert_eq!(g(&["-L", "hello", "a.txt", "b.txt"]).1, "b.txt\n");
    assert_eq!(g(&["-c", "o", "a.txt", "b.txt"]).1, "a.txt:2\nb.txt:1\n");
    assert_eq!(g(&["-f", "pats", "a.txt", "b.txt"]).1, "a.txt:world\nb.txt:nothing\n");
    let (c, o, e) = g(&["hello", "nope.txt"]);
    assert_eq!((c, o.as_str()), (2, ""));
    assert!(e.contains("nope.txt: No such file or directory"), "{e}");
    let (c, _, e) = g(&["-s", "hello", "nope.txt", "a.txt"]);
    assert_eq!(c, 2);
    assert_eq!(e, "");
    assert_eq!(g(&["-q", "hello", "nope.txt", "a.txt"]).0, 0);
    let (c, o, e) = g(&["hello", "bin.dat"]);
    assert_eq!((c, o.as_str(), e.as_str()), (0, "", "grep: bin.dat: binary file matches\n"));
    assert_eq!(g(&["-a", "hello", "bin.dat"]).1, "hello\0binary\n");
    assert_eq!(g(&["-c", "hello", "bin.dat"]).1, "1\n");
    assert_eq!(g(&["-I", "hello", "bin.dat"]).0, 1);
    let (c, _, e) = g(&["hello", "sub"]);
    assert_eq!(c, 2);
    assert!(e.contains("sub: Is a directory"));
    let mut r = g(&["-r", "hello", "sub"]).1.lines().map(String::from).collect::<Vec<_>>();
    r.sort();
    assert_eq!(r, vec!["sub/c.log:hello log", "sub/deep/d.txt:hello deep"]);
    let r = g(&["-r", "--include=*.txt", "hello"]).1;
    let mut r: Vec<&str> = r.lines().collect();
    r.sort();
    assert_eq!(r, vec!["a.txt:hello", "sub/deep/d.txt:hello deep"]);
    let r = g(&["-rl", "--exclude-dir=deep", "--exclude=*.dat", "hello", "."]).1;
    let mut r: Vec<&str> = r.lines().collect();
    r.sort();
    assert_eq!(r, vec!["./a.txt", "./sub/c.log"]);
    assert_eq!(g(&["-rh", "deep", "sub"]).1, "hello deep\n");
    assert_eq!(g(&["-r", "hello", "a.txt"]).1, "hello\n");
    // Many files (parallel path) keep operand order.
    for i in 0..40 {
        std::fs::write(d.join(format!("m{i:02}")), format!("line {i}\nmatch {i}\n")).unwrap();
    }
    let names: Vec<String> = (0..40).map(|i| format!("m{i:02}")).collect();
    let mut args = vec!["match"];
    args.extend(names.iter().map(|s| s.as_str()));
    let out = g(&args).1;
    let want: String = (0..40).map(|i| format!("m{i:02}:match {i}\n")).collect();
    assert_eq!(out, want);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn grep_big_buffer() {
    // Lines spanning chunk boundaries, line numbers and context across chunks.
    let mut t = String::new();
    for i in 0..100_000 {
        t.push_str(&format!("line {i} {}\n", if i % 25_000 == 7 { "MARK" } else { "filler text" }));
    }
    let (_, o) = grep(&["-n", "MARK"], &t);
    assert_eq!(o, "8:line 7 MARK\n25008:line 25007 MARK\n50008:line 50007 MARK\n75008:line 75007 MARK\n");
    let (_, o) = grep(&["-c", "-v", "MARK"], &t);
    assert_eq!(o, "99996\n");
    let (_, o) = grep(&["-B2", "-n", "line 75007 "], &t);
    assert_eq!(o, "75006-line 75005 filler text\n75007-line 75006 filler text\n75008:line 75007 MARK\n");
    let long = "x".repeat(1_000_000) + "needle\nshort\n";
    assert_eq!(grep(&["-c", "needle"], &long).1, "1\n");
    assert_eq!(grep(&["-c", "[n]eedle$"], &long).1, "1\n");
}

#[test]
fn sed_subst() {
    assert_eq!(sed(&["s/a/X/"], "banana\n"), "bXnana\n");
    assert_eq!(sed(&["s/a/X/g"], "banana\n"), "bXnXnX\n");
    assert_eq!(sed(&["s/a/X/2"], "banana\n"), "banXna\n");
    assert_eq!(sed(&["s/a/X/2g"], "banana\n"), "banXnX\n");
    assert_eq!(sed(&["-n", "s/an/AN/p"], "banana\nxyz\n"), "bANana\n");
    assert_eq!(sed(&["s/\\(b\\)\\(a\\)/\\2\\1/"], "banana\n"), "abnana\n");
    assert_eq!(sed(&["-E", "s/(b)(a)/\\2\\1/"], "banana\n"), "abnana\n");
    assert_eq!(sed(&["-r", "s/a+/<&>/g"], "caaat\n"), "c<aaa>t\n");
    assert_eq!(sed(&["s/x*/-/g"], "abc\n"), "-a-b-c-\n");
    assert_eq!(sed(&["s/b*/X/g"], "abc\n"), "XaXcX\n");
    assert_eq!(sed(&["s|/usr|/opt|"], "/usr/bin\n"), "/opt/bin\n");
    assert_eq!(sed(&["s/\\//_/g"], "a/b/c\n"), "a_b_c\n");
    assert_eq!(sed(&["s/a/\\n/"], "xay\n"), "x\ny\n");
    assert_eq!(sed(&["s/a/\\t/"], "xay\n"), "x\ty\n");
    assert_eq!(sed(&["s/a/\\&/"], "xay\n"), "x&y\n");
    assert_eq!(sed(&["s/\\w\\+/\\u&/g"], "hello world\n"), "Hello World\n");
    assert_eq!(sed(&["s/.*/\\U&/"], "abc\n"), "ABC\n");
    assert_eq!(sed(&["-E", "s/(\\w+) (\\w+)/\\U\\1\\E \\2/"], "foo bar\n"), "FOO bar\n");
    assert_eq!(sed(&["s/A/x/I"], "bAa\n"), "bxa\n");
    assert_eq!(sed(&["s/a/x/gi"], "aA\n"), "xx\n");
    assert_eq!(sed(&["/a/s//X/g"], "banana\n"), "bXnXnX\n");
    assert_eq!(sed(&["s/é/e/g"], "café é\n"), "cafe e\n");
    assert_eq!(sed(&["s/./X/g"], "aé\n"), "XX\n");
    assert_eq!(sed(&["s/\\x41/b/"], "A\n"), "b\n");
    assert_eq!(sed(&["N;s/a\\nb/X/"], "a\nb\n"), "X\n");
    assert_eq!(sed(&["N;s/^b/X/Mg"], "a\nb\n"), "a\nX\n");
    assert_eq!(sed(&["s/a/b/w /dev/stdout"], "a\nc\n"), "b\nb\nc\n");
}

#[test]
fn sed_addresses() {
    let t = "1\n2\n3\n4\n5\n6\n";
    assert_eq!(sed(&["-n", "2p"], t), "2\n");
    assert_eq!(sed(&["-n", "$p"], t), "6\n");
    assert_eq!(sed(&["2,4d"], t), "1\n5\n6\n");
    assert_eq!(sed(&["-n", "/2/,/4/p"], t), "2\n3\n4\n");
    assert_eq!(sed(&["-n", "1~2p"], t), "1\n3\n5\n");
    assert_eq!(sed(&["-n", "0~3p"], t), "3\n6\n");
    assert_eq!(sed(&["-n", "2,+2p"], t), "2\n3\n4\n");
    assert_eq!(sed(&["-n", "2,~4p"], t), "2\n3\n4\n");
    assert_eq!(sed(&["-n", "0,/1/p"], t), "1\n");
    assert_eq!(sed(&["-n", "1,/1/p"], "1\n2\n1\n3\n"), "1\n2\n1\n");
    assert_eq!(sed(&["-n", "4,2p"], t), "4\n");
    assert_eq!(sed(&["2!d"], t), "2\n");
    assert_eq!(sed(&["-n", "/[24]/!p"], t), "1\n3\n5\n6\n");
    assert_eq!(sed(&["-n", "\\,3,p"], t), "3\n");
    assert_eq!(sed(&["-n", "/A/Ip"], "a\nb\n"), "a\n");
    assert_eq!(sed(&["-n", "2{p;p}"], t), "2\n2\n");
    assert_eq!(sed(&["-n", "2,3{/3/p}"], t), "3\n");
    assert_eq!(sed(&["-n", "$="], t), "6\n");
    assert_eq!(sed(&["-s", "-n", "$p", "-", "-"], "a\nb\n"), "b\n");
}

#[test]
fn sed_commands() {
    let t = "1\n2\n3\n";
    assert_eq!(sed(&["1!G;h;$!d"], t), "3\n2\n1\n");
    assert_eq!(sed(&[":a;N;$!ba;s/\\n/,/g"], t), "1,2,3\n");
    assert_eq!(sed(&["-n", "$!{h;d};x;G;p"], t), "2\n3\n");
    assert_eq!(sed(&["n;d"], "1\n2\n3\n4\n5\n"), "1\n3\n5\n");
    assert_eq!(sed(&["$!N;P;D"], "1\n2\n3\n"), "1\n2\n3\n");
    assert_eq!(sed(&["N;P;D"], "1\n1\n2\n"), "1\n1\n2\n");
    assert_eq!(sed(&["$!N;/^\\(.*\\)\\n\\1$/!P;D"], "a\na\nb\nb\nc\n"), "a\nb\nc\n");
    assert_eq!(sed(&["2q"], t), "1\n2\n");
    assert_eq!(sed(&["2Q"], t), "1\n");
    assert_eq!(run("sed", &["2q5"], t), (5, "1\n2\n".into()));
    assert_eq!(run("sed", &["Q3"], t), (3, "".into()));
    assert_eq!(sed(&["="], "a\nb\n"), "1\na\n2\nb\n");
    assert_eq!(sed(&["-n", "l"], "a\tb\\\n"), "a\\tb\\\\$\n");
    assert_eq!(sed(&["-n", "l 5"], "abcdefgh\n"), "abcd\\\nefgh$\n");
    assert_eq!(sed(&["y/abc/xyz/"], "aabbcc\n"), "xxyyzz\n");
    assert_eq!(sed(&["y/aé/éa/"], "aé\n"), "éa\n");
    assert_eq!(sed(&["2a hello"], t), "1\n2\nhello\n3\n");
    assert_eq!(sed(&["2i\\\nhello"], t), "1\nhello\n2\n3\n");
    assert_eq!(sed(&["2c\\\nnew"], t), "1\nnew\n3\n");
    assert_eq!(sed(&["2,3c gone"], t), "1\ngone\n");
    assert_eq!(sed(&["-e", "1a\\", "-e", "x\\", "-e", "y"], "1\n"), "1\nx\ny\n");
    assert_eq!(sed(&["a\\  two"], "1\n"), "1\n  two\n");
    assert_eq!(sed(&["$a end"], "1\n2"), "1\n2\nend\n");
    assert_eq!(sed(&["s/1/X/;ta;s/$/ no/;b;:a;s/$/ yes/"], "1\n2\n"), "X yes\n2 no\n");
    assert_eq!(sed(&["s/1/X/;Ta;s/$/ yes/;b;:a;s/$/ no/"], "1\n2\n"), "X yes\n2 no\n");
    assert_eq!(sed(&["z;s/^$/E/"], "abc\n"), "E\n");
    assert_eq!(sed(&["-n", "/2/{=;p}"], t), "2\n2\n");
    assert_eq!(sed(&["-n", "#n\np"], t), "1\n2\n3\n");
    assert_eq!(sed(&["#n\np"], t), "1\n2\n3\n");
    assert_eq!(sed(&["-n", "-e", "p # comment"], "a\n"), "a\n");
    assert_eq!(sed(&["-e", "s/a/b/", "-e", "s/b/c/"], "a\n"), "c\n");
    assert_eq!(sed(&["s/a/b/ ; s/b/c/"], "a\n"), "c\n");
    assert_eq!(sed(&["-n", "/x/{\np\n}"], "x\ny\n"), "x\n");
    assert_eq!(sed(&["-z", "s/a/b/"], "a\0a\0"), "b\0b\0");
    assert_eq!(sed(&["p"], "a"), "a\na");
    assert_eq!(sed(&["s/a/b/"], "a"), "b");
    assert_eq!(sed(&["$!d"], "a\nb"), "b");
    assert_eq!(sed(&["-n", "F"], "a\n"), "-\n");
    assert_eq!(sed(&["n"], "1\n"), "1\n");
    assert_eq!(sed(&["N"], "1\n"), "1\n");
    assert_eq!(sed(&["$!N;s/\\n/-/"], "1\n2\n3\n"), "1-2\n3\n");
}

#[test]
fn sed_errors() {
    for s in ["s/a/b", "p;q;x}", "{p", "b nolabel", "s/a/\\1/", "y/ab/c/", "k", "0p", "s/a/b/gg2x"] {
        let (c, _, e) = run_in(&std::env::temp_dir(), "sed", &[s], b"a\n");
        assert_eq!(c, if s == "b nolabel" { 4 } else { 1 }, "{s:?} should fail: {e}");
        assert!(e.starts_with("sed: "), "{e}");
    }
    let (c, _, e) = run_in(&std::env::temp_dir(), "sed", &["p", "no_such_file_qtext"], b"");
    assert_eq!(c, 2);
    assert!(e.contains("can't read no_such_file_qtext"));
}

#[test]
fn sed_files() {
    let d = tmpdir("sedfiles");
    std::fs::write(d.join("f1"), "one\ntwo\n").unwrap();
    std::fs::write(d.join("f2"), "three\nfour\n").unwrap();
    std::fs::write(d.join("ins"), "INSERTED\n").unwrap();
    let s = |args: &[&str]| run_in(&d, "sed", args, b"stdin line\n");
    assert_eq!(s(&["-n", "$p", "f1", "f2"]).1, "four\n");
    assert_eq!(s(&["-s", "-n", "$p", "f1", "f2"]).1, "two\nfour\n");
    assert_eq!(s(&["-n", "1p", "f1", "-", "f2"]).1, "one\n");
    assert_eq!(s(&["1r ins", "f1"]).1, "one\nINSERTED\ntwo\n");
    assert_eq!(s(&["R ins", "f1"]).1, "one\nINSERTED\ntwo\n");
    assert_eq!(s(&["-n", "w out.txt", "f1"]).0, 0);
    assert_eq!(std::fs::read_to_string(d.join("out.txt")).unwrap(), "one\ntwo\n");
    assert_eq!(s(&["-i", "s/o/0/g", "f1", "f2"]).0, 0);
    assert_eq!(std::fs::read_to_string(d.join("f1")).unwrap(), "0ne\ntw0\n");
    assert_eq!(std::fs::read_to_string(d.join("f2")).unwrap(), "three\nf0ur\n");
    assert_eq!(s(&["-i.bak", "1d", "f1"]).0, 0);
    assert_eq!(std::fs::read_to_string(d.join("f1")).unwrap(), "tw0\n");
    assert_eq!(std::fs::read_to_string(d.join("f1.bak")).unwrap(), "0ne\ntw0\n");
    assert_eq!(s(&["--in-place=orig_*", "s/^/>/", "f2"]).0, 0);
    assert_eq!(std::fs::read_to_string(d.join("f2")).unwrap(), ">three\n>f0ur\n");
    assert!(d.join("orig_f2").exists());
    std::fs::write(d.join("script.sed"), "s/stdin/STDIN/\n# comment\ns/line/LINE/\n").unwrap();
    assert_eq!(s(&["-f", "script.sed"]).1, "STDIN LINE\n");
    let left: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".tmp")).collect();
    assert!(left.is_empty());
    let _ = std::fs::remove_dir_all(&d);
}

/// `cargo test --release -p qtext -- --ignored perf --nocapture`
#[test]
#[ignore]
fn perf() {
    let mut t = Vec::with_capacity(110 << 20);
    let words = ["alpha", "beta", "gamma", "delta", "error", "warning", "info", "debug", "value", "result"];
    let mut x = 1u64;
    let mut n = 0u64;
    while t.len() < 100 << 20 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let w = words[(x % 10) as usize];
        let line = format!("2026-12-14 12:{:02}:{:02} [{}] request id={} took {}ms {}\n", x % 60, (x >> 8) % 60, w, x % 100000, x % 997, if x % 5000 == 0 { "NEEDLE" } else { "ok" });
        t.extend_from_slice(line.as_bytes());
        n += 1;
    }
    eprintln!("input: {} MB, {} lines", t.len() >> 20, n);
    let cwd = std::env::temp_dir();
    for args in [
        &["-c", "NEEDLE"][..],
        &["-c", "id=4242[0-9]"],
        &["-c", "-E", "took [0-9]{3}ms NEEDLE"],
        &["-c", "-i", "needle"],
        &["-c", "-E", "error|warning"],
        &["-c", "-v", "ok$"],
        &["-c", "-w", "beta"],
        &["-c", "[0-9][0-9]:[0-9][0-9] \\[d"],
        &["-c", "-F", "-e", "NEEDLE", "-e", "zzz", "-e", "qqq"],
    ] {
        let t0 = std::time::Instant::now();
        let (c, o, _) = run_in(&cwd, "grep", args, &t);
        let dt = t0.elapsed();
        eprintln!("grep {:<40} -> {:>8} ({c}) {:>7.1} ms  {:>6.0} MB/s", args.join(" "), o.trim(), dt.as_secs_f64() * 1e3, (t.len() as f64 / 1048576.0) / dt.as_secs_f64());
    }
    for args in [&["-n", "$p"][..], &["s/NEEDLE/X/"], &["-n", "/NEEDLE/p"], &["s/[0-9]\\+ms/N/g"]] {
        let t0 = std::time::Instant::now();
        let (_, o, _) = run_in(&cwd, "sed", args, &t);
        let dt = t0.elapsed();
        eprintln!("sed  {:<40} -> {:>8} bytes {:>7.1} ms  {:>6.0} MB/s", args.join(" "), o.len(), dt.as_secs_f64() * 1e3, (t.len() as f64 / 1048576.0) / dt.as_secs_f64());
    }
}
