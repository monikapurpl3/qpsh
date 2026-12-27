//! getopt, as util-linux has it: takes the options of a script's command line
//! apart and prints them in order, quoted for the shell.
//!
//! What counts as an option, and the messages, are those of glibc's
//! getopt_long(3). [`Scan`] is that, and reads getopt's own options too.

use crate::common::{self, usage_err, Applet};
use qcore::Ctx;
use std::io::Write;

pub const APPLETS: &[(&str, Applet)] = &[("getopt", getopt)];

const HELP: &str = "\
Usage:
 getopt OPTSTRING PARAMETER...
 getopt [OPTION]... [--] OPTSTRING PARAMETER...
 getopt [OPTION]... -o OPTSTRING [OPTION]... [--] PARAMETER...

Take the options of a command line apart, for scripts:

  args=$(getopt -o ab:c:: -l all,file:,color:: -n \"$0\" -- \"$@\") || exit
  eval set -- \"$args\"

  -a, --alternative          long options may start with a single -
  -l, --longoptions=NAMES    the long options, separated by commas
  -n, --name=NAME            the name in error messages
  -o, --options=OPTSTRING    the short options
  -q, --quiet                no messages about wrong options
  -Q, --quiet-output         no output
  -s, --shell=SHELL          quote for sh, bash, csh or tcsh
  -T, --test                 status 4: this getopt can do all that
  -u, --unquoted             don't quote the output
  -h, --help                 show this help
  -V, --version              show the version

An option with an argument has a `:` after its name, one that may have an
argument `::`. With `+` first in OPTSTRING the options end at the first other
parameter; with `-` those are printed where they are.
";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Arg {
    No,
    Yes,
    Maybe,
}

struct Long {
    name: Vec<u8>,
    arg: Arg,
}

#[derive(Debug, PartialEq)]
enum Item {
    Short(u8, Option<Vec<u8>>),
    /// An index into the long options.
    Long(usize, Option<Vec<u8>>),
    /// Not an option, where it stands (`-` first in the short ones).
    Other(Vec<u8>),
    /// A wrong one. The message is out.
    Wrong,
    /// An option without its argument, where `:` asked for silence.
    Missing,
}

#[derive(PartialEq)]
enum Order {
    /// All options first, whatever stands between them.
    Any,
    /// Up to the first that isn't one.
    First,
    /// As they come.
    Kept,
}

/// getopt_long(3).
struct Scan<'a> {
    args: &'a [Vec<u8>],
    at: usize,
    /// The rest of `-abc`.
    rest: &'a [u8],
    short: &'a [u8],
    long: &'a [Long],
    /// Long options with one `-` (getopt_long_only).
    single: bool,
    order: Order,
    others: Vec<&'a [u8]>,
    name: &'a str,
    loud: bool,
}

