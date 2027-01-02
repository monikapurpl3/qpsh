//! Programmable completion: `complete`, `compgen`, `compopt` and the
//! generator the line editor calls (bash semantics: actions, -W word
//! lists, -F functions with COMP_WORDS/COMP_CWORD/COMPREPLY, -C commands,
//! -X filters, -P/-S affixes, -o options).

use super::exec::{global, Shell, R};
use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;

/// `-o` options.
pub const O_BASHDEFAULT: u16 = 1;
pub const O_DEFAULT: u16 = 2;
pub const O_DIRNAMES: u16 = 4;
pub const O_FILENAMES: u16 = 8;
pub const O_NOQUOTE: u16 = 16;
pub const O_NOSORT: u16 = 32;
pub const O_NOSPACE: u16 = 64;
pub const O_PLUSDIRS: u16 = 128;
/// Internal: the -F function returned 124 (spec changed; retry).
pub const O_RETRY: u16 = 0x8000;

const OPT_NAMES: &[(&str, u16)] = &[
    ("bashdefault", O_BASHDEFAULT),
    ("default", O_DEFAULT),
    ("dirnames", O_DIRNAMES),
    ("filenames", O_FILENAMES),
    ("noquote", O_NOQUOTE),
    ("nosort", O_NOSORT),
    ("nospace", O_NOSPACE),
    ("plusdirs", O_PLUSDIRS),
];

/// Actions with a one-letter flag, in `complete -p` order.
const SHORT_ACTIONS: &[(char, &str)] = &[
    ('a', "alias"),
    ('b', "builtin"),
    ('c', "command"),
    ('d', "directory"),
    ('e', "export"),
    ('f', "file"),
    ('g', "group"),
    ('j', "job"),
    ('k', "keyword"),
    ('s', "service"),
    ('u', "user"),
    ('v', "variable"),
];

const LONG_ACTIONS: &[&str] = &["arrayvar", "binding", "disabled", "enabled", "function", "helptopic", "hostname", "running", "setopt", "shopt", "signal", "stopped"];

const KEYWORDS: &[&str] = &["if", "then", "else", "elif", "fi", "case", "esac", "for", "select", "while", "until", "do", "done", "in", "function", "time", "{", "}", "!", "[[", "]]", "coproc"];

#[derive(Clone, Default, Debug, PartialEq)]
pub struct CompSpec {
    pub opts: u16,
    pub actions: Vec<String>,
    pub glob: Option<String>,
    pub words: Option<String>,
    pub func: Option<String>,
    pub command: Option<String>,
    pub filter: Option<String>,
    pub prefix: Option<String>,
    pub suffix: Option<String>,
}

/// Names for the special specs.
pub const DEFAULT_SPEC: &str = "_DefaultCmD_";
pub const EMPTY_SPEC: &str = "_EmptycmD_";
pub const INITIAL_SPEC: &str = "_InitialWorD_";

fn single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

impl CompSpec {
    /// The `complete ...` line for `complete -p`.
    pub fn print(&self, name: &str) -> String {
        let mut s = String::from("complete ");
        for (n, bit) in OPT_NAMES {
            if self.opts & bit != 0 {
                s.push_str(&format!("-o {n} "));
            }
        }
        for (c, a) in SHORT_ACTIONS {
            if self.actions.iter().any(|x| x == a) {
                s.push_str(&format!("-{c} "));
            }
        }
        for a in LONG_ACTIONS {
            if self.actions.iter().any(|x| x == a) {
                s.push_str(&format!("-A {a} "));
            }
        }
        for (flag, v) in [("-G", &self.glob), ("-W", &self.words), ("-P", &self.prefix), ("-S", &self.suffix), ("-X", &self.filter)] {
            if let Some(v) = v {
                s.push_str(&format!("{flag} {} ", single_quote(v)));
            }
        }
        if let Some(f) = &self.func {
            s.push_str(&format!("-F {f} "));
        }
        if let Some(c) = &self.command {
            s.push_str(&format!("-C {c} "));
        }
        s.push_str(match name {
            DEFAULT_SPEC => "-D",
            EMPTY_SPEC => "-E",
            INITIAL_SPEC => "-I",
            n => n,
        });
        s.push('\n');
        s
    }
}

/// Parsed `complete`/`compgen` command line.
struct Parsed {
    spec: CompSpec,
    print: bool,
    remove: bool,
    special: Vec<&'static str>,
    names: Vec<String>,
}

