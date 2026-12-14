//! `xargs` — build and execute command lines from standard input.

use std::io::{BufReader, Read, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use crate::common::{self, Ctx, Getopt, HELP, HasArg, LongOpt, VERSION_OPT, lo, squote};

pub const APPLETS: &[(&str, crate::common::Applet)] = &[("xargs", xargs)];

const HELP_TEXT: &str = "Usage: xargs [OPTION]... COMMAND [INITIAL-ARGS]...\n\
Run COMMAND with arguments INITIAL-ARGS and more arguments read from input.\n\n\
  -0, --null                   items are separated by a null, not whitespace;\n\
                                 disables quote and backslash processing and\n\
                                 logical EOF processing\n\
  -a, --arg-file=FILE          read arguments from FILE, not standard input\n\
  -d, --delimiter=CHARACTER    items in input stream are separated by CHARACTER\n\
  -E END                       set logical EOF string\n\
  -e, --eof[=END]              equivalent to -E END if END is specified\n\
  -I R                         same as --replace=R\n\
  -i, --replace[=R]            replace R in INITIAL-ARGS with names read\n\
                                 from standard input, split at newlines\n\
  -L, --max-lines=MAX-LINES    use at most MAX-LINES non-blank input lines per command line\n\
  -l[MAX-LINES]                similar to -L but defaults to at most one\n\
  -n, --max-args=MAX-ARGS      use at most MAX-ARGS arguments per command line\n\
  -o, --open-tty               (accepted for compatibility)\n\
  -P, --max-procs=MAX-PROCS    run at most MAX-PROCS processes at a time\n\
  -p, --interactive            prompt before running commands\n\
      --process-slot-var=VAR   set environment variable VAR in child processes\n\
  -r, --no-run-if-empty        if there are no arguments, then do not run COMMAND\n\
  -s, --max-chars=MAX-CHARS    limit length of command line to MAX-CHARS\n\
      --show-limits            show limits on command-line length\n\
  -t, --verbose                print commands before executing them\n\
  -x, --exit                   exit if the size (see -s) is exceeded\n";

/// Windows CreateProcess command-line limit.
const MAX_CMDLINE: usize = 32767;
const DEFAULT_CHARS: usize = 32000;

enum Mode {
    Blank,
    Delim(u8),
}

struct Opts {
    mode: Mode,
    eof: Option<String>,
    replace: Option<String>,
    max_lines: Option<usize>,
    max_args: Option<usize>,
    max_chars: usize,
    procs: usize,
    interactive: bool,
    no_empty: bool,
    verbose: bool,
    exit_on_size: bool,
    slot_var: Option<String>,
}

fn parse_delim(s: &str) -> Option<u8> {
    let b = s.as_bytes();
    if b.len() == 1 {
        return Some(b[0]);
    }
    if b.first() != Some(&b'\\') {
        return None;
    }
    match &s[1..] {
        "n" => Some(b'\n'),
        "t" => Some(b'\t'),
        "r" => Some(b'\r'),
        "0" => Some(0),
        "a" => Some(7),
        "b" => Some(8),
        "f" => Some(12),
        "v" => Some(11),
        "\\" => Some(b'\\'),
        r if r.starts_with('x') => u8::from_str_radix(&r[1..], 16).ok(),
        r if r.bytes().all(|c| (b'0'..=b'7').contains(&c)) => u8::from_str_radix(r, 8).ok(),
        _ => None,
    }
}

/// One input "line" worth of items (for -L counting).
struct Reader<R: Read> {
    r: BufReader<R>,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
    eof: bool,
    hit_eof_str: bool,
}

impl<R: Read> Reader<R> {
    fn byte(&mut self) -> std::io::Result<Option<u8>> {
        if self.pos >= self.len {
            if self.eof {
                return Ok(None);
            }
            self.len = loop {
                match self.r.read(&mut self.buf) {
                    Ok(n) => break n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            };
            self.pos = 0;
            if self.len == 0 {
                self.eof = true;
                return Ok(None);
            }
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(Some(b))
    }

    /// Next item in delimiter mode.
    fn next_delim(&mut self, d: u8) -> Result<Option<String>, String> {
        let mut v = Vec::new();
        let mut any = false;
        loop {
            match self.byte().map_err(|e| qcore::strerror(&e))? {
                None => {
                    return Ok(if any || !v.is_empty() { Some(String::from_utf8_lossy(&v).into_owned()) } else { None });
                }
                Some(b) if b == d => return Ok(Some(String::from_utf8_lossy(&v).into_owned())),
                Some(b) => {
                    any = true;
                    v.push(b)
                }
            }
        }
    }

    /// Next item in blank mode. Returns (item, ends_line, line_continues).
    /// `line_mode` (for -I): only newlines separate items, leading blanks
    /// are stripped.
    fn next_blank(&mut self, line_mode: bool) -> Result<Option<(String, bool)>, String> {
        let mut v: Vec<u8> = Vec::new();
        let mut have = false;
        let mut quote: Option<u8> = None;
        loop {
            let b = self.byte().map_err(|e| qcore::strerror(&e))?;
            let Some(b) = b else {
                if let Some(q) = quote {
                    let which = if q == b'\'' { "single" } else { "double" };
                    return Err(format!("unmatched {which} quote; by default quotes are special to xargs unless you use the -0 option"));
                }
                return Ok(if have { Some((String::from_utf8_lossy(&v).into_owned(), true)) } else { None });
            };
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                } else if b == b'\n' {
                    let which = if q == b'\'' { "single" } else { "double" };
                    return Err(format!("unmatched {which} quote; by default quotes are special to xargs unless you use the -0 option"));
                } else {
                    v.push(b);
                }
                continue;
            }
            match b {
                b'\n' => {
                    if have {
                        return Ok(Some((String::from_utf8_lossy(&v).into_owned(), true)));
                    }
                    if line_mode {
                        continue;
                    }
                }
                b' ' | b'\t' | b'\r' | 0x0b | 0x0c => {
                    if line_mode {
                        if have {
                            v.push(b);
                        }
                        continue;
                    }
                    if have {
                        // Peek: trailing blanks before a newline keep the line open (-L).
                        return Ok(Some((String::from_utf8_lossy(&v).into_owned(), false)));
                    }
                }
                b'\'' | b'"' => {
                    have = true;
                    quote = Some(b);
                }
                b'\\' => {
                    have = true;
                    match self.byte().map_err(|e| qcore::strerror(&e))? {
                        Some(n) => v.push(n),
                        None => return Err("backslash at end of input".into()),
                    }
                }
                _ => {
                    have = true;
                    v.push(b);
                }
            }
        }
    }
}

struct Shared<'h> {
    host: &'h dyn qcore::Host,
    status: AtomicI32,
    stop: AtomicBool,
    errs: Mutex<Vec<String>>,
    env: Vec<(String, String)>,
    slot_var: Option<String>,
    stdin_null: bool,
}