impl<'a> Scan<'a> {
    fn new(args: &'a [Vec<u8>], short: &'a [u8], long: &'a [Long], name: &'a str, posix: bool) -> Scan<'a> {
        let (order, short) = match short.first() {
            Some(b'+') => (Order::First, &short[1..]),
            // (With POSIXLY_CORRECT a `-` is an option like others.)
            _ if posix => (Order::First, short),
            Some(b'-') => (Order::Kept, &short[1..]),
            _ => (Order::Any, short),
        };
        Scan { args, at: 0, rest: b"", short, long, single: false, order, others: Vec::new(), name, loud: short.first() != Some(&b':') }
    }

    fn say(&self, err: &mut dyn Write, parts: &[&[u8]]) {
        if self.loud {
            let mut m = format!("{}: ", self.name).into_bytes();
            parts.iter().for_each(|p| m.extend_from_slice(p));
            m.push(b'\n');
            let _ = err.write_all(&m);
        }
    }

    fn missing(&self) -> Item {
        if self.short.first() == Some(&b':') { Item::Missing } else { Item::Wrong }
    }

    /// Whether `c` is a short option, and what follows it in their list.
    fn known(&self, c: u8) -> Option<&'a [u8]> {
        let i = self.short.iter().position(|&x| x == c).filter(|_| c != b':' && c != b';')?;
        Some(&self.short[i + 1..])
    }

    /// `text` is what stands after the dashes (`mark`). None: with a single `-`
    /// it can still be short options.
    fn long(&mut self, text: &'a [u8], mark: &[u8], only: bool, err: &mut dyn Write) -> Option<Item> {
        let end = text.iter().position(|&c| c == b'=').unwrap_or(text.len());
        let (name, value) = (&text[..end], text.get(end + 1..));
        let found = self.long.iter().position(|l| l.name == name).or_else(|| {
            // Shortened, if that is clear.
            let mut like = self.long.iter().enumerate().filter(|(_, l)| l.name.starts_with(name)).map(|(i, _)| i);
            match (like.next(), like.next()) {
                (Some(_), Some(_)) => Some(usize::MAX),
                (one, _) => one,
            }
        });
        match found {
            None => {
                if only && mark == b"-" && text.first().is_some_and(|&c| self.short.contains(&c)) {
                    return None;
                }
                self.say(err, &[b"unrecognized option '", mark, text, b"'"]);
                Some(Item::Wrong)
            }
            Some(usize::MAX) => {
                let mut all: Vec<u8> = Vec::new();
                for l in self.long.iter().filter(|l| l.name.starts_with(name)) {
                    all.extend([b" '", mark, &l.name[..], b"'"].concat());
                }
                self.say(err, &[b"option '", mark, text, b"' is ambiguous; possibilities:", &all]);
                Some(Item::Wrong)
            }
            Some(i) => {
                let l = &self.long[i];
                Some(match (l.arg, value) {
                    (Arg::No, Some(_)) => {
                        self.say(err, &[b"option '", mark, &l.name, b"' doesn't allow an argument"]);
                        Item::Wrong
                    }
                    (Arg::Yes, None) => match self.args.get(self.at) {
                        Some(v) => {
                            self.at += 1;
                            Item::Long(i, Some(v.clone()))
                        }
                        None => {
                            self.say(err, &[b"option '", mark, &l.name, b"' requires an argument"]);
                            self.missing()
                        }
                    },
                    (_, v) => Item::Long(i, v.map(|v| v.to_vec())),
                })
            }
        }
    }

    fn next(&mut self, err: &mut dyn Write) -> Option<Item> {
        if self.rest.is_empty() {
            let args = self.args;
            loop {
                let a = args.get(self.at)?;
                if a == b"--" {
                    self.at += 1;
                    self.others.extend(args[self.at..].iter().map(|a| &a[..]));
                    self.at = args.len();
                    return None;
                }
                if a.len() > 1 && a[0] == b'-' {
                    break;
                }
                match self.order {
                    Order::First => {
                        self.others.extend(args[self.at..].iter().map(|a| &a[..]));
                        self.at = args.len();
                        return None;
                    }
                    Order::Kept => {
                        self.at += 1;
                        return Some(Item::Other(a.clone()));
                    }
                    Order::Any => {
                        self.others.push(a);
                        self.at += 1;
                    }
                }
            }
            let a = &args[self.at];
            self.at += 1;
            if let Some(text) = a.strip_prefix(b"--") {
                return self.long(text, b"--", self.single, err);
            }
            if self.single && (a.len() > 2 || !self.short.contains(&a[1])) {
                if let Some(i) = self.long(&a[1..], b"-", true, err) {
                    return Some(i);
                }
            }
            self.rest = &a[1..];
        }
        let c = self.rest[0];
        self.rest = &self.rest[1..];
        let Some(after) = self.known(c) else {
            self.say(err, &[b"invalid option -- '", &[c], b"'"]);
            return Some(Item::Wrong);
        };
        // `W;`: -W name is --name.
        if c == b'W' && after.first() == Some(&b';') {
            let text = if self.rest.is_empty() {
                match self.args.get(self.at) {
                    Some(t) => {
                        self.at += 1;
                        &t[..]
                    }
                    None => {
                        self.say(err, &[b"option requires an argument -- 'W'"]);
                        return Some(self.missing());
                    }
                }
            } else {
                std::mem::take(&mut self.rest)
            };
            return self.long(text, b"-W ", false, err);
        }
        if after.first() != Some(&b':') {
            return Some(Item::Short(c, None));
        }
        let value = std::mem::take(&mut self.rest);
        if !value.is_empty() || after.get(1) == Some(&b':') {
            return Some(Item::Short(c, Some(value.to_vec())));
        }
        match self.args.get(self.at) {
            Some(v) => {
                self.at += 1;
                Some(Item::Short(c, Some(v.clone())))
            }
            None => {
                self.say(err, &[b"option requires an argument -- '", &[c], b"'"]);
                Some(self.missing())
            }
        }
    }
}