fn parse(sh: &mut Shell, prog: &str, argv: &[String]) -> Result<Parsed, i32> {
    let mut p = Parsed { spec: CompSpec::default(), print: false, remove: false, special: Vec::new(), names: Vec::new() };
    let mut i = 1;
    let usage = |sh: &mut Shell| {
        let u = if prog == "compgen" {
            "compgen: usage: compgen [-abcdefgjksuv] [-o option] [-A action] [-G globpat] [-W wordlist] [-F function] [-C command] [-X filterpat] [-P prefix] [-S suffix] [word]"
        } else {
            "complete: usage: complete [-abcdefgjksuv] [-pr] [-DEI] [-o option] [-A action] [-G globpat] [-W wordlist] [-F function] [-C command] [-X filterpat] [-P prefix] [-S suffix] [name ...]"
        };
        let _ = writeln!(sh.stderr(), "{u}");
    };
    while i < argv.len() {
        let a = &argv[i];
        if a == "--" {
            i += 1;
            break;
        }
        if !a.starts_with('-') || a.len() < 2 {
            break;
        }
        let chars: Vec<char> = a[1..].chars().collect();
        let mut k = 0;
        while k < chars.len() {
            let c = chars[k];
            if let Some((_, act)) = SHORT_ACTIONS.iter().find(|(f, _)| *f == c) {
                p.spec.actions.push(act.to_string());
                k += 1;
                continue;
            }
            match c {
                'p' if prog == "complete" => p.print = true,
                'r' if prog == "complete" => p.remove = true,
                'D' if prog == "complete" => p.special.push(DEFAULT_SPEC),
                'E' if prog == "complete" => p.special.push(EMPTY_SPEC),
                'I' if prog == "complete" => p.special.push(INITIAL_SPEC),
                'o' | 'A' | 'G' | 'W' | 'F' | 'C' | 'X' | 'P' | 'S' => {
                    // Argument: rest of this word, or the next word.
                    let rest: String = chars[k + 1..].iter().collect();
                    let val = if !rest.is_empty() {
                        rest
                    } else {
                        i += 1;
                        match argv.get(i) {
                            Some(v) => v.clone(),
                            None => {
                                sh.error(format!("{prog}: -{c}: option requires an argument"));
                                usage(sh);
                                return Err(2);
                            }
                        }
                    };
                    match c {
                        'o' => match OPT_NAMES.iter().find(|(n, _)| *n == val) {
                            Some((_, bit)) => p.spec.opts |= bit,
                            None => {
                                sh.error(format!("{prog}: {val}: invalid option name"));
                                return Err(2);
                            }
                        },
                        'A' => {
                            if SHORT_ACTIONS.iter().any(|(_, n)| *n == val) || LONG_ACTIONS.contains(&val.as_str()) {
                                p.spec.actions.push(val);
                            } else {
                                sh.error(format!("{prog}: {val}: invalid action name"));
                                return Err(2);
                            }
                        }
                        'G' => p.spec.glob = Some(val),
                        'W' => p.spec.words = Some(val),
                        'F' => p.spec.func = Some(val),
                        'C' => p.spec.command = Some(val),
                        'X' => p.spec.filter = Some(val),
                        'P' => p.spec.prefix = Some(val),
                        _ => p.spec.suffix = Some(val),
                    }
                    k = chars.len();
                    continue;
                }
                _ => {
                    sh.error(format!("{prog}: -{c}: invalid option"));
                    usage(sh);
                    return Err(2);
                }
            }
            k += 1;
        }
        i += 1;
    }
    p.names = argv[i.min(argv.len())..].to_vec();
    Ok(p)
}

