use qcore::{ChildReader, ChildWriter, Ctx, Host, RunOpts};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Vec<u8>>>);

impl Write for Shared {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Rd(io::Cursor<Vec<u8>>);
impl Read for Rd {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.read(b)
    }
}
impl ChildReader for Rd {
    fn wait(self: Box<Self>) -> i32 {
        0
    }
}

struct Wr {
    buf: Vec<u8>,
    out: Shared,
    sort: bool,
}
impl Write for Wr {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.sort {
            self.buf.extend_from_slice(b);
        } else {
            self.out.write_all(b)?;
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl ChildWriter for Wr {
    fn wait(mut self: Box<Self>) -> i32 {
        if self.sort {
            let s = String::from_utf8_lossy(&self.buf).into_owned();
            let mut lines: Vec<&str> = s.lines().collect();
            lines.sort();
            for l in lines {
                let _ = writeln!(self.out, "{l}");
            }
        }
        3
    }
}

/// Mock shell: `echo X`, `exit N`, `lines a b c`, `cat`, `sort`.
struct Mock {
    out: Shared,
}

impl Host for Mock {
    fn system(&self, cmd: &str) -> i32 {
        if let Some(n) = cmd.strip_prefix("exit ") {
            return n.trim().parse().unwrap_or(1);
        }
        if let Some(t) = cmd.strip_prefix("echo ") {
            let mut o = self.out.clone();
            let _ = writeln!(o, "{t}");
        }
        0
    }
    fn run(&self, _argv: &[String], _opts: &RunOpts) -> i32 {
        127
    }
    fn popen_read(&self, cmd: &str) -> io::Result<Box<dyn ChildReader>> {
        let data = if let Some(t) = cmd.strip_prefix("echo ") {
            format!("{t}\n")
        } else if let Some(t) = cmd.strip_prefix("lines ") {
            t.split(' ').map(|w| format!("{w}\n")).collect()
        } else {
            return Err(io::Error::new(io::ErrorKind::NotFound, "nope"));
        };
        Ok(Box::new(Rd(io::Cursor::new(data.into_bytes()))))
    }
    fn popen_write(&self, cmd: &str) -> io::Result<Box<dyn ChildWriter>> {
        match cmd {
            "cat" | "sort" => Ok(Box::new(Wr { buf: Vec::new(), out: self.out.clone(), sort: cmd == "sort" })),
            _ => Err(io::Error::new(io::ErrorKind::NotFound, "nope")),
        }
    }
}

fn tmpdir() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!("qawk-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// With the stack that qpsh gives its tools: a test has 2 MB, which is too little
/// for deep recursion in a build without optimization.
fn run_in(dir: &std::path::Path, args: &[&str], input: &str) -> (i32, String, String) {
    std::thread::scope(|s| std::thread::Builder::new().stack_size(64 << 20).spawn_scoped(s, || run_here(dir, args, input)).unwrap().join().unwrap())
}

fn run_here(dir: &std::path::Path, args: &[&str], input: &str) -> (i32, String, String) {
    let out = Shared::default();
    let mut stdout = out.clone();
    let mut stderr: Vec<u8> = Vec::new();
    let mut stdin = input.as_bytes();
    let env = vec![("HOME".to_string(), "/home/test".to_string()), ("TZ".to_string(), "UTC".to_string())];
    let host = Mock { out: out.clone() };
    let mut ctx = Ctx {
        stdin: &mut stdin,
        stdout: &mut stdout,
        stderr: &mut stderr,
        cwd: dir,
        env: &env,
        stdout_tty: false,
        stdin_tty: false,
        host: &host,
    };
    let argv: Vec<String> = std::iter::once("awk").chain(args.iter().copied()).map(String::from).collect();
    let code = qawk::APPLETS[0].1(&argv, &mut ctx);
    let o = String::from_utf8_lossy(&out.0.lock().unwrap()).into_owned();
    (code, o, String::from_utf8_lossy(&stderr).into_owned())
}

fn run(args: &[&str], input: &str) -> (i32, String, String) {
    let d = tmpdir();
    let r = run_in(&d, args, input);
    let _ = std::fs::remove_dir_all(&d);
    r
}

fn awk(args: &[&str], input: &str) -> String {
    let (code, out, err) = run(args, input);
    assert!(err.is_empty(), "stderr for {args:?}: {err}");
    assert_eq!(code, 0, "exit code for {args:?} (out={out:?})");
    out
}

fn t(prog: &str, input: &str, expect: &str) {
    assert_eq!(awk(&[prog], input), expect, "program: {prog}");
}

#[test]
fn applets() {
    let names: Vec<&str> = qawk::APPLETS.iter().map(|a| a.0).collect();
    assert_eq!(names, ["awk", "gawk", "nawk", "mawk"]);
}

#[test]
fn one_liners() {
    let data = "alice 10 x\nbob 20 y\ncarol 30 z\n";
    t("{print $1}", data, "alice\nbob\ncarol\n");
    t("{s += $2} END {print s}", data, "60\n");
    t("NR==2", data, "bob 20 y\n");
    t("END{print NR}", data, "3\n");
    t("{print NF}", "a b c\n\n  x  \n", "3\n0\n1\n");
    t("{print $NF}", data, "x\ny\nz\n");
    t("{ $2 = \"\"; print }", "a b c\n", "a  c\n");
    t("NR % 2 == 1", "1\n2\n3\n4\n", "1\n3\n");
    t("length > 3", "ab\nabcd\nabcde\n", "abcd\nabcde\n");
    t("{ print length($0) }", "héllo\n", "5\n");
    t("{ n = split($0, a, \"\"); print n, a[2] }", "héllo\n", "5 é\n");
    t("{ $1 = $1; print }", "  a   b  \n", "a b\n");
    t("BEGIN { printf \"%s-%s\\n\", \"a\", \"b\" }", "", "a-b\n");
    t("{ print $1, $3 }", data, "alice x\nbob y\ncarol z\n");
    t("/bob/,/carol/ { print NR }", data, "2\n3\n");
    t("!/bob/", data, "alice 10 x\ncarol 30 z\n");
    t("$2 > 15 { print $1 }", data, "bob\ncarol\n");
    t("{ line[NR] = $0 } END { for (i = NR; i > 0; i--) print line[i] }", "1\n2\n3\n", "3\n2\n1\n");
    t("{ w += NF; c += length + 1 } END { print NR, w, c }", "a b\nccc\n", "2 3 8\n");
    t("BEGIN { while ((\"echo hi there\" | getline line) > 0) print \"got\", line }", "", "got hi there\n");
    t("NF", "a\n\nb\n", "a\nb\n");
    t("END { print $0 }", "x\nlast line\n", "last line\n");
}

#[test]
fn options() {
    assert_eq!(awk(&["-F:", "{print $2}"], "a:b:c\n"), "b\n");
    assert_eq!(awk(&["-F", ":", "{print $3}"], "a:b:c\n"), "c\n");
    assert_eq!(awk(&["-Ft", "{print $2}"], "a\tb\n"), "b\n");
    assert_eq!(awk(&["-F\\t", "{print $2}"], "a\tb c\n"), "b c\n");
    assert_eq!(awk(&["-v", "x=5", "-v", "y=a\\tb", "BEGIN{print x+1; print y}"], ""), "6\na\tb\n");
    assert_eq!(awk(&["-vx=hello", "BEGIN{print x}"], ""), "hello\n");
    assert_eq!(awk(&["--", "BEGIN{print 1}"], ""), "1\n");
    assert_eq!(awk(&["-F", ",", "-v", "OFS=-", "{$1=$1; print}"], "a,b,c\n"), "a-b-c\n");
    let (code, out, _) = run(&["--version"], "");
    assert_eq!(code, 0);
    assert!(out.contains("Awk"));
    let (code, _, err) = run(&[], "");
    assert_eq!(code, 2);
    assert!(err.contains("usage"));
}

#[test]
fn files_and_assignments() {
    let d = tmpdir();
    std::fs::write(d.join("a.txt"), "1\n2\n").unwrap();
    std::fs::write(d.join("b.txt"), "3\n").unwrap();
    std::fs::write(d.join("prog.awk"), "{ print FILENAME, FNR, NR, $0 x }\n").unwrap();
    let (c, o, e) = run_in(&d, &["-f", "prog.awk", "a.txt", "x=!", "b.txt"], "");
    assert_eq!((c, e.as_str()), (0, ""));
    assert_eq!(o, "a.txt 1 1 1\na.txt 2 2 2\nb.txt 1 3 3!\n");
    // stdin via "-"
    let (_, o, _) = run_in(&d, &["{print FILENAME \":\" $0}", "-"], "in\n");
    assert_eq!(o, "-:in\n");
    // missing file: warning, continue, exit 2
    let (c, o, e) = run_in(&d, &["{print}", "nope.txt", "b.txt"], "");
    assert_eq!(c, 2);
    assert_eq!(o, "3\n");
    assert!(e.contains("nope.txt"));
    // nextfile
    let (_, o, _) = run_in(&d, &["FNR==1{print FILENAME; nextfile}", "a.txt", "b.txt"], "");
    assert_eq!(o, "a.txt\nb.txt\n");
    // ARGV manipulation
    let (_, o, _) = run_in(&d, &["BEGIN{ARGV[1]=\"b.txt\"} {print}", "a.txt"], "");
    assert_eq!(o, "3\n");
    let (_, o, _) = run_in(&d, &["BEGIN{for(i=0;i<ARGC;i++) print i, ARGV[i]}", "p", "q"], "");
    assert_eq!(o, "0 awk\n1 p\n2 q\n");
    // output redirection
    let (c, _, e) = run_in(&d, &["BEGIN{print \"x\" > \"o.txt\"; print \"y\" > \"o.txt\"; print \"z\" >> \"p.txt\"; close(\"o.txt\"); print \"w\" >> \"o.txt\"}"], "");
    assert_eq!((c, e.as_str()), (0, ""));
    assert_eq!(std::fs::read_to_string(d.join("o.txt")).unwrap(), "x\ny\nw\n");
    assert_eq!(std::fs::read_to_string(d.join("p.txt")).unwrap(), "z\n");
    // getline from file, all forms
    let prog = r#"BEGIN {
        while ((getline line < "a.txt") > 0) n++
        print n, NR, line
        close("a.txt")
        getline < "a.txt"; print $0, NF, NR
        print (getline x < "nonexistent")
    }"#;
    let (_, o, _) = run_in(&d, &[prog], "");
    assert_eq!(o, "2 0 2\n1 1 0\n-1\n");
    // plain getline / getline var advance NR
    let (_, o, _) = run_in(&d, &["NR==1{getline; print \"a\", $0, NR; getline v; print \"b\", v, NR, $0}", "a.txt", "b.txt"], "");
    assert_eq!(o, "a 2 2\nb 3 3 2\n");
    let (_, o, _) = run_in(&d, &["BEGIN { while ((getline l) > 0) s = s l; print s }", "a.txt", "b.txt"], "");
    assert_eq!(o, "123\n");
    // print to /dev/stderr
    let (_, o, e) = run_in(&d, &["BEGIN{print \"err\" > \"/dev/stderr\"; print \"out\" > \"/dev/stdout\"}"], "");
    assert_eq!((o.as_str(), e.as_str()), ("out\n", "err\n"));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn pipes_and_system() {
    assert_eq!(awk(&["BEGIN{print \"b\" | \"sort\"; print \"a\" | \"sort\"; r = close(\"sort\"); print \"r=\" r}"], ""), "a\nb\nr=3\n");
    assert_eq!(awk(&["BEGIN{printf \"1\\n\"; system(\"echo 2\"); print 3}"], ""), "1\n2\n3\n");
    assert_eq!(awk(&["BEGIN{print system(\"exit 3\")}"], ""), "3\n");
    assert_eq!(awk(&["BEGIN{ \"lines a b c\" | getline x; print x, NR; \"lines a b c\" | getline; print $0, NR }"], ""), "a 1\nb 2\n");
    assert_eq!(awk(&["BEGIN{ while ((\"lines 1 2 3\" | getline v) > 0) s += v; print s }"], ""), "6\n");
    assert_eq!(awk(&["{print | \"cat\"} END{close(\"cat\"); print \"done\"}"], "x\ny\n"), "x\ny\ndone\n");
}

#[test]
fn printf_formats() {
    let p = |prog: &str, e: &str| t(&format!("BEGIN {{ {prog} }}"), "", e);
    p(r#"printf "%d|%5d|%-5d|%05d\n", 42, 42, 42, 42"#, "42|   42|42   |00042\n");
    p(r#"printf "%i %d %d\n", 3.99, -3.99, "12abc""#, "3 -3 12\n");
    p(r#"printf "%x %X %o %u %#x %#o\n", 255, 255, 8, 7, 255, 8"#, "ff FF 10 7 0xff 010\n");
    p(r#"printf "%e %E\n", 1234.5678, 0.000123"#, "1.234568e+03 1.230000E-04\n");
    p(r#"printf "%f %.2f %10.3f %-10.1f|\n", 3.14159, 2.5, 3.14159, 2.25"#, "3.141590 2.50      3.142 2.2       |\n");
    p(r#"printf "%g %g %g %g %G\n", 100000, 1000000, 0.0001, 0.00001, 1e-10"#, "100000 1e+06 0.0001 1e-05 1E-10\n");
    p(r#"printf "%.3g %#g %g\n", 3.14159, 1.5, 0"#, "3.14 1.50000 0\n");
    p(r#"printf "%c%c%c\n", 65, "BCD", 256"#, "ABĀ\n");
    p(r#"printf "%s|%10s|%-10s|%.2s\n", "abc", "abc", "abc", "abc""#, "abc|       abc|abc       |ab\n");
    p(r#"printf "%*d|%-*d|%.*f\n", 5, 1, 4, 2, 2, 3.14159"#, "    1|2   |3.14\n");
    p(r#"printf "%+d % d %+.1e\n", 5, 5, 12345"#, "+5  5 +1.2e+04\n");
    p(r#"printf "%d %d\n", 2^53, -2^62"#, "9007199254740992 -4611686018427387904\n");
    p(r#"printf "%d\n", 1e20"#, "100000000000000000000\n");
    p(r#"printf "%5.1s|%%|%5%|\n", "xyz""#, "    x|%|%|\n");
    p(r#"printf "%s %s %s\n", 1e6, 0.1, 123456789012"#, "1000000 0.1 123456789012\n");
    p(r#"printf "%.0f %.0f %.0f\n", 0.5, 1.5, 2.5"#, "0 2 2\n");
    p(r#"x = sprintf("%03d-%s", 7, "z"); print x"#, "007-z\n");
    p(r#"printf "%d %s\n", "0x1A", "x""#, "0 x\n");
    p(r#"printf "%5s|%-4s|\n", "é", "ñ""#, "    é|ñ   |\n");
    p(r#"printf "%c", ""; print "|""#, "\0|\n");
}

#[test]
fn number_output() {
    let p = |prog: &str, e: &str| t(&format!("BEGIN {{ {prog} }}"), "", e);
    p("print 1/3", "0.333333\n");
    p("print 100/2, 1e6, 1e16, 2^31", "50 1000000 10000000000000000 2147483648\n");
    p("print 0.1 + 0.2", "0.3\n");
    p("OFMT = \"%.2f\"; print 3.14159, 2", "3.14 2\n");
    p("CONVFMT = \"%.2f\"; x = 3.14159 \"\"; print x", "3.14\n");
    p("x = 0.1; a[x] = 1; for (k in a) print k", "0.1\n");
    p("print -0 \"\", 1e300*1e300, -1e300*1e300", "0 +inf -inf\n");
    p("print log(-1) \"\" ~ /nan/", "1\n");
    p("print 1e-5, 123456789, 1234567.5", "1e-05 123456789 1.23457e+06\n");
    p("print 017, 1e3, .5, 5.", "15 1000 0.5 5\n");
    p("print 2**10, 2^3^2, -2^2", "1024 512 -4\n");
    p("print 7 % 3, -7 % 3, 7.5 % 2", "1 -1 1.5\n");
    p("print int(3.9), int(-3.9), int(\"4x\")", "3 -3 4\n");
}

#[test]
fn comparisons_and_strnum() {
    t("{ print ($1 < $2) }", "10 9\n", "0\n");
    t("{ print ($1 < $2) }", "abc abd\n", "1\n");
    t("{ print ($1 == 1) }", "1.0\n", "1\n");
    t("{ print ($1 == \"1\") }", "1.0\n", "0\n");
    t("{ x = $1; print (x == 1) }", " 1 \n", "1\n");
    t("{ print ($1 == 0) }", "0x0\n", "0\n");
    t("{ print ($2 == 0), ($2 == \"\"), ($2 < 1), $2 + 0 }", "a\n", "0 1 1 0\n");
    t("BEGIN { print (\"10\" < \"9\"), (10 < 9), (\"a\" < 1) }", "", "1 0 0\n");
    t("BEGIN { x; print (x == 0), (x == \"\"), length(x) }", "", "1 1 0\n");
    t("BEGIN { print (2 < 10), (\"2\" < \"10\") }", "", "1 0\n");
    t("{ print ($1 > 5) }", "1e1\n", "1\n");
    t("{ print ($1 < 2) }", "+1\n", "1\n");
    t("{ print $1 == $2 }", "1 1.0\n", "1\n");
    t("{ print $1 == $2 }", "a A\n", "0\n");
    t("BEGIN { a[\"x\"]; print (\"x\" in a), (\"y\" in a), length(a) }", "", "1 0 1\n");
    t("BEGIN { if (!(3 in a)) print \"no\"; if (a[3] == \"\") print length(a) }", "", "no\n1\n");
    assert_eq!(awk(&["-v", "x=010", "BEGIN { print (x == 10), x }"], ""), "1 010\n");
    t("BEGIN { split(\"3 20 100\", a); print (a[1] < a[2]), (a[2] < a[3]) }", "", "1 1\n");
    t("BEGIN { print 1==1.0, \"a\" != \"a\", 2 >= 2, (\"b\" > \"a\") }", "", "1 0 1 1\n");
    t("BEGIN { x = \"3.0\"; y = 3; print (x == y) }", "", "0\n");
    t("{ print ($1 != $1 + 0) }", "nan\n", "1\n");
}

#[test]
fn fields() {
    t("{ $5 = \"e\"; print; print NF }", "a b c\n", "a b c  e\n5\n");
    t("{ NF = 2; print; print NF }", "a b c d\n", "a b\n2\n");
    t("{ NF = 4; $0 = $0; print NF; print }", "a b\n", "2\na b  \n");
    t("BEGIN { OFS = \"-\" } { $1 = $1; print; NF = 5; print }", "a b c\n", "a-b-c\na-b-c--\n");
    t("{ $0 = \"x y z\"; print NF, $2 }", "a\n", "3 y\n");
    t("{ $(NF+2) = \"q\"; print NF \":\" $0 }", "a b\n", "4:a b  q\n");
    t("{ print $(1+1) }", "a b c\n", "b\n");
    t("{ i = 1; print $i++; print i, $1 }", "a b\n", "0\n1 1\n");
    t("{ $2 = $2 * 2; print }", "a 3 c\n", "a 6 c\n");
    t("{ $3 += 1; print }", "1 2\n", "1 2 1\n");
    t("{ print $10 \"|\" }", "a\n", "|\n");
    t("{ sub(/b/, \"B\", $2); print; print $0 ~ /B/ }", "a b c\n", "a B c\n1\n");
    t("BEGIN { FS = \",\" } { print $2 }", "a,b,c\n", "b\n");
    t("BEGIN { FS = \",\" } { print NF }", "a,,c,\n", "4\n");
    t("BEGIN { FS = \"[0-9]+\" } { print $1 \"|\" $2 \"|\" $3 }", "ab12cd345ef\n", "ab|cd|ef\n");
    t("BEGIN { FS = \"\\\\|\" } { print $2 }", "a|b|c\n", "b\n");
    t("BEGIN { FS = \"|\" } { print $3 }", "a|b|c\n", "c\n");
    t("BEGIN { FS = \"\\t\" } { print $2 }", "a b\tc d\n", "c d\n");
    t("BEGIN { FS = \"\" } { print $1, $3, NF }", "abc\n", "a c 3\n");
    t("BEGIN { FS = \" +\" } { print $1 \"|\" $2 }", " a b\n", "|a\n");
    t("BEGIN { FS = \"[ ]\" } { print NF }", "a  b\n", "3\n");
    t("{ FS = \":\"; print $1 }", "a:b c\nd:e f\n", "a:b\nd\n");
    t("BEGIN { FS = \"ab\" } { print $2 }", "1ab2ab3\n", "2\n");
    t("{ print; $0 = \"new\"; print $1 }", "old line\n", "old line\nnew\n");
    t("{ $3 = \"\"; print NF }", "a b c\n", "3\n");
    t("{ print NF; NF++; print NF; $NF = \"z\"; print }", "a\n", "1\n2\na z\n");
}

#[test]
fn records() {
    t("BEGIN { RS = \"\" } { print NR \": \" $1 \"/\" $NF \"/\" NF }", "\n\na b\nc\n\n\n\nd e\n\n", "1: a/c/3\n2: d/e/2\n");
    t("BEGIN { RS = \"\"; FS = \":\" } { print $1 \"|\" $2 \"|\" $3 }", "a:b\nc:d\n\ne\n", "a|b|c\ne||\n");
    t("BEGIN { RS = \";\" } { print NR, $0 }", "a;b;c", "1 a\n2 b\n3 c\n");
    t("BEGIN { RS = \";\" } END { print NR }", "a;b;\n", "3\n");
    t("BEGIN { RS = \"[0-9]+\" } { print $0 \"<\" RT \">\" }", "a12b3c", "a<12>\nb<3>\nc<>\n");
    t("BEGIN { RS = \"\\n\\n+\" } { print NR \":\" $0 }", "a\nb\n\n\nc\n", "1:a\nb\n2:c\n\n");
    t("{ print NR \":\" $0 }", "no newline at end", "1:no newline at end\n");
    t("END { print NR }", "", "0\n");
    t("{ print length() }", "\n\nabc\n", "0\n0\n3\n");
    t("BEGIN { RS = \"x\" } { print \"[\" $0 \"]\" }", "1x2xx3", "[1]\n[2]\n[]\n[3]\n");
    t("{ print }", "crlf\r\n", "crlf\r\n");
    t("BEGIN { ORS = \"|\" } { print } END { printf \"\\n\" }", "a\nb\n", "a|b|\n");
    t("BEGIN { OFS = \":\" } { print $1, $2 }", "a b\n", "a:b\n");
    t("BEGIN { RS = \"\" } { n = split($0, a, \"\\n\"); print n }", "l1\nl2\nl3\n", "3\n");
}

#[test]
fn big_input() {
    let mut s = String::new();
    for i in 0..50000 {
        s.push_str(&format!("{i} {} word{}\n", i * 2, i % 7));
    }
    t("{ s += $2 } END { print s, NR }", &s, "2499950000 50000\n");
    t("/word3/ { n++ } END { print n }", &s, "7143\n");
    t("{ c[$3]++ } END { print c[\"word0\"], length(c) }", &s, "7143 7\n");
    let long = "x".repeat(300000);
    t("{ print length($0) }", &format!("{long}\nab\n"), "300000\n2\n");
}

#[test]
fn control_flow() {
    t("BEGIN { for (i = 0; i < 5; i++) { if (i == 1) continue; if (i == 4) break; s = s i } print s }", "", "023\n");
    t("BEGIN { i = 0; while (i < 3) i++; print i }", "", "3\n");
    t("BEGIN { i = 0; do { i++ } while (i < 0); print i }", "", "1\n");
    t("BEGIN { do i += 2; while (i < 7); print i }", "", "8\n");
    t("{ if ($1 > 1) print \"big\"; else print \"small\" }", "1\n2\n", "small\nbig\n");
    t("{ if ($1 > 1)\n print \"big\"\n else\n print \"small\" }", "1\n2\n", "small\nbig\n");
    t("NR == 1 { next } { print }", "a\nb\nc\n", "b\nc\n");
    t("{ print; exit } END { print \"end\" }", "a\nb\n", "a\nend\n");
    let (c, o, _) = run(&["BEGIN { exit 3 } END { print \"end\" }"], "");
    assert_eq!((c, o.as_str()), (3, "end\n"));
    let (c, o, _) = run(&["{ exit 4 } END { print \"e\"; exit }"], "x\n");
    assert_eq!((c, o.as_str()), (4, "e\n"));
    let (c, _, _) = run(&["END { exit 1 + 1 }"], "");
    assert_eq!(c, 2);
    t("BEGIN { while (1) { if (++n >= 10) break }; print n }", "", "10\n");
    t("BEGIN { for (;;) { if (++n > 3) break }; print n }", "", "4\n");
    t("BEGIN { x = 1; x = x == 1 ? \"one\" : \"other\"; print x }", "", "one\n");
    t("BEGIN { print 1 ? 2 ? \"a\" : \"b\" : \"c\" }", "", "a\n");
    t("BEGIN { if (0) ; else print \"else\" }", "", "else\n");
    t("BEGIN {\n  a = 1 ;\n  b = 2\n  print a +\\\n b\n}", "", "3\n");
    t("BEGIN { x = 1 &&\n 0; y = 0 ||\n 1; print x, y }", "", "0 1\n");
    t("# comment\nBEGIN { print \"c\" } # trailing\n", "", "c\n");
    t("BEGIN { print 1; print 2 } ; BEGIN { print 3 }", "", "1\n2\n3\n");
    t("function f(x) { if (x) next; return 1 } { f($1 == \"skip\"); print }", "a\nskip\nb\n", "a\nb\n");
    t("BEGIN { n = 0; for (i in a) n++; print n }", "", "0\n");
    t("BEGIN { a[1]; a[2]; a[3]; for (k in a) { delete a[k] }; print length(a) }", "", "0\n");
}

#[test]
fn arrays() {
    t("BEGIN { a[\"x\"] = 1; a[\"y\"] = 2; delete a[\"x\"]; for (k in a) print k, a[k] }", "", "y 2\n");
    t("BEGIN { a[1,2] = 3; for (k in a) { split(k, p, SUBSEP); print p[1], p[2], a[k] }; print ((1,2) in a), ((2,1) in a) }", "", "1 2 3\n1 0\n");
    t("BEGIN { a[1]; delete a; print length(a) }", "", "0\n");
    t("{ c[$1]++ } END { for (w in c) print w, c[w] }", "b\na\nb\n", "b 2\na 1\n");
    t("BEGIN { a[01] = \"x\"; print a[1], a[\"01\"] \"|\" }", "", "x |\n");
    t("BEGIN { n = split(\"a:b:c\", arr, \":\"); print n, arr[1] arr[3] }", "", "3 ac\n");
    t("BEGIN { n = split(\"  a  b  \", arr); print n, \"[\" arr[1] \"]\" }", "", "2 [a]\n");
    t("BEGIN { n = split(\"a1b22c\", arr, /[0-9]+/); print n, arr[2], arr[3] }", "", "3 b c\n");
    t("BEGIN { n = split(\"\", arr); print n, length(arr) }", "", "0 0\n");
    t("BEGIN { n = split(\"a b\", arr, \"\"); print n }", "", "3\n");
    t("BEGIN { n = split(\"x,y\", arr, \",\", seps); print n, seps[1] }", "", "2 ,\n");
    t("BEGIN { a[3]=\"c\"; a[1]=\"a\"; a[2]=\"b\"; n = asort(a, b); print n, b[1] b[2] b[3] }", "", "3 abc\n");
    t("BEGIN { a[\"z\"]; a[\"x\"]; a[\"y\"]; n = asorti(a, b); print n, b[1] b[2] b[3] }", "", "3 xyz\n");
    t("BEGIN { a[1]=10; a[2]=9; a[3]=100; asort(a); print a[1], a[2], a[3] }", "", "9 10 100\n");
    t("BEGIN { PROCINFO[\"sorted_in\"] = \"@ind_num_asc\"; a[10]; a[9]; a[100]; for (k in a) printf \"%s \", k; print \"\" }", "", "9 10 100 \n");
    t("BEGIN { PROCINFO[\"sorted_in\"] = \"@ind_str_desc\"; a[\"a\"]; a[\"c\"]; a[\"b\"]; for (k in a) printf \"%s\", k; print \"\" }", "", "cba\n");
    t("BEGIN { a[\"k\"] = 5; a[\"k\"] += 2; a[\"k\"]++; print a[\"k\"] }", "", "8\n");
    t("BEGIN { SUBSEP = \":\"; a[\"x\", \"y\"] = 1; for (k in a) print k }", "", "x:y\n");
    t("BEGIN { for (i = 0; i < 1000; i++) a[i] = i; for (i = 0; i < 990; i++) delete a[i]; s = 0; for (k in a) s += a[k]; print length(a), s }", "", "10 9945\n");
}

#[test]
fn functions() {
    t("function fact(n) { return n <= 1 ? 1 : n * fact(n - 1) } BEGIN { print fact(10) }", "", "3628800\n");
    t("function fib(n) { return n < 2 ? n : fib(n-1) + fib(n-2) } BEGIN { print fib(20) }", "", "6765\n");
    t("function fill(arr, n,   i) { for (i = 1; i <= n; i++) arr[i] = i * i } BEGIN { fill(sq, 4); print sq[3], length(sq) }", "", "9 4\n");
    t("function f(x) { x = 5 } BEGIN { y = 1; f(y); print y }", "", "1\n");
    t("function f(a, b) { return a \"-\" b \"-\" length(b) } BEGIN { print f(1) }", "", "1--0\n");
    t("function g(a) { a[\"k\"] = 1 } function f(a) { g(a) } BEGIN { f(arr); print arr[\"k\"] }", "", "1\n");
    t("function f(  loc) { loc[1] = 1; return length(loc) } BEGIN { print f(), f() }", "", "1 1\n");
    t("function max(a, b) { return a > b ? a : b }\n{ m = max(m, $1) } END { print m }", "3\n10\n7\n", "10\n");
    t("function noret() { } BEGIN { x = noret(); print \"[\" x \"]\", length(x) }", "", "[] 0\n");
    t("function r(n) { if (n > 0) { s = s n; r(n - 1) } } BEGIN { r(5); print s }", "", "54321\n");
    t("func f(x) { return x * 2 } BEGIN { print f(21) }", "", "42\n");
    t("function f(a) { split(\"p q\", a) } BEGIN { f(x); print x[2] }", "", "q\n");
    t("function cnt(a,  k, n) { for (k in a) n++; return n } BEGIN { z[1]; z[2]; print cnt(z) }", "", "2\n");
    t("function d(n) { return n ? d(n - 1) + 1 : 0 } BEGIN { print d(200) }", "", "200\n");
    let (c, _, e) = run(&["function f(x) { return } BEGIN { f(1, 2) }"], "");
    assert_eq!(c, 2);
    assert!(e.contains("more arguments"), "{e}");
    let (c, _, e) = run(&["BEGIN { undefined_fn(1) }"], "");
    assert_eq!(c, 2);
    assert!(e.contains("never defined"), "{e}");
}

#[test]
fn deep_recursion_is_an_error_not_a_crash() {
    let (c, _, e) = run(&["function f(n) { return f(n + 1) } BEGIN { f(1) }"], "");
    assert_eq!(c, 2);
    assert!(e.contains("too deep"), "{e}");
}

#[test]
fn strings() {
    let p = |prog: &str, e: &str| t(&format!("BEGIN {{ {prog} }}"), "", e);
    p("print substr(\"hello\", 2, 3)", "ell\n");
    p("print substr(\"hello\", 0, 2) \"|\" substr(\"hello\", -1, 3) \"|\" substr(\"hello\", 4)", "he|hel|lo\n");
    p("print substr(\"hello\", 1.5) \"|\" substr(\"hello\", 2, 1.5) \"|\" substr(\"hello\", 10) \"|\" substr(\"hello\", 1.9, 1) \"|\" substr(\"abc\", -1e10, 1e10 + 2)", "hello|e||h|abc\n");
    p("print substr(\"hello\", 3, -1) \"|\" substr(\"hello\", 3, 100)", "|llo\n");
    p("print substr(\"héllo\", 2, 2)", "él\n");
    p("print index(\"hello\", \"ll\"), index(\"hello\", \"z\"), index(\"héllo\", \"l\")", "3 0 3\n");
    p("print length(\"abc\"), length(12345), length()", "3 5 0\n");
    p("print toupper(\"abc\"), tolower(\"ÀBC\")", "ABC àbc\n");
    p("s = \"aaa\"; n = gsub(/a/, \"b\", s); print n, s", "3 bbb\n");
    p("s = \"hello\"; gsub(/l/, \"[&]\", s); print s", "he[l][l]o\n");
    p("s = \"hello\"; gsub(/l/, \"\\\\&\", s); print s", "he&&o\n");
    p("s = \"a.b.c\"; gsub(\".\", \"-\", s); print s", "-----\n");
    p("s = \"a.b.c\"; gsub(/\\./, \"-\", s); print s", "a-b-c\n");
    p("s = \"abc\"; gsub(/x*/, \"-\", s); print s", "-a-b-c-\n");
    p("s = \"abc\"; gsub(/b*/, \"-\", s); print s", "-a-c-\n");
    p("s = \"aaa\"; sub(/a/, \"b\", s); print s", "baa\n");
    p("s = \"foo bar\"; sub(/^/, \">\", s); gsub(/$/, \"<\", s); print s", ">foo bar<\n");
    p("s = \"path/to/x\"; gsub(\"/\", \"\\\\\", s); print s", "path\\to\\x\n");
    p("s = \"x\"; gsub(/x/, \"a\\\\\\\\b\", s); print s", "a\\b\n");
    p("print gensub(/(a)(b)/, \"\\\\2\\\\1\", \"g\", \"abab\")", "baba\n");
    p("print gensub(/o/, \"0\", 2, \"foo boo\")", "fo0 boo\n");
    p("x = \"keep\"; y = gensub(/e/, \"E\", \"g\", x); print x, y", "keep kEEp\n");
    p("print match(\"foobar\", /o+/), RSTART, RLENGTH", "2 2 2\n");
    p("print match(\"foobar\", /z/), RSTART, RLENGTH", "0 0 -1\n");
    p("match(\"key=val\", /([a-z]+)=([a-z]+)/, m); print m[1], m[2], m[0], m[2, \"start\"]", "key val key=val 5\n");
    p("print match(\"héllo\", /l+/), RLENGTH", "3 2\n");
    p("print \"a\" \"b\" 1 + 2 \"c\"", "ab3c\n");
    p("print \"x\" -1, -12 \" \" -24", "-1 -12-24\n");
    p("x = \"A\"; x = x x x; print x", "AAA\n");
    p("print 1 \" \" 2, 3 4", "1 2 34\n");
    p("print length(\"a\" \"bc\")", "3\n");
    p("print \"a\\tb\\\\c\\\"d\\/e\\101\"", "a\tb\\c\"d/eA\n");
    p("print \"x\\qy\"", "x\\qy\n");
    p("print strtonum(\"0x1F\"), strtonum(\"017\"), strtonum(\"12\")", "31 15 12\n");
    p("print and(12, 10), or(12, 10), xor(12, 10), lshift(1, 4), rshift(32, 2)", "8 14 6 16 8\n");
    p("print sprintf(\"%s\", 0.1 + 0.2) == \"0.3\"", "1\n");
    p("s = \"ab\"; s = s s; s = s s; print s", "abababab\n");
}

#[test]
fn sub_targets() {
    t("{ gsub(/o/, \"0\"); print; print $2 }", "foo boo\n", "f00 b00\nb00\n");
    t("{ n = gsub(/o/, \"0\", $2); print n, $0 }", "foo boo\n", "2 foo b00\n");
    t("BEGIN { a[\"k\"] = \"xx\"; gsub(/x/, \"y\", a[\"k\"]); print a[\"k\"] }", "", "yy\n");
    t("{ sub(/[0-9]+/, \"<&>\"); print }", "abc123def\n", "abc<123>def\n");
    t("{ $0 = tolower($0); gsub(/[^a-z]/, \"\"); print }", "He,LLo!\n", "hello\n");
    t("BEGIN { x = 5; gsub(/5/, \"6\", x); print x + 1 }", "", "7\n");
}

#[test]
fn regex_features() {
    t("/^a.c$/", "abc\nabcd\naxc\n", "abc\naxc\n");
    t("/a|b/ { n++ } END { print n }", "a\nc\nb\n", "2\n");
    t("$0 ~ \"^[0-9]+$\"", "12\nx1\n", "12\n");
    t("{ print ($1 ~ /^[[:digit:]]+$/) }", "123\n12a\n", "1\n0\n");
    t("/a\\/b/", "a/b\nab\n", "a/b\n");
    t("/[/]/", "a/b\nab\n", "a/b\n");
    t("/x{2}/", "x\nxx\n", "xx\n");
    t("/{/", "a{b\nab\n", "a{b\n");
    t("/[\\]]/", "a]b\nab\n", "a]b\n");
    t("/[a\\-z]/", "-\nb\n", "-\n");
    t("/\\$/", "a$\nb\n", "a$\n");
    t("/\\./", "a.b\nab\n", "a.b\n");
    t("/a+b?c*/ { print \"m\" }", "aa\n", "m\n");
    t("/\\t/", "a\tb\nab\n", "a\tb\n");
    t("/(ab)+$/", "xabab\nxaba\n", "xabab\n");
    t("{ re = \"b+\"; if ($0 ~ re) print }", "abbc\nac\n", "abbc\n");
    t("$1 !~ /^#/", "#c\nx\n", "x\n");
    t("BEGIN { IGNORECASE = 1 } /abc/", "ABC\nxyz\n", "ABC\n");
    t("BEGIN { if (\"aXb\" ~ /x/) print \"y\"; else print \"n\" }", "", "n\n");
    t("{ print match($0, /[[:upper:]][[:lower:]]+/), RLENGTH }", "abc Hello\n", "5 5\n");
    t("{ print /x/ + /y/ }", "xy\n", "2\n");
    t("/\\<is\\>/", "this\nis it\n", "is it\n");
    t("/\\y(is)\\y/", "this\nis it\n", "is it\n");
    t("/^$/ { n++ } END { print n+0 }", "a\n\nb\n\n", "2\n");
    t("/\\101/", "A\nB\n", "A\n");
    t("/a.c/", "aéc\n", "aéc\n");
    let (c, _, e) = run(&["/a(/"], "");
    assert_eq!(c, 2);
    assert!(e.contains("line 1"), "{e}");
}

#[test]
fn uninitialized_and_edge() {
    t("BEGIN { print x + 0, \"[\" x \"]\", length(x), !x }", "", "0 [] 0 1\n");
    t("BEGIN { if (x == 0 && x == \"\") print \"both\" }", "", "both\n");
    t("BEGIN { x++; print x; y += 2.5; print y }", "", "1\n2.5\n");
    t("BEGIN { print length(arr) }", "", "0\n");
    t("BEGIN { print substr(\"abc\", 2) substr(\"\", 1, 1) }", "", "bc\n");
    t("BEGIN { a = \"10\"; b = 9; print (a > b) }", "", "0\n");
    t("BEGIN { print (1e400 > 1) }", "", "1\n");
    t("BEGIN { printf \"%s %s\\n\", \"only\" }", "", "only \n");
    t("BEGIN { print -\"3\" , +\"4x\" }", "", "-3 4\n");
    t("BEGIN { print !\"\", !\"a\", !0, !\"0\" }", "", "1 0 1 0\n");
    t("{ print !$1 }", "0\n0.0\na\n", "1\n1\n0\n");
    t("BEGIN { n = split(\"1 2 3\", a); print a[1] + a[2] + a[3] }", "", "6\n");
    t("BEGIN { x[1] = 1; print (1 in x) ? \"yes\" : \"no\" }", "", "yes\n");
    t("BEGIN { printf(\"%d %d\\n\", 1, 2) }", "", "1 2\n");
    t("BEGIN { print(1)(2) }", "", "12\n");
    t("BEGIN { print (1)(2) }", "", "12\n");
    t("BEGIN { print (1, 2) }", "", "1 2\n");
    t("BEGIN { print (1 > 2) ? \"a\" : \"b\" }", "", "b\n");
    t("BEGIN { x = \"a\"; x = x \"b\" (1 < 2); print x }", "", "ab1\n");
    t("BEGIN { $0 = \"a b c\"; print NF, $2 }", "", "3 b\n");
    t("BEGIN { getline; print \"got\", $0 }", "line1\nline2\n", "got line1\n");
    t("BEGIN { getline x; print x, NR }", "first\n", "first 1\n");
    t("BEGIN { while ((getline line) > 0) n++; print n }", "a\nb\nc\n", "3\n");
    t("BEGIN { print length }", "", "0\n");
    t("{ print length }", "abcd\n", "4\n");
    t("BEGIN { print substr(\"hello\", 2, 0) \"|\" }", "", "|\n");
    t("BEGIN { print index(\"abc\", \"\") }", "", "1\n");
    t("BEGIN { a = 1; a += a += 2; print a }", "", "6\n");
    t("BEGIN { print 10 % 0.3 < 0.11 }", "", "1\n");
    t("BEGIN{x=\"\";if(x)print \"t\";else print \"f\"}", "", "f\n");
    t("BEGIN { print 1,\n 2 }", "", "1 2\n");
    t("BEGIN { RLENGTH = 5; print RSTART, RLENGTH }", "", "0 5\n");
}

#[test]
fn errors() {
    let (c, _, e) = run(&["BEGIN { print 1/0 }"], "");
    assert_eq!(c, 2);
    assert!(e.contains("division by zero"), "{e}");
    let (c, _, e) = run(&["BEGIN { x = 1; x[1] = 2 }"], "");
    assert_eq!(c, 2);
    assert!(e.contains("scalar"), "{e}");
    let (c, _, e) = run(&["BEGIN { print \"unterminated }"], "");
    assert_eq!(c, 2);
    assert!(e.contains("line 1"), "{e}");
    let (c, _, e) = run(&["{ print $(-1) }"], "a\n");
    assert_eq!(c, 2);
    assert!(e.contains("field"), "{e}");
    let (c, _, e) = run(&["BEGIN { if (1) }"], "");
    assert_eq!(c, 2, "{e}");
    let (c, _, _) = run(&["BEGIN { getline < \"/nonexistent/x\"; print \"ok\" }"], "");
    assert_eq!(c, 0);
    let (c, _, e) = run(&["BEGIN { print > \"/nonexistent/dir/file\" }"], "");
    assert_eq!(c, 2);
    assert!(e.contains("redirect"), "{e}");
    let (c, _, _) = run(&["BEGIN { next }"], "");
    assert_eq!(c, 2);
    let (c, _, _) = run(&["BEGIN { break }"], "");
    assert_eq!(c, 2);
    let (c, _, _) = run(&["{ print }}"], "");
    assert_eq!(c, 2);
}

#[test]
fn environ_and_time() {
    t("BEGIN { print ENVIRON[\"HOME\"] }", "", "/home/test\n");
    t("BEGIN { print strftime(\"%Y-%m-%d %H:%M:%S %j %a %b\", 0) }", "", "1970-01-01 00:00:00 001 Thu Jan\n");
    t("BEGIN { print strftime(\"%F %T\", 1700000000, 1) }", "", "2023-11-14 22:13:20\n");
    t("BEGIN { print mktime(\"2023 11 14 22 13 20\") }", "", "1700000000\n");
    t("BEGIN { print strftime(\"%V %G %U %W %u %w\", mktime(\"2021 01 03 12 00 00\")) }", "", "53 2020 01 00 7 0\n");
    t("BEGIN { t = systime(); print (t > 1600000000) }", "", "1\n");
    t("BEGIN { srand(1); a = rand(); srand(1); b = rand(); print (a == b), (a >= 0 && a < 1), srand(5) }", "", "1 1 1\n");
}

#[test]
fn classic_programs() {
    // word frequency
    let text = "the quick brown fox\nthe lazy dog\nThe end\n";
    let prog = "{ for (i = 1; i <= NF; i++) c[tolower($i)]++ } END { for (w in c) if (c[w] > 1) print w, c[w] }";
    t(prog, text, "the 3\n");
    // column sums
    t("{ for (i = 1; i <= NF; i++) s[i] += $i } END { for (i = 1; i <= 3; i++) printf \"%d%s\", s[i], (i < 3 ? \" \" : \"\\n\") }", "1 2 3\n4 5 6\n", "5 7 9\n");
    // reverse fields
    t("{ for (i = NF; i > 0; i--) printf \"%s%s\", $i, (i > 1 ? OFS : ORS) }", "a b c\n", "c b a\n");
    // dedupe
    t("!seen[$0]++", "a\nb\na\nc\nb\n", "a\nb\nc\n");
    // transpose
    t(
        "{ for (i = 1; i <= NF; i++) m[NR, i] = $i; if (NF > n) n = NF } END { for (i = 1; i <= n; i++) { s = \"\"; for (j = 1; j <= NR; j++) s = s (j > 1 ? \" \" : \"\") m[j, i]; print s } }",
        "1 2\n3 4\n",
        "1 3\n2 4\n",
    );
    // config.status-like substitution
    let prog = r#"BEGIN { S["prefix"] = "/usr/local"; S["CC"] = "gcc" }
{
  line = $0
  while (match(line, /@[A-Za-z_]+@/)) {
    key = substr(line, RSTART + 1, RLENGTH - 2)
    line = substr(line, 1, RSTART - 1) S[key] substr(line, RSTART + RLENGTH)
  }
  print line
}"#;
    t(prog, "CC = @CC@\nprefix = @prefix@/bin\n", "CC = gcc\nprefix = /usr/local/bin\n");
    // autoconf's AC_CONFIG_FILES style with FS/ARGV tricks
    let prog = r##"BEGIN { FS = "\a" }
/^[\t ]*#[\t ]*(define|undef)[\t ]+[_abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ][_abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0-9]*([\t (]|$)/ {
  line = $ 0
  split(line, arg, " ")
  if (arg[1] == "#") { defundef = arg[2]; mac1 = arg[3] } else { defundef = substr(arg[1], 2); mac1 = arg[2] }
  print "/* " defundef " " mac1 " */"
  next
}
{ print }"##;
    t(prog, "#undef HAVE_X\nint x;\n# define Y 1\n", "/* undef HAVE_X */\nint x;\n/* define Y */\n");
    // libtool-ish: sed-like line filtering with sub and multiple patterns
    t("/^#/ { next } /^$/ { next } { sub(/[ \\t]+$/, \"\"); print }", "# c\n\nkeep  \n", "keep\n");
    // printf table
    t("{ printf \"%-6s|%6.2f\\n\", $1, $2 }", "ab 3.14159\nc 10\n", "ab    |  3.14\nc     | 10.00\n");
}

#[test]
fn concurrency() {
    let hs: Vec<_> = (0..8)
        .map(|i| {
            std::thread::spawn(move || {
                let input: String = (0..2000).map(|k| format!("{k} {i}\n")).collect();
                let out = awk(&["{ s += $1 * $2 } END { print s }"], &input);
                assert_eq!(out, format!("{}\n", 1999 * 2000 / 2 * i));
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
}

#[test]
fn autoconf_subs_awk() {
    let prog = r##"BEGIN {
S["LTLIBOBJS"]=""
S["prefix"]="/usr/local"
S["CC"]="gcc -O2"
  for (key in S) S_is_set[key] = 1
  FS = "\a"

}
{
  line = $ 0
  nfields = split(line, field, "@")
  substed = 0
  len = length(field[1])
  for (i = 2; i < nfields; i++) {
    key = field[i]
    keylen = length(key)
    if (S_is_set[key]) {
      value = S[key]
      line = substr(line, 1, len) "" value "" substr(line, len + keylen + 3)
      len += length(value) + length(field[++i])
      substed = 1
    } else
      len += 1 + keylen
  }

  print line
}
"##;
    let d = tmpdir();
    std::fs::write(d.join("subs.awk"), prog).unwrap();
    let (c, o, e) = run_in(&d, &["-f", "subs.awk"], "CC = @CC@\nprefix = @prefix@ @unknown@ x@y\nplain\n");
    assert_eq!((c, e.as_str()), (0, ""));
    assert_eq!(o, "CC = gcc -O2\nprefix = /usr/local @unknown@ x@y\nplain\n");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn beginfile_endfile() {
    let d = tmpdir();
    std::fs::write(d.join("a"), "1\n2\n").unwrap();
    std::fs::write(d.join("b"), "3\n").unwrap();
    let (_, o, _) = run_in(&d, &["BEGINFILE { print \"start\", FILENAME } ENDFILE { print \"end\", FILENAME, FNR } { n++ } END { print n }", "a", "b"], "");
    assert_eq!(o, "start a\nend a 2\nstart b\nend b 1\n3\n");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn pathological_inputs_do_not_crash() {
    let long_sum = format!("BEGIN {{ x = {}1; print x }}", "1+".repeat(2000));
    assert_eq!(awk(&[&long_sum], ""), "2001\n");
    let too_long = format!("BEGIN {{ x = {}1 }}", "1+".repeat(5000));
    let (c, _, e) = run(&[&too_long], "");
    assert_eq!(c, 2, "{e}");
    let nested = format!("BEGIN {{ x = {}1{}; print x }}", "(".repeat(50000), ")".repeat(50000));
    let (c, _, e) = run(&[&nested], "");
    assert_eq!(c, 2, "{e}");
    let (c, _, _) = run(&["BEGIN { $20000000 = 1 }"], "");
    assert_eq!(c, 2);
    let (c, o, _) = run(&["BEGIN { printf \"%d %s\\n\", \"abc\" }"], "");
    assert_eq!((c, o.as_str()), (0, "0 \n"));
    let (c, _, _) = run(&["BEGIN { print strftime(\"%Y\", 1e300); print mktime(\"99999999999 1 1 0 0 0\") }"], "");
    assert_eq!(c, 0);
    let (c, _, _) = run(&["{ print $1 }"], "\u{0}\u{ff}\u{fe} binary\n");
    assert_eq!(c, 0);
    let (c, _, _) = run(&["BEGIN { s = sprintf(\"%c\", 200); print length(s), substr(s, 1, 1) }"], "");
    assert_eq!(c, 0);
}