impl Shared<'_> {
    fn run(&self, argv: &[String], slot: usize) {
        if self.stop.load(Ordering::Relaxed) || qcore::interrupted() {
            return;
        }
        let env = self.slot_var.as_ref().map(|v| {
            let mut e = self.env.clone();
            e.retain(|(k, _)| k != v);
            e.push((v.clone(), slot.to_string()));
            e
        });
        let st = self.host.run(argv, &qcore::RunOpts { env, stdin_null: self.stdin_null, ..Default::default() });
        match st {
            0 => {}
            255 => {
                self.errs.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{}: exited with status 255; aborting", argv[0]));
                self.status.store(124, Ordering::SeqCst);
                self.stop.store(true, Ordering::SeqCst);
            }
            126 | 127 => {
                self.status.store(st, Ordering::SeqCst);
                self.stop.store(true, Ordering::SeqCst);
            }
            124 | 130 => {
                self.status.store(if st == 130 { 130 } else { 124 }, Ordering::SeqCst);
                if st == 130 {
                    self.stop.store(true, Ordering::SeqCst);
                }
            }
            _ => {
                let _ = self.status.compare_exchange(0, 123, Ordering::SeqCst, Ordering::SeqCst);
            }
        }
    }
}

fn shell_word(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_./=:,+%@".contains(&c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn ask(err: &mut dyn Write, argv: &[String]) -> bool {
    let line = argv.iter().map(|a| shell_word(a)).collect::<Vec<_>>().join(" ");
    let _ = write!(err, "{line} ?...");
    let _ = err.flush();
    let Ok(mut tty) = std::fs::File::open("CONIN$") else {
        let _ = writeln!(err);
        return false;
    };
    let mut ans = Vec::new();
    let mut b = [0u8; 1];
    while let Ok(1) = tty.read(&mut b) {
        if b[0] == b'\n' {
            break;
        }
        ans.push(b[0]);
    }
    matches!(ans.iter().find(|c| !c.is_ascii_whitespace()), Some(b'y') | Some(b'Y'))
}