pub fn b_complete(sh: &mut Shell, argv: &[String]) -> R {
    let p = match parse(sh, "complete", argv) {
        Ok(p) => p,
        Err(c) => return Ok(c),
    };
    let mut names: Vec<String> = p.special.iter().map(|s| s.to_string()).collect();
    names.extend(p.names.iter().cloned());
    let empty_spec = p.spec == CompSpec::default();
    if p.remove {
        if names.is_empty() {
            Arc::make_mut(&mut sh.compspecs).clear();
        }
        let mut st = 0;
        for n in &names {
            if Arc::make_mut(&mut sh.compspecs).remove(n).is_none() && !p.special.contains(&n.as_str()) {
                sh.error(format!("complete: {n}: no completion specification"));
                st = 1;
            }
        }
        return Ok(st);
    }
    if p.print || (names.is_empty() && empty_spec) {
        let mut s = String::new();
        let mut st = 0;
        if names.is_empty() {
            let mut keys: Vec<&String> = sh.compspecs.keys().collect();
            // (As they come in bash's hash table of 512 places.)
            keys.sort_by_key(|k| (super::vars::bash_hash(k) & 511, *k));
            for k in keys {
                s.push_str(&sh.compspecs[k].print(k));
            }
        } else {
            for n in &names {
                match sh.compspecs.get(n) {
                    Some(c) => s.push_str(&c.print(n)),
                    None => {
                        sh.error(format!("complete: {n}: no completion specification"));
                        st = 1;
                    }
                }
            }
        }
        let _ = sh.stdout().write_all(s.as_bytes());
        return Ok(st);
    }
    if names.is_empty() {
        let _ = writeln!(sh.stderr(), "complete: usage: complete [-abcdefgjksuv] [-pr] [-DEI] [-o option] [-A action] [-G globpat] [-W wordlist] [-F function] [-C command] [-X filterpat] [-P prefix] [-S suffix] [name ...]");
        return Ok(2);
    }
    let m = Arc::make_mut(&mut sh.compspecs);
    for n in names {
        m.insert(n, p.spec.clone());
    }
    Ok(0)
}

pub fn b_compgen(sh: &mut Shell, argv: &[String]) -> R {
    let p = match parse(sh, "compgen", argv) {
        Ok(p) => p,
        Err(c) => return Ok(c),
    };
    let word = p.names.first().cloned().unwrap_or_default();
    if p.spec.func.is_some() {
        let _ = writeln!(sh.stderr(), "{}: compgen: warning: -F option may not work as you expect", sh.arg0);
    }
    if p.spec.command.is_some() {
        let _ = writeln!(sh.stderr(), "{}: compgen: warning: -C option may not work as you expect", sh.arg0);
    }
    let ctx = Context { cmd: String::new(), words: vec![word.clone()], cword: 0, line: word.clone(), point: word.chars().count() };
    let (mut v, opts) = generate(sh, &p.spec, &word, &ctx);
    if v.is_empty() {
        if p.spec.opts & O_DIRNAMES != 0 {
            v = action(sh, "directory", &word);
        }
        if v.is_empty() && p.spec.opts & (O_DEFAULT | O_BASHDEFAULT) != 0 {
            v = action(sh, "file", &word);
        }
    }
    let _ = opts;
    if v.is_empty() {
        return Ok(1);
    }
    let s: String = v.iter().map(|m| format!("{m}\n")).collect();
    let _ = sh.stdout().write_all(s.as_bytes());
    Ok(0)
}

pub fn b_compopt(sh: &mut Shell, argv: &[String]) -> R {
    let mut set = 0u16;
    let mut clear = 0u16;
    let mut special = Vec::new();
    let mut i = 1;
    while i < argv.len() {
        let a = argv[i].as_str();
        match a {
            "-o" | "+o" => {
                i += 1;
                let Some(n) = argv.get(i) else {
                    sh.error("compopt: -o: option requires an argument");
                    return Ok(2);
                };
                let Some((_, bit)) = OPT_NAMES.iter().find(|(x, _)| x == n) else {
                    sh.error(format!("compopt: {n}: invalid option name"));
                    return Ok(2);
                };
                if a == "-o" {
                    set |= bit;
                } else {
                    clear |= bit;
                }
            }
            "-D" => special.push(DEFAULT_SPEC.to_string()),
            "-E" => special.push(EMPTY_SPEC.to_string()),
            "-I" => special.push(INITIAL_SPEC.to_string()),
            _ => break,
        }
        i += 1;
    }
    special.extend(argv[i.min(argv.len())..].iter().cloned());
    if special.is_empty() {
        // Options of the completion in progress.
        match sh.comp_cur.as_mut() {
            Some(o) => {
                *o = (*o | set) & !clear;
                Ok(0)
            }
            None => {
                sh.error("compopt: not currently executing completion function");
                Ok(1)
            }
        }
    } else {
        let m = Arc::make_mut(&mut sh.compspecs);
        let mut st = 0;
        for n in special {
            match m.get_mut(&n) {
                Some(c) => c.opts = (c.opts | set) & !clear,
                None => {
                    st = 1;
                }
            }
        }
        Ok(st)
    }
}