/// How words are quoted.
#[derive(Clone, Copy, PartialEq)]
enum Shell {
    None,
    Bash,
    Csh,
}

fn put(out: &mut Vec<u8>, v: &[u8], sh: Shell) {
    out.push(b' ');
    if sh == Shell::None {
        out.extend_from_slice(v);
        return;
    }
    out.push(b'\'');
    for &c in v {
        match c {
            b'\'' => out.extend_from_slice(b"'\\''"),
            b'\\' if sh == Shell::Csh => out.extend_from_slice(b"\\\\"),
            b'!' if sh == Shell::Csh => out.extend_from_slice(b"'\\!'"),
            b'\n' if sh == Shell::Csh => out.extend_from_slice(b"\\n"),
            b' ' | b'\t' | b'\r' | 0x0b | 0x0c if sh == Shell::Csh => out.extend_from_slice(&[b'\'', b'\\', c, b'\'']),
            _ => out.push(c),
        }
    }
    out.push(b'\'');
}

fn getopt(argv: &[String], ctx: &mut Ctx) -> i32 {
    let var = |k: &str| ctx.env.iter().any(|(n, _)| n == k);
    let (old, posix) = (var("GETOPT_COMPATIBLE"), var("POSIXLY_CORRECT"));
    let args: Vec<Vec<u8>> = argv[1..].iter().map(|a| a.as_bytes().to_vec()).collect();
    let trouble = |ctx: &mut Ctx, m: &str| {
        usage_err(ctx.stderr, "getopt", m);
        2
    };
    let Some(first) = args.first() else {
        if old {
            let _ = ctx.stdout.write_all(b" --\n");
            return 0;
        }
        return trouble(ctx, "missing optstring argument");
    };
    let mut long: Vec<Long> = Vec::new();
    if old || first.first() != Some(&b'-') {
        // The way of all other getopts.
        let short = &first[first.iter().take_while(|c| matches!(c, b'-' | b'+')).count()..];
        return run(ctx, Scan::new(&args[1..], short, &long, "getopt", posix), Shell::None, false);
    }
    let own: Vec<Long> = [("options", Arg::Yes), ("longoptions", Arg::Yes), ("quiet", Arg::No), ("quiet-output", Arg::No), ("shell", Arg::Yes), ("test", Arg::No), ("unquoted", Arg::No), ("help", Arg::No), ("alternative", Arg::No), ("name", Arg::Yes), ("version", Arg::No)]
        .into_iter()
        .map(|(n, arg)| Long { name: n.as_bytes().to_vec(), arg })
        .collect();
    let (mut short, mut name, mut shell, mut quoted, mut quiet, mut silent, mut single) = (None, "getopt".to_string(), Shell::Bash, true, false, false, false);
    let mut scan = Scan::new(&args, b"+ao:l:n:qQs:TuhV", &own, "getopt", false);
    while let Some(item) = scan.next(ctx.stderr) {
        let (o, v) = match item {
            Item::Short(c, v) => (c, v.unwrap_or_default()),
            Item::Long(i, v) => (b"olqQsTuhanV"[i], v.unwrap_or_default()),
            _ => {
                let _ = writeln!(ctx.stderr, "Try 'getopt --help' for more information.");
                return 2;
            }
        };
        match o {
            b'a' => single = true,
            b'h' => return common::help(ctx.stdout, HELP),
            b'l' => {
                for n in v.split(|c| matches!(c, b',' | b' ' | b'\t' | b'\n')).filter(|n| !n.is_empty()) {
                    let (n, arg) = match n {
                        [n @ .., b':', b':'] => (n, Arg::Maybe),
                        [n @ .., b':'] => (n, Arg::Yes),
                        n => (n, Arg::No),
                    };
                    if n.is_empty() {
                        return trouble(ctx, "empty long option after -l or --long argument");
                    }
                    long.push(Long { name: n.to_vec(), arg });
                }
            }
            b'n' => name = String::from_utf8_lossy(&v).into_owned(),
            b'o' => short = Some(v),
            b'q' => quiet = true,
            b'Q' => silent = true,
            b's' => {
                shell = match &v[..] {
                    b"sh" | b"bash" => Shell::Bash,
                    b"csh" | b"tcsh" => Shell::Csh,
                    _ => return trouble(ctx, "unknown shell after -s or --shell argument"),
                }
            }
            b'T' => return 4,
            b'u' => quoted = false,
            _ => {
                let v = format!("getopt (qpsh, as in util-linux) {}\n", env!("CARGO_PKG_VERSION"));
                return i32::from(ctx.stdout.write_all(v.as_bytes()).is_err());
            }
        }
    }
    let rest: Vec<Vec<u8>> = scan.others.iter().map(|a| a.to_vec()).collect();
    let (short, params) = match (short, &rest[..]) {
        (Some(s), all) => (s, all),
        (None, [s, all @ ..]) => (s.clone(), all),
        (None, []) => return trouble(ctx, "missing optstring argument"),
    };
    let mut scan = Scan::new(params, &short, &long, &name, posix);
    scan.single = single;
    scan.loud &= !quiet;
    run(ctx, scan, if quoted { shell } else { Shell::None }, silent)
}