/// `xargs [OPTION]... [COMMAND [INITIAL-ARGS]...]`
pub fn xargs(args: &[String], ctx: &mut Ctx) -> i32 {
    const L: &[LongOpt] = &[
        lo("null", HasArg::No, '0'),
        lo("arg-file", HasArg::Req, 'a'),
        lo("delimiter", HasArg::Req, 'd'),
        lo("eof", HasArg::Opt, 'e'),
        lo("replace", HasArg::Opt, 'i'),
        lo("max-lines", HasArg::Opt, 'l'),
        lo("max-args", HasArg::Req, 'n'),
        lo("open-tty", HasArg::No, 'o'),
        lo("max-procs", HasArg::Req, 'P'),
        lo("interactive", HasArg::No, 'p'),
        lo("process-slot-var", HasArg::Req, '\u{E001}'),
        lo("no-run-if-empty", HasArg::No, 'r'),
        lo("max-chars", HasArg::Req, 's'),
        lo("show-limits", HasArg::No, '\u{E002}'),
        lo("verbose", HasArg::No, 't'),
        lo("exit", HasArg::No, 'x'),
    ];
    let mut o = Opts {
        mode: Mode::Blank,
        eof: None,
        replace: None,
        max_lines: None,
        max_args: None,
        max_chars: DEFAULT_CHARS,
        procs: 1,
        interactive: false,
        no_empty: false,
        verbose: false,
        exit_on_size: false,
        slot_var: None,
    };
    let mut arg_file: Option<String> = None;
    let mut show_limits = false;
    let num = |v: &Option<String>, opt: char, err: &mut dyn Write, min: usize| -> Result<usize, i32> {
        match v.as_deref().map(|s| s.trim().parse::<usize>()) {
            Some(Ok(n)) if n >= min => Ok(n),
            Some(Ok(n)) => {
                common::err(err, "xargs", format!("value {n} for -{opt} option should be >= {min}"));
                Err(1)
            }
            _ => {
                common::err(err, "xargs", format!("invalid number {} for -{opt} option", squote(v.as_deref().unwrap_or(""))));
                Err(1)
            }
        }
    };
    let mut g = Getopt::new(args, "+0a:d:E:e::I:i::L:l::n:oP:prs:tx", L);
    while let Some(r) = g.next() {
        let (c, v) = match r {
            Ok(x) => x,
            Err(e) => {
                common::usage_err(ctx.stderr, "xargs", e);
                return 1;
            }
        };
        match c {
            '0' => o.mode = Mode::Delim(0),
            'a' => arg_file = v,
            'd' => match v.as_deref().and_then(parse_delim) {
                Some(d) => o.mode = Mode::Delim(d),
                None => {
                    common::err(ctx.stderr, "xargs", format!("invalid input delimiter specification {}: the delimiter must be either a single character or an escape sequence starting with \\", v.unwrap_or_default()));
                    return 1;
                }
            },
            'E' => o.eof = v.filter(|s| !s.is_empty()),
            'e' => o.eof = v.filter(|s| !s.is_empty()),
            'I' => {
                o.replace = v;
                o.max_lines = Some(1);
                o.max_args = None;
            }
            'i' => {
                o.replace = Some(v.unwrap_or_else(|| "{}".into()));
                o.max_lines = Some(1);
                o.max_args = None;
            }
            'L' => match num(&v, 'L', ctx.stderr, 1) {
                Ok(n) => {
                    o.max_lines = Some(n);
                    o.max_args = None;
                    o.replace = None;
                }
                Err(c) => return c,
            },
            'l' => {
                let n = if v.is_some() {
                    match num(&v, 'l', ctx.stderr, 1) {
                        Ok(n) => n,
                        Err(c) => return c,
                    }
                } else {
                    1
                };
                o.max_lines = Some(n);
                o.max_args = None;
                o.replace = None;
            }
            'n' => match num(&v, 'n', ctx.stderr, 1) {
                Ok(n) => {
                    o.max_args = Some(n);
                    if o.replace.is_none() {
                        o.max_lines = None;
                    }
                }
                Err(c) => return c,
            },
            'P' => match num(&v, 'P', ctx.stderr, 0) {
                Ok(0) => o.procs = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).max(2) * 2,
                Ok(n) => o.procs = n,
                Err(c) => return c,
            },
            'p' => {
                o.interactive = true;
                o.verbose = true;
            }
            'r' => o.no_empty = true,
            's' => match num(&v, 's', ctx.stderr, 1) {
                Ok(n) => o.max_chars = n,
                Err(c) => return c,
            },
            't' => o.verbose = true,
            'x' => o.exit_on_size = true,
            'o' => {}
            '\u{E001}' => o.slot_var = v,
            '\u{E002}' => show_limits = true,
            HELP => return common::help(ctx.stdout, HELP_TEXT),
            VERSION_OPT => return common::version(ctx.stdout, "xargs"),
            _ => {}
        }
    }
    if o.replace.is_some() {
        o.exit_on_size = true;
    }
    let mut cmd = g.operands();
    if cmd.is_empty() {
        cmd.push("echo".into());
    }
    if show_limits {
        let _ = write!(
            ctx.stderr,
            "Maximum length of command we could actually use: {}\nSize of command buffer we are actually using: {}\nMaximum parallelism (--max-procs must be no greater): {}\n",
            MAX_CMDLINE,
            o.max_chars,
            i32::MAX
        );
    }
    let base_len: usize = cmd.iter().map(|a| a.len() + 1).sum();
    if o.replace.is_none() && base_len > o.max_chars {
        common::err(ctx.stderr, "xargs", "argument list too long");
        return 1;
    }
    // Input source.
    let input: Box<dyn Read + '_> = match &arg_file {
        Some(f) => match common::open_input(&mut *ctx.stdin, ctx.cwd, f) {
            Ok(i) => Box::new(i),
            Err(e) => {
                common::err(ctx.stderr, "xargs", format!("Cannot open input file {}: {}", squote(f), qcore::strerror(&e)));
                return 1;
            }
        },
        None => Box::new(&mut *ctx.stdin),
    };
    let mut rd = Reader { r: BufReader::with_capacity(common::BUF, input), buf: vec![0u8; common::BUF], pos: 0, len: 0, eof: false, hit_eof_str: false };
    let _ = ctx.stdout.flush();
    let shared = Shared {
        host: ctx.host,
        status: AtomicI32::new(0),
        stop: AtomicBool::new(false),
        errs: Mutex::new(Vec::new()),
        env: ctx.env.to_vec(),
        slot_var: o.slot_var.clone(),
        stdin_null: arg_file.is_none(),
    };
    let stderr = &mut *ctx.stderr;
    let mut fatal: Option<String> = None;
    let mut ran_any = false;

    let (tx, rx) = std::sync::mpsc::sync_channel::<(Vec<String>, usize)>(0);
    let rx = Mutex::new(rx);
    let result = std::thread::scope(|scope| {
        let parallel = o.procs > 1;
        let mut workers = Vec::new();
        if parallel {
            for _ in 0..o.procs {
                let rx = &rx;
                let shared = &shared;
                workers.push(scope.spawn(move || {
                    loop {
                        let job = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                        match job {
                            Ok((argv, slot)) => shared.run(&argv, slot),
                            Err(_) => break,
                        }
                    }
                }));
            }
        }
        let mut slot = 0usize;
        let mut dispatch = |argv: Vec<String>, stderr: &mut dyn Write| -> bool {
            if shared.stop.load(Ordering::Relaxed) {
                return false;
            }
            if o.verbose && !o.interactive {
                let line = argv.iter().map(|a| shell_word(a)).collect::<Vec<_>>().join(" ");
                let _ = writeln!(stderr, "{line}");
            }
            if o.interactive && !ask(stderr, &argv) {
                return true;
            }
            if parallel {
                let s = slot % o.procs;
                slot += 1;
                tx.send((argv, s)).is_ok()
            } else {
                shared.run(&argv, 0);
                !shared.stop.load(Ordering::Relaxed)
            }
        };

        let mut pending: Vec<String> = Vec::new();
        let mut pending_len = base_len;
        let mut lines_in_cmd = 0usize;
        let line_mode = o.replace.is_some();
        loop {
            if qcore::interrupted() {
                shared.stop.store(true, Ordering::SeqCst);
                shared.status.store(130, Ordering::SeqCst);
                break;
            }
            let item = match o.mode {
                Mode::Delim(d) => rd.next_delim(d).map(|x| x.map(|s| (s, d == b'\n' || d == 0))),
                Mode::Blank => {
                    if rd.hit_eof_str {
                        Ok(None)
                    } else {
                        rd.next_blank(line_mode)
                    }
                }
            };
            let (item, ends_line) = match item {
                Ok(Some(x)) => x,
                Ok(None) => break,
                Err(e) => {
                    fatal = Some(e);
                    break;
                }
            };
            if matches!(o.mode, Mode::Blank) {
                if let Some(eofs) = &o.eof {
                    if &item == eofs {
                        rd.hit_eof_str = true;
                        break;
                    }
                }
            }
            if let Some(r) = &o.replace {
                let item = if line_mode { item.trim_end_matches([' ', '\t']).to_string() } else { item };
                let argv: Vec<String> = cmd.iter().enumerate().map(|(k, a)| if k == 0 { a.clone() } else { a.replace(r.as_str(), &item) }).collect();
                let len: usize = argv.iter().map(|a| a.len() + 1).sum();
                if len > o.max_chars {
                    fatal = Some("argument line too long".into());
                    break;
                }
                ran_any = true;
                if !dispatch(argv, stderr) {
                    break;
                }
                continue;
            }
            let add = item.len() + 1;
            if pending_len + add > o.max_chars {
                if pending.is_empty() || o.exit_on_size && o.max_args.is_some() {
                    fatal = Some("argument line too long".into());
                    break;
                }
                let mut argv = cmd.clone();
                argv.append(&mut pending);
                pending_len = base_len;
                lines_in_cmd = 0;
                ran_any = true;
                if !dispatch(argv, stderr) {
                    break;
                }
            }
            pending.push(item);
            pending_len += add;
            if ends_line {
                lines_in_cmd += 1;
            }
            let full = o.max_args.map(|n| pending.len() >= n).unwrap_or(false) || o.max_lines.map(|n| ends_line && lines_in_cmd >= n).unwrap_or(false);
            if full {
                let mut argv = cmd.clone();
                argv.append(&mut pending);
                pending_len = base_len;
                lines_in_cmd = 0;
                ran_any = true;
                if !dispatch(argv, stderr) {
                    break;
                }
            }
        }
        if fatal.is_none() && !shared.stop.load(Ordering::Relaxed) && (!pending.is_empty() || (!ran_any && !o.no_empty && o.replace.is_none())) {
            let mut argv = cmd.clone();
            argv.append(&mut pending);
            dispatch(argv, stderr);
        }
        drop(tx);
        for w in workers {
            let _ = w.join();
        }
    });
    let _ = result;
    for e in shared.errs.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        common::err(stderr, "xargs", e);
    }
    if let Some(e) = fatal {
        common::err(stderr, "xargs", e);
        return 1;
    }
    shared.status.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::{RecHost, TempDir, run_full};

    fn runs(args: &[&str], input: &[u8]) -> (i32, Vec<Vec<String>>, String) {
        let h = RecHost::default();
        let r = run_full(xargs, args, input, &std::env::temp_dir(), &[], &h);
        let v = h.runs.lock().unwrap().iter().map(|r| r.argv.clone()).collect();
        (r.code, v, r.err)
    }

    fn sv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn xargs_basic() {
        let (c, v, _) = runs(&["xargs"], b"a b\n c\n");
        assert_eq!(c, 0);
        assert_eq!(v, vec![sv(&["echo", "a", "b", "c"])]);
        let (_, v, _) = runs(&["xargs", "-n", "2", "cmd"], b"1 2 3 4 5");
        assert_eq!(v, vec![sv(&["cmd", "1", "2"]), sv(&["cmd", "3", "4"]), sv(&["cmd", "5"])]);
        let (_, v, _) = runs(&["xargs", "cmd"], b"'a b' \"c d\" e\\ f");
        assert_eq!(v, vec![sv(&["cmd", "a b", "c d", "e f"])]);
        let (_, v, _) = runs(&["xargs", "-0", "cmd"], b"a b\0c\nd\0");
        assert_eq!(v, vec![sv(&["cmd", "a b", "c\nd"])]);
        let (_, v, _) = runs(&["xargs", "-d", "\\n", "cmd"], b"a b\nc 'd\n");
        assert_eq!(v, vec![sv(&["cmd", "a b", "c 'd"])]);
        let (_, v, _) = runs(&["xargs", "-d", ",", "cmd"], b"x,y,,z");
        assert_eq!(v, vec![sv(&["cmd", "x", "y", "", "z"])]);
        let (_, v, _) = runs(&["xargs", "-I", "{}", "mv", "{}", "{}.bak"], b"f1\n  f 2\n");
        assert_eq!(v, vec![sv(&["mv", "f1", "f1.bak"]), sv(&["mv", "f 2", "f 2.bak"])]);
        let (_, v, _) = runs(&["xargs", "-i", "cp", "x{}y"], b"q\n");
        assert_eq!(v, vec![sv(&["cp", "xqy"])]);
        let (_, v, _) = runs(&["xargs", "-L", "2", "cmd"], b"a b\nc\nd e\n");
        assert_eq!(v, vec![sv(&["cmd", "a", "b", "c"]), sv(&["cmd", "d", "e"])]);
        let (_, v, _) = runs(&["xargs", "-E", "STOP", "cmd"], b"a STOP b");
        assert_eq!(v, vec![sv(&["cmd", "a"])]);
        let (_, v, _) = runs(&["xargs", "cmd"], b"");
        assert_eq!(v, vec![sv(&["cmd"])]);
        let (_, v, _) = runs(&["xargs", "-r", "cmd"], b"  \n");
        assert!(v.is_empty());
        let (_, v, _) = runs(&["xargs", "-s", "12", "cmd"], b"aa bb cc dd");
        assert_eq!(v, vec![sv(&["cmd", "aa", "bb"]), sv(&["cmd", "cc", "dd"])]);
        let (c, _, e) = runs(&["xargs", "-s", "8", "cmd"], b"toolongarg");
        assert_eq!(c, 1);
        assert!(e.contains("argument line too long"));
        let (c, v, e) = runs(&["xargs", "cmd"], b"a 'b");
        assert_eq!(c, 1);
        assert!(v.is_empty());
        assert!(e.contains("unmatched single quote"));
        let (_, _, e) = runs(&["xargs", "-t", "cmd", "x y"], b"z");
        assert_eq!(e, "cmd 'x y' z\n");
        let (c, _, _) = runs(&["xargs", "false"], b"a");
        assert_eq!(c, 123);
        let (c, _, _) = runs(&["xargs", "-n", "x"], b"a");
        assert_eq!(c, 1);
    }

    #[test]
    fn xargs_parallel_and_file() {
        let input: String = (0..100).map(|i| format!("{i}\n")).collect();
        let h = RecHost::default();
        let r = run_full(xargs, &["xargs", "-P", "4", "-n", "1", "cmd"], input.as_bytes(), &std::env::temp_dir(), &[], &h);
        assert_eq!(r.code, 0);
        let runs = h.runs.lock().unwrap();
        assert_eq!(runs.len(), 100);
        assert!(runs.iter().all(|r| r.stdin_null));
        let mut got: Vec<usize> = runs.iter().map(|r| r.argv[1].parse().unwrap()).collect();
        got.sort();
        assert_eq!(got, (0..100).collect::<Vec<_>>());
        drop(runs);
        let t = TempDir::new("xargs");
        t.write("list", b"p q\n");
        let h = RecHost::default();
        let r = run_full(xargs, &["xargs", "-a", "list", "--process-slot-var=SLOT", "cmd"], b"ignored", t.path(), &[], &h);
        assert_eq!(r.code, 0);
        let runs = h.runs.lock().unwrap();
        assert_eq!(runs[0].argv, sv(&["cmd", "p", "q"]));
        assert!(!runs[0].stdin_null);
        assert!(runs[0].env.as_ref().unwrap().iter().any(|(k, v)| k == "SLOT" && v == "0"));
        drop(runs);
        let r = run_full(xargs, &["xargs", "-a", "nope", "cmd"], b"", t.path(), &[], &h);
        assert_eq!(r.code, 1);
        assert!(r.err.contains("Cannot open input file 'nope'"));
    }
}