/// Where completion happens.
pub struct Context {
    /// Command name as typed.
    pub cmd: String,
    /// COMP_WORDS
    pub words: Vec<String>,
    /// COMP_CWORD
    pub cword: usize,
    /// COMP_LINE
    pub line: String,
    /// COMP_POINT (characters)
    pub point: usize,
}

/// Run a spec for `word`. Returns matches and the effective options.
pub fn generate(sh: &mut Shell, spec: &CompSpec, word: &str, ctx: &Context) -> (Vec<String>, u16) {
    let mut out: Vec<String> = Vec::new();
    let mut opts = spec.opts;
    for a in &spec.actions {
        out.extend(action(sh, a, word));
        if a == "file" || a == "directory" {
            opts |= O_FILENAMES;
        }
    }
    if let Some(g) = &spec.glob {
        let pat = g.clone();
        let base = qcore::resolve(&sh.cwd, ".");
        if let Ok(rd) = std::fs::read_dir(&base) {
            for e in rd.flatten() {
                let n = qcore::from_fs_name(&e.file_name().to_string_lossy()).into_owned();
                if qcore::fnmatch(&pat, &n, qcore::FnmatchFlags::default()) {
                    out.push(n);
                }
            }
        }
        opts |= O_FILENAMES;
    }
    if let Some(w) = &spec.words {
        for x in expand_wordlist(sh, w) {
            if x.starts_with(word) {
                out.push(x);
            }
        }
    }
    let prev = if ctx.cword > 0 { ctx.words.get(ctx.cword - 1).cloned().unwrap_or_default() } else { String::new() };
    if let Some(f) = &spec.func {
        set_comp_vars(sh, ctx);
        let _ = sh.unset("COMPREPLY");
        let saved = sh.comp_cur.replace(opts);
        let call = format!("{f} {} {} {}", single_quote(&ctx.cmd), single_quote(word), single_quote(&prev));
        let st = sh.status;
        let r = sh.eval_string(&call);
        sh.status = st;
        opts = sh.comp_cur.take().unwrap_or(opts);
        if matches!(r, Ok(124)) {
            opts |= O_RETRY;
        }
        sh.comp_cur = saved;
        if let Some(v) = sh.vars.get("COMPREPLY").and_then(|v| v.value.clone()) {
            out.extend(v.elements());
        }
        let _ = sh.unset("COMPREPLY");
        unset_comp_vars(sh);
    }
    if let Some(c) = &spec.command {
        set_comp_vars(sh, ctx);
        let call = format!("{c} {} {} {}", single_quote(&ctx.cmd), single_quote(word), single_quote(&prev));
        if let Ok(o) = capture(sh, &call) {
            out.extend(o.lines().filter(|l| !l.is_empty()).map(|l| l.to_string()));
        }
        unset_comp_vars(sh);
    }
    if let Some(x) = &spec.filter {
        let (neg, pat) = match x.strip_prefix('!') {
            Some(p) => (true, p),
            None => (false, x.as_str()),
        };
        // `&` stands for the word being completed; `\&` is a literal &.
        let pat = pat.replace("\\&", "\u{1}").replace('&', word).replace('\u{1}', "&");
        let fl = qcore::FnmatchFlags { extglob: sh.opts.extglob, ..Default::default() };
        out.retain(|m| qcore::fnmatch(&pat, m, fl) == neg);
    }
    if spec.prefix.is_some() || spec.suffix.is_some() {
        let p = spec.prefix.clone().unwrap_or_default();
        let s = spec.suffix.clone().unwrap_or_default();
        for m in out.iter_mut() {
            *m = format!("{p}{m}{s}");
        }
    }
    if opts & O_PLUSDIRS != 0 {
        out.extend(action(sh, "directory", word));
    }
    // compgen prints in generation order; the editor sorts for display.
    (out, opts)
}

fn set_comp_vars(sh: &mut Shell, ctx: &Context) {
    let _ = sh.set_array("COMP_WORDS", ctx.words.clone());
    let _ = sh.set("COMP_CWORD", ctx.cword.to_string());
    let _ = sh.set("COMP_LINE", ctx.line.clone());
    let _ = sh.set("COMP_POINT", ctx.point.to_string());
    let _ = sh.set("COMP_TYPE", "9");
    let _ = sh.set("COMP_KEY", "9");
}