fn run(ctx: &mut Ctx, mut scan: Scan, shell: Shell, silent: bool) -> i32 {
    let mut out: Vec<u8> = Vec::new();
    let mut status = 0;
    while let Some(item) = scan.next(ctx.stderr) {
        match item {
            Item::Short(c, v) => {
                out.extend_from_slice(&[b' ', b'-', c]);
                if let Some(v) = v {
                    put(&mut out, &v, shell);
                }
            }
            Item::Long(i, v) => {
                let l = &scan.long[i];
                out.extend_from_slice(b" --");
                out.extend_from_slice(&l.name);
                if l.arg != Arg::No {
                    put(&mut out, &v.unwrap_or_default(), shell);
                }
            }
            Item::Other(v) => put(&mut out, &v, shell),
            Item::Wrong | Item::Missing => status = 1,
        }
    }
    if !silent {
        out.extend_from_slice(b" --");
        for v in &scan.others {
            put(&mut out, v, shell);
        }
        out.push(b'\n');
        if ctx.stdout.write_all(&out).and_then(|_| ctx.stdout.flush()).is_err() {
            return 1;
        }
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::testing::run as run_applet;

    /// All expected output is util-linux 2.40.2's.
    #[test]
    fn as_util_linux() {
        for (args, out, err, status) in [
            (&["-o", "ab:c::", "-l", "all,file:,color::", "--", "-ab", "x y", "z", "--col", "--file=q'r", "-cred", "--", "-a"][..], " -a -b 'x y' --color '' --file 'q'\\''r' -c 'red' -- 'z' '-a'\n", "", 0),
            (&["ab:", "x y", "-b", "z"], " -b z -- x y\n", "", 0),
            (&["-o", "a", "-l", "foo,bar:,baz::", "--", "--ba=2", "--nope", "--foo=3", "--bar"], " --\n",
                "getopt: option '--ba=2' is ambiguous; possibilities: '--bar' '--baz'\ngetopt: unrecognized option '--nope'\ngetopt: option '--foo' doesn't allow an argument\ngetopt: option '--bar' requires an argument\n", 1),
            (&["-a", "-n", "prog", "-o", "a", "-l", "foo,bar", "--", "-foo", "-ba", "-x"], " --foo --bar --\n", "prog: unrecognized option '-x'\n", 1),
            (&["-s", "csh", "-o", "a:", "--", "-a", "x!y \\z", "n\nl"], " -a 'x'\\!'y'\\ '\\\\z' -- 'n\\nl'\n", "", 0),
            (&["-o", "+a", "--", "-a", "x", "-a"], " -a -- 'x' '-a'\n", "", 0),
            (&["-o", "-a", "--", "-a", "x", "-a", "y"], " -a 'x' -a 'y' --\n", "", 0),
            (&["-o", ":a:", "--", "-a"], " --\n", "", 1),
            (&["-o", "W;", "-l", "foo", "--", "-W", "foo"], " --foo --\n", "", 0),
            (&["-Q", "-o", "a", "--", "-x"], "", "getopt: invalid option -- 'x'\n", 1),
            (&["-T"], "", "", 4),
            (&[], "", "getopt: missing optstring argument\nTry 'getopt --help' for more information.\n", 2),
            (&["-o", "a", "-l", ":"], "", "getopt: empty long option after -l or --long argument\nTry 'getopt --help' for more information.\n", 2),
            (&["-x"], "", "getopt: invalid option -- 'x'\nTry 'getopt --help' for more information.\n", 2),
        ] {
            let args = &[&["getopt"], args].concat()[..];
            assert_eq!(run_applet(getopt, args, b""), (status, out.to_string(), err.to_string()), "{args:?}");
        }
    }
}