fn unset_comp_vars(sh: &mut Shell) {
    for v in ["COMP_WORDS", "COMP_CWORD", "COMP_LINE", "COMP_POINT", "COMP_TYPE", "COMP_KEY"] {
        let _ = sh.unset(v);
    }
}

/// Output of a shell command, run in this shell.
fn capture(sh: &mut Shell, cmd: &str) -> Result<String, ()> {
    let st = sh.status;
    let r = sh.eval_string(&format!("__qpsh_comp_out=$({cmd})"));
    sh.status = st;
    if r.is_err() {
        return Err(());
    }
    let v = sh.get("__qpsh_comp_out").unwrap_or_default();
    let _ = sh.unset("__qpsh_comp_out");
    Ok(v)
}

/// Expand a `-W` word list like bash: split on IFS, then the usual
/// expansions except pathnames.
fn expand_wordlist(sh: &mut Shell, w: &str) -> Vec<String> {
    let ifs = if sh.is_set("IFS") { sh.get_str("IFS") } else { " \t\n".into() };
    // Split at $IFS outside of quotes; then each part expands like a word.
    let (mut parts, mut cur, mut quote) = (Vec::new(), String::new(), None);
    let mut it = w.chars().peekable();
    let mut depth = 0;
    while let Some(c) = it.next() {
        match (c, quote) {
            // ($(...), ${...} and `...` are not split inside.)
            ('(' | '{', None) if depth > 0 || cur.ends_with('$') => depth += 1,
            (')' | '}', None) if depth > 0 => depth -= 1,
            ('`', None) => quote = Some(c),
            ('\\', q) if q != Some('\'') => {
                cur.push(c);
                cur.extend(it.next());
                continue;
            }
            ('\'' | '"', None) => quote = Some(c),
            (_, Some(q)) if q == c => quote = None,
            (_, None) if depth == 0 && ifs.contains(c) => {
                parts.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    parts.push(cur);
    let (noglob, st) = (std::mem::replace(&mut sh.opts.noglob, true), sh.status);
    let words: Vec<super::ast::Word> = parts.iter().filter(|p| !p.is_empty()).filter_map(|p| super::parser::Parser::one_word(p, 1).ok()).collect();
    let v = sh.expand_words(&words).unwrap_or_default();
    (sh.opts.noglob, sh.status) = (noglob, st);
    v
}

/// Matches of one action for `word`.
pub fn action(sh: &mut Shell, name: &str, word: &str) -> Vec<String> {
    let pre = |s: &str| s.starts_with(word);
    let mut v: Vec<String> = match name {
        "alias" => sh.aliases.keys().filter(|k| pre(k)).cloned().collect(),
        "arrayvar" => sh.vars.iter().filter(|(k, v)| pre(k) && matches!(v.value, Some(super::vars::Value::Arr(_)) | Some(super::vars::Value::Assoc(_)))).map(|(k, _)| k.clone()).collect(),
        "builtin" | "enabled" | "helptopic" => super::builtins::BUILTIN_NAMES.iter().filter(|b| pre(b)).map(|b| b.to_string()).collect(),
        "command" => {
            let mut c: Vec<String> = Vec::new();
            c.extend(sh.aliases.keys().filter(|k| pre(k)).cloned());
            c.extend(super::builtins::BUILTIN_NAMES.iter().filter(|b| pre(b)).map(|b| b.to_string()));
            c.extend(crate::applets::names().into_iter().filter(|n| pre(n)).map(|n| n.to_string()));
            c.extend(sh.funcs.keys().filter(|k| pre(k)).cloned());
            c.extend(KEYWORDS.iter().filter(|k| pre(k)).map(|k| k.to_string()));
            if word.contains('/') || word.contains('\\') {
                c.extend(files(sh, word, false).into_iter().filter(|f| f.ends_with('/') || qcore::resolve(&sh.cwd, f).is_file()));
            } else {
                c.extend(super::lookup::path_commands(sh).into_iter().filter(|n| n.to_ascii_lowercase().starts_with(&word.to_ascii_lowercase())));
            }
            c
        }
        "directory" => files(sh, word, true),
        "file" => files(sh, word, false),
        "export" => sh.vars.iter().filter(|(k, v)| pre(k) && v.exported && v.value.is_some()).map(|(k, _)| k.clone()).collect(),
        "variable" => sh.vars.iter().filter(|(k, v)| pre(k) && v.value.is_some() && super::parser::is_name(k)).map(|(k, _)| k.clone()).collect(),
        "function" => sh.funcs.keys().filter(|k| pre(k)).cloned().collect(),
        "keyword" => KEYWORDS.iter().filter(|k| pre(k)).map(|k| k.to_string()).collect(),
        "job" | "running" | "stopped" => {
            let jobs = global().jobs.lock().unwrap();
            jobs.iter()
                .filter(|j| match name {
                    "running" => j.status.is_none(),
                    "stopped" => false,
                    _ => true,
                })
                .map(|j| j.cmd.split_whitespace().next().unwrap_or("").to_string())
                .filter(|c| pre(c))
                .collect()
        }
        "setopt" => super::builtins::SET_O.iter().filter(|o| pre(o)).map(|o| o.to_string()).collect(),
        "shopt" => super::builtins::SHOPT_NAMES.iter().filter(|o| pre(o)).map(|o| o.to_string()).collect(),
        "signal" => ["SIGHUP", "SIGINT", "SIGQUIT", "SIGKILL", "SIGTERM", "SIGALRM", "SIGUSR1", "SIGUSR2", "SIGPIPE", "SIGCHLD", "SIGCONT", "SIGSTOP", "SIGTSTP"].iter().filter(|s| pre(s)).map(|s| s.to_string()).collect(),
        "user" => {
            let u = sh.get("USERNAME").or_else(|| sh.get("USER")).unwrap_or_default();
            if !u.is_empty() && pre(&u) { vec![u] } else { Vec::new() }
        }
        "hostname" => hostnames(sh).into_iter().filter(|h| pre(h)).collect(),
        _ => Vec::new(),
    };
    v.sort();
    v.dedup();
    v
}

fn hostnames(sh: &Shell) -> Vec<String> {
    let file = sh.get("HOSTFILE").filter(|s| !s.is_empty()).unwrap_or_else(|| {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:/Windows".into());
        format!("{root}/System32/drivers/etc/hosts")
    });
    let mut v = Vec::new();
    if let Ok(s) = std::fs::read_to_string(qcore::resolve(&sh.cwd, &file)) {
        for l in s.lines() {
            let l = l.split('#').next().unwrap_or("");
            v.extend(l.split_whitespace().skip(1).map(|h| h.to_string()));
        }
    }
    v
}

/// File names (or directories) starting with `word`, as bash's compgen
/// prints them: the typed directory part kept, no quoting, no `/` added.
pub fn files(sh: &Shell, word: &str, dirs_only: bool) -> Vec<String> {
    let (typed_dir, prefix) = match word.rfind(['/', '\\']) {
        Some(i) => (word[..=i].to_string(), word[i + 1..].to_string()),
        None => (String::new(), word.to_string()),
    };
    let real_dir = if let Some(rest) = typed_dir.strip_prefix('~') {
        format!("{}{}", sh.get("HOME").unwrap_or_default(), rest)
    } else if typed_dir.is_empty() {
        ".".into()
    } else {
        typed_dir.clone()
    };
    let dir = qcore::resolve(&sh.cwd, &real_dir);
    let Ok(rd) = std::fs::read_dir(&dir) else { return Vec::new() };
    let show_hidden = prefix.starts_with('.');
    let mut v = Vec::new();
    for e in rd.flatten() {
        let n = qcore::from_fs_name(&e.file_name().to_string_lossy()).into_owned();
        if !n.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase()) || (n.starts_with('.') && !show_hidden) {
            continue;
        }
        if dirs_only {
            let is_dir = e.file_type().map(|t| t.is_dir() || (t.is_symlink() && e.path().is_dir())).unwrap_or(false);
            if !is_dir {
                continue;
            }
        }
        v.push(format!("{typed_dir}{n}"));
    }
    v
}

/// The spec that applies to command `cmd` (as typed): exact name, then
/// the base name without directory or `.exe`, then `complete -D`.
pub fn lookup(specs: &HashMap<String, CompSpec>, cmd: &str) -> Option<CompSpec> {
    if let Some(s) = specs.get(cmd) {
        return Some(s.clone());
    }
    let base = cmd.rsplit(['/', '\\']).next().unwrap_or(cmd);
    let base = base.strip_suffix(".exe").unwrap_or(base);
    specs.get(base).or_else(|| specs.get(DEFAULT_SPEC)).cloned()
}
